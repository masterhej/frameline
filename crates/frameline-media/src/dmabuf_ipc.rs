use std::{
    env, fs, io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
};

use frameline_frame::{DmaBufPlane, DmaBufWireMsg, PixelFormat};
use std::{os::fd::OwnedFd, sync::Arc};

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

/// Nonblocking Unix stream publisher. Call client_count while idle so new
/// connections can wake the camera. Receivers should drain to the newest
/// message promptly. The wire protocol has no surface release acknowledgement.
pub struct DmaBufBroadcaster {
    listener: UnixListener,
    clients: Vec<UnixStream>,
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
        let listener = match UnixListener::bind(path) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                if !fs::symlink_metadata(path)?.file_type().is_socket()
                    || !matches!(UnixStream::connect(path),Err(err) if err.kind()==io::ErrorKind::ConnectionRefused)
                {
                    return Err(e);
                }
                fs::remove_file(path)?;
                UnixListener::bind(path)?
            }
            result => result?,
        };
        let server = Self {
            listener,
            clients: Vec::new(),
            path: path.to_owned(),
            inode: fs::symlink_metadata(path)?.ino(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        server.listener.set_nonblocking(true)?;
        Ok(server)
    }

    pub fn client_count(&mut self) -> usize {
        self.clients.retain(connected);
        for _ in self.clients.len()..MAX_CLIENTS {
            let Ok((stream, _)) = self.listener.accept() else {
                break;
            };
            if stream.set_nonblocking(true).is_ok() && connected(&stream) {
                self.clients.push(stream);
            }
        }
        self.clients.len()
    }

    /// Returns the number of clients that accepted the complete message.
    pub fn publish(&mut self, frame: &DmaBuf, seq: u64, flags: u32) -> usize {
        self.send(frame.message(seq, flags), frame.as_fd())
    }

    pub fn send(&mut self, msg: DmaBufWireMsg, fd: BorrowedFd<'_>) -> usize {
        self.client_count();
        let mut sent = 0;
        self.clients.retain(|client| {
            match send_fd(client, msg.to_ne_bytes(), fd) {
                Ok(48) => {
                    sent += 1;
                    true
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    true
                }
                // A partial message may already have transferred its FD. Close
                // the stream rather than desynchronizing all later frames.
                _ => false,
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

fn connected(client: &UnixStream) -> bool {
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

fn send_fd(stream: &UnixStream, mut bytes: [u8; 48], fd: BorrowedFd<'_>) -> io::Result<usize> {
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
        msg.msg_control = control.bytes.as_mut_ptr().cast();
        msg.msg_controllen = SPACE;
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(FD_LEN) as usize;
        libc::CMSG_DATA(cmsg)
            .cast::<libc::c_int>()
            .write(fd.as_raw_fd());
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
    use std::os::fd::FromRawFd;

    #[test]
    fn receives_wire_message_and_fd_and_detects_disconnect() {
        let (sender, client) = UnixStream::pair().unwrap();
        assert!(connected(&sender));
        match client.shutdown(std::net::Shutdown::Write) {
            Ok(()) => assert!(connected(&sender)),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("SHUT_WR denied, testing transfer with both halves open");
            }
            Err(e) => panic!("SHUT_WR failed: {e}"),
        }
        let wire = DmaBufWireMsg {
            magic: DmaBufWireMsg::MAGIC,
            version: DmaBufWireMsg::VERSION,
            width: 16,
            height: 16,
            drm_format: frameline_frame::PixelFormat::Bgrx.drm_fourcc(),
            stride: 64,
            offset: 0,
            flags: 0,
            modifier: 0,
            seq: 123,
        };
        let file = fs::File::open("Cargo.toml").unwrap();
        assert_eq!(
            send_fd(&sender, wire.to_ne_bytes(), file.as_fd()).unwrap(),
            48
        );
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
            assert!(!cmsg.is_null());
            assert_eq!((*cmsg).cmsg_type, libc::SCM_RIGHTS);
            assert_eq!((*cmsg).cmsg_len, libc::CMSG_LEN(FD_LEN) as usize);
            fs::File::from_raw_fd(libc::CMSG_DATA(cmsg).cast::<libc::c_int>().read())
        };
        assert_eq!(
            received.metadata().unwrap().ino(),
            file.metadata().unwrap().ino()
        );
        assert_eq!(DmaBufWireMsg::from_ne_bytes(bytes), wire);
        drop(client);
        assert!(!connected(&sender));
    }
}
