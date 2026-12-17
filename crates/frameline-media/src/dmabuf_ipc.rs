use std::{
    env, fs, io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use frameline_frame::{DmaBufPlane, DmaBufWireMsg, PixelFormat};
use std::sync::{Arc, Mutex};

/// A local lease on one linear DRM_FORMAT_XRGB8888 surface.
#[derive(Debug, Clone)]
pub struct DmaBuf {
    pub(crate) fd: Arc<OwnedFd>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl AsFd for DmaBuf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl DmaBuf {
    /// The plane borrows its descriptor from this lease.
    pub fn plane(&self) -> DmaBufPlane {
        DmaBufPlane {
            fd: self.fd.as_raw_fd(),
            offset: 0,
            stride: self.width * 4,
            modifier: 0, // DRM_FORMAT_MOD_LINEAR
        }
    }

    pub fn message(&self, seq: u64, flags: u32) -> DmaBufWireMsg {
        let plane = self.plane();
        DmaBufWireMsg {
            magic: DmaBufWireMsg::MAGIC,
            version: DmaBufWireMsg::VERSION,
            width: self.width,
            height: self.height,
            drm_format: PixelFormat::Bgrx.drm_fourcc(),
            stride: plane.stride,
            offset: plane.offset,
            modifier: plane.modifier,
            flags,
            seq,
        }
    }
}

const MAX_CLIENTS: usize = 32;

const SOCKET_FLAGS: libc::c_int = libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;

fn socket() -> io::Result<OwnedFd> {
    // SAFETY: socket returns a fresh descriptor on success.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | SOCKET_FLAGS, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

struct Address {
    addr: libc::sockaddr_un,
    len: libc::socklen_t,
}

impl Address {
    fn new(path: &Path) -> io::Result<Self> {
        let bytes = path.as_os_str().as_encoded_bytes();
        // SAFETY: all fields are integers. Leave the pathname NUL terminated.
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Unix socket path",
            ));
        }
        addr.sun_family = libc::AF_UNIX as _;
        for (dst, &byte) in addr.sun_path.iter_mut().zip(bytes) {
            *dst = byte as _;
        }
        let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
        Ok(Self {
            addr,
            len: len as _,
        })
    }

    fn bind(&self, listener: &OwnedFd) -> io::Result<()> {
        // umask is process-wide. Serialize binds and restore immediately.
        static BIND: Mutex<()> = Mutex::new(());
        let _guard = BIND.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the live address contains len initialized bytes.
        unsafe {
            let old = libc::umask(0o177);
            let rc = libc::bind(
                listener.as_raw_fd(),
                (&raw const self.addr).cast(),
                self.len,
            );
            let result = if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            libc::umask(old);
            result
        }
    }

    fn connect(&self) -> io::Result<OwnedFd> {
        let fd = socket()?;
        // SAFETY: the live address contains len initialized bytes.
        if unsafe { libc::connect(fd.as_raw_fd(), (&raw const self.addr).cast(), self.len) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }
}

fn peer_uid(fd: &OwnedFd) -> io::Result<libc::uid_t> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED writes one ucred and its actual size.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != size_of::<libc::ucred>() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(cred.uid)
}

struct Client {
    socket: OwnedFd,
    pending_clear: Option<[u8; 48]>,
}

impl Client {
    fn from_peer(socket: OwnedFd, expected_uid: libc::uid_t) -> Option<Self> {
        if peer_uid(&socket).ok()? != expected_uid || !connected(&socket) {
            return None;
        }
        Some(Self {
            socket,
            pending_clear: None,
        })
    }

    fn send(&mut self, bytes: [u8; 48], fd: Option<BorrowedFd<'_>>) -> io::Result<bool> {
        match send_packet(&self.socket, bytes, fd) {
            Ok(48) => {
                self.pending_clear = None;
                Ok(true)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                // Retry a blocked privacy clear before sending another frame.
                if fd.is_none() {
                    self.pending_clear = Some(bytes);
                }
                Ok(false)
            }
            Err(e) => Err(e),
            Ok(_) => Err(io::ErrorKind::WriteZero.into()),
        }
    }
}

/// Nonblocking Unix sequenced packet publisher. Call client_count while idle so new
/// connections can wake the camera. Receivers should drain to the newest
/// message promptly. The wire protocol has no surface release acknowledgement.
pub struct DmaBufBroadcaster {
    listener: OwnedFd,
    clients: Vec<Client>,
    path: PathBuf,
    inode: u64,
}

impl DmaBufBroadcaster {
    pub fn bind() -> io::Result<Self> {
        let dir = env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
        Self::bind_at(PathBuf::from(dir).join("frameline-dmabuf.sock"))
    }

    pub fn bind_at(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let address = Address::new(path)?;
        let listener = socket()?;
        if let Err(e) = address.bind(&listener) {
            if e.kind() != io::ErrorKind::AddrInUse {
                return Err(e);
            }
            let meta = fs::symlink_metadata(path)?;
            if !meta.file_type().is_socket()
                || meta.uid() != unsafe { libc::geteuid() }
                || !matches!(address.connect(),Err(err) if err.kind()==io::ErrorKind::ConnectionRefused)
            {
                return Err(e);
            }
            fs::remove_file(path)?;
            address.bind(&listener)?;
        }
        let server = Self {
            listener,
            clients: Vec::new(),
            path: path.to_owned(),
            inode: fs::symlink_metadata(path)?.ino(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        // SAFETY: listener is a live, bound Unix socket.
        if unsafe { libc::listen(server.listener.as_raw_fd(), MAX_CLIENTS as _) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(server)
    }

    pub fn client_count(&mut self) -> usize {
        self.clients.retain_mut(|client| {
            connected(&client.socket)
                && client
                    .pending_clear
                    .is_none_or(|bytes| client.send(bytes, None).is_ok())
        });
        for _ in self.clients.len()..MAX_CLIENTS {
            // SAFETY: null address arguments omit the peer address. A successful
            // accept4 transfers a fresh file descriptor.
            let fd = unsafe {
                libc::accept4(
                    self.listener.as_raw_fd(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    SOCKET_FLAGS,
                )
            };
            if fd < 0 {
                break;
            }
            let socket = unsafe { OwnedFd::from_raw_fd(fd) };
            // SAFETY: geteuid takes no arguments and cannot fail.
            if let Some(client) = Client::from_peer(socket, unsafe { libc::geteuid() }) {
                self.clients.push(client);
            }
        }
        self.clients.len()
    }

    /// Returns the number of clients that accepted the complete message.
    pub fn publish(&mut self, frame: &DmaBuf, seq: u64, flags: u32) -> usize {
        self.send(frame.message(seq, flags), frame.as_fd())
    }

    pub fn send(&mut self, msg: DmaBufWireMsg, fd: BorrowedFd<'_>) -> usize {
        self.broadcast(msg, Some(fd))
    }

    /// Clear the last camera image even when no GPU slate is available.
    pub fn publish_slate_clear(&mut self, seq: u64) -> usize {
        self.broadcast(
            DmaBufWireMsg {
                magic: DmaBufWireMsg::MAGIC,
                version: DmaBufWireMsg::VERSION,
                flags: DmaBufWireMsg::FLAG_SLATE,
                width: 0,
                height: 0,
                drm_format: 0,
                stride: 0,
                offset: 0,
                modifier: 0,
                seq,
            },
            None,
        )
    }

    fn broadcast(&mut self, msg: DmaBufWireMsg, fd: Option<BorrowedFd<'_>>) -> usize {
        self.client_count();
        let mut sent = 0;
        self.clients.retain_mut(|client| {
            if client.pending_clear.is_some() && fd.is_some() {
                return true;
            }
            match client.send(msg.to_ne_bytes(), fd) {
                Ok(delivered) => {
                    sent += usize::from(delivered);
                    true
                }
                Err(_) => false,
            }
        });
        sent
    }
}

impl Drop for DmaBufBroadcaster {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.ino() == self.inode && m.file_type().is_socket())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn connected(client: &OwnedFd) -> bool {
    // A receive-only client can shut down its write half. POLLHUP and
    // POLLERR are reported even with an empty event mask.
    let mut pollfd = libc::pollfd {
        fd: client.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: one live descriptor and one writable pollfd, no waiting.
    let rc = unsafe { libc::poll(&mut pollfd, 1, 0) };
    rc <= 0 || pollfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0
}

const FD_LEN: u32 = size_of::<libc::c_int>() as u32;
// SAFETY: CMSG_SPACE computes a constant size, including alignment padding.
const SPACE: usize = unsafe { libc::CMSG_SPACE(FD_LEN) } as usize;
#[repr(C)]
struct Control {
    _align: [libc::cmsghdr; 0],
    bytes: [u8; SPACE],
}

fn send_packet(
    stream: &OwnedFd,
    mut bytes: [u8; 48],
    fd: Option<BorrowedFd<'_>>,
) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut control = Control {
        _align: [],
        bytes: [0; SPACE],
    };
    // SAFETY: both buffers outlive sendmsg. Control is cmsghdr-aligned and
    // CMSG_SPACE reserves the header plus one descriptor and its padding.
    let written = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        if let Some(fd) = fd {
            msg.msg_control = control.bytes.as_mut_ptr().cast();
            msg.msg_controllen = SPACE;
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(FD_LEN) as usize;
            libc::CMSG_DATA(cmsg)
                .cast::<libc::c_int>()
                .write(fd.as_raw_fd());
        }
        libc::sendmsg(
            stream.as_raw_fd(),
            &msg,
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    if written < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(written as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socket_pair() -> [OwnedFd; 2] {
        let mut pair = [-1; 2];
        // SAFETY: socketpair fills two fresh descriptors on success.
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | SOCKET_FLAGS,
                0,
                pair.as_mut_ptr(),
            )
        };
        assert_eq!(rc, 0, "{}", io::Error::last_os_error());
        pair.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn paired_server() -> (DmaBufBroadcaster, OwnedFd) {
        let [sender, receiver] = socket_pair();
        let listener = sender.try_clone().unwrap();
        let uid = unsafe { libc::geteuid() };
        let client = match peer_uid(&sender) {
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                eprintln!("SO_PEERCRED denied, verifying rejection before testing transport");
                assert!(Client::from_peer(sender.try_clone().unwrap(), uid).is_none());
                Client {
                    socket: sender,
                    pending_clear: None,
                }
            }
            _ => Client::from_peer(sender, uid).unwrap(),
        };
        let server = DmaBufBroadcaster {
            // A connected socket cannot accept further clients.
            listener,
            clients: vec![client],
            path: PathBuf::new(),
            inode: 0,
        };
        (server, receiver)
    }

    #[test]
    fn peercred_rejects_uid_mismatch() {
        let [sender, _receiver] = socket_pair();
        let uid = unsafe { libc::geteuid() };
        assert!(Client::from_peer(sender.try_clone().unwrap(), uid ^ 1).is_none());
        match peer_uid(&sender) {
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                eprintln!("SO_PEERCRED denied, only fail-closed behavior can be checked");
                assert!(Client::from_peer(sender, uid).is_none());
            }
            actual => {
                assert_eq!(actual.unwrap(), uid);
                assert!(Client::from_peer(sender, uid).is_some());
            }
        }
    }

    #[test]
    fn pending_clear_retries_after_would_block_before_next_frame() {
        let (mut server, receiver) = paired_server();
        let frame = DmaBuf {
            fd: Arc::new(fs::File::open("Cargo.toml").unwrap().into()),
            width: 16,
            height: 16,
        };
        let filler = frame.message(1, 0).to_ne_bytes();
        let mut queued = 0;
        loop {
            match send_packet(&server.clients[0].socket, filler, None) {
                Ok(48) => queued += 1,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                other => panic!("unexpected send result {other:?}"),
            }
        }
        assert!(queued > 0);
        assert_eq!(server.publish_slate_clear(2), 0);
        assert!(server.clients[0].pending_clear.is_some());
        assert_eq!(server.publish(&frame, 3, 0), 0);
        assert!(server.clients[0].pending_clear.is_some());
        for _ in 0..queued {
            assert_eq!(receive(&receiver).0.seq, 1);
        }
        // Idle polling alone must deliver the pending clear.
        assert_eq!(server.client_count(), 1);
        assert!(server.clients[0].pending_clear.is_none());
        assert_eq!(server.publish(&frame, 4, 0), 1);
        let (clear, fd) = receive(&receiver);
        assert_eq!((clear.flags, clear.seq), (DmaBufWireMsg::FLAG_SLATE, 2));
        assert!(fd.is_none());
        let (msg, fd) = receive(&receiver);
        assert_eq!(msg, frame.message(4, 0));
        assert!(fd.is_some());
    }

    #[test]
    fn seqpacket_peercred_frame_and_slate_clear() {
        let path = env::temp_dir().join(format!("test-media-{}.sock", std::process::id()));
        let (mut server, client) = match DmaBufBroadcaster::bind_at(&path) {
            Ok(server) => {
                assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o600);
                let client = Address::new(&path).unwrap().connect().unwrap();
                assert_eq!(peer_uid(&client).unwrap(), unsafe { libc::geteuid() });
                (server, client)
            }
            Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                eprintln!("Listener denied, testing connected SOCK_SEQPACKET pair");
                paired_server()
            }
            Err(e) => panic!("bind failed: {e}"),
        };
        assert_eq!(server.client_count(), 1);
        let file = fs::File::open("Cargo.toml").unwrap();
        let frame = DmaBuf {
            fd: Arc::new(file.try_clone().unwrap().into()),
            width: 16,
            height: 16,
        };
        assert_eq!(server.publish(&frame, 123, 0), 1);
        assert_eq!(server.publish_slate_clear(124), 1);
        let (wire, received) = receive(&client);
        assert_eq!(wire, frame.message(123, 0));
        assert_eq!(
            received.unwrap().metadata().unwrap().ino(),
            file.metadata().unwrap().ino()
        );
        let (clear, received) = receive(&client);
        assert!(received.is_none());
        assert_eq!(clear.magic, DmaBufWireMsg::MAGIC);
        assert_eq!(clear.version, DmaBufWireMsg::VERSION);
        assert_eq!((clear.width, clear.height, clear.seq), (0, 0, 124));
        assert_eq!(clear.flags, DmaBufWireMsg::FLAG_SLATE);
        drop(client);
        assert_eq!(server.client_count(), 0);
        drop(server);
        assert!(!path.exists());
    }

    fn receive(client: &OwnedFd) -> (DmaBufWireMsg, Option<fs::File>) {
        let mut bytes = [0u8; 48];
        let mut control = Control {
            _align: [],
            bytes: [0; SPACE],
        };
        let mut iov = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        // SAFETY: valid aligned control and payload storage. recvmsg installs
        // the received descriptor in this process for File to take ownership.
        let received = unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = control.bytes.as_mut_ptr().cast();
            msg.msg_controllen = SPACE;
            assert_eq!(
                libc::recvmsg(
                    client.as_raw_fd(),
                    &mut msg,
                    libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC
                ),
                48
            );
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            assert_eq!(msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC), 0);
            if cmsg.is_null() {
                return (DmaBufWireMsg::from_ne_bytes(bytes), None);
            }
            assert_eq!((*cmsg).cmsg_type, libc::SCM_RIGHTS);
            assert_eq!((*cmsg).cmsg_len, libc::CMSG_LEN(FD_LEN) as usize);
            fs::File::from_raw_fd(libc::CMSG_DATA(cmsg).cast::<libc::c_int>().read())
        };
        (DmaBufWireMsg::from_ne_bytes(bytes), Some(received))
    }
}
