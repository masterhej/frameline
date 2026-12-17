use crate::{Shared, State, config::Settings};
use frameline_frame::{ControlRequest, ControlResponse, DaemonStatus};
use std::{
    fs,
    io::{self, Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

impl State {
    fn status(&self) -> DaemonStatus {
        let f = &self.fsm;
        let output = f.output();
        let mut stats = self.stats.clone();
        stats.frames_dropped_mailbox = f.frames.dropped_overwrites();
        DaemonStatus {
            camera_state: format!("{:?}", f.camera),
            output_state: format!("{output:?}"),
            active_slate: output.slate(),
            generation: f.generation(),
            pipewire_consumers: self.pipewire,
            obs_plugin_consumers: self.obs,
            v4l2_consumers: self.v4l2,
            privacy: f.privacy,
            always_on: f.always_on,
            protocol: self.camera.protocol,
            res: self.camera.res,
            fov: self.camera.fov,
            anti_flicker: self.camera.anti_flicker,
            gpu_device: self.gpu.clone(),
            backend: self.backend.into(),
            grade: self.grade,
            telemetry: self.telemetry.clone(),
            stats,
        }
    }
}

impl Shared {
    fn request(&self, line: &[u8]) -> ControlResponse {
        let req = match serde_json::from_slice::<ControlRequest>(line) {
            Ok(req) => req,
            Err(e) => {
                return ControlResponse::Error {
                    message: e.to_string(),
                };
            }
        };
        match req {
            ControlRequest::SetPrivacy { .. }
            | ControlRequest::TogglePrivacy
            | ControlRequest::SetCamera { .. }
            | ControlRequest::Shutdown => self.transition(|state| {
                let response = state.apply(req);
                if state.shutdown {
                    self.stop();
                }
                response
            }),
            _ => self.state().apply(req),
        }
    }
}

impl State {
    fn apply(&mut self, req: ControlRequest) -> ControlResponse {
        match req {
            ControlRequest::Status => {
                return ControlResponse::Status {
                    status: self.status(),
                };
            }
            ControlRequest::SetPrivacy { enabled } => self.fsm.privacy(enabled),
            ControlRequest::TogglePrivacy => self.fsm.privacy(!self.fsm.privacy),
            ControlRequest::SetAlwaysOn { enabled } => self.fsm.always_on = enabled,
            ControlRequest::SetGrade { params } => match params.validated() {
                Ok(params) => self.grade = params,
                Err(e) => {
                    return ControlResponse::Error {
                        message: e.to_string(),
                    };
                }
            },
            ControlRequest::SetCamera {
                res,
                fov,
                protocol,
                anti_flicker,
            } => {
                let next = Settings {
                    res: res.unwrap_or(self.camera.res),
                    fov: fov.unwrap_or(self.camera.fov),
                    protocol: protocol.unwrap_or(self.camera.protocol),
                    anti_flicker: anti_flicker.unwrap_or(self.camera.anti_flicker),
                };
                if next != self.camera {
                    self.fsm.reconfigure();
                    self.camera = next;
                }
            }
            ControlRequest::Shutdown => self.shutdown = true,
        }
        ControlResponse::Ack {
            message: "ok".into(),
        }
    }
}

const MAX_LINE: usize = 16 * 1024;
const MAX_CLIENTS: usize = 32;

struct Peer {
    stream: fs::File,
    input: Vec<u8>,
    output: Vec<u8>,
    last_io: Instant,
}

fn verify_peer(stream: &UnixStream, uid: libc::uid_t) -> io::Result<()> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the stream is live and cred has space for the supplied length.
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    if len as usize != size_of::<libc::ucred>() || cred.uid != uid {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

impl Peer {
    fn new(stream: UnixStream) -> io::Result<Self> {
        // SAFETY: geteuid has no preconditions.
        verify_peer(&stream, unsafe { libc::geteuid() })?;
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream: OwnedFd::from(stream).into(),
            input: Vec::new(),
            output: Vec::new(),
            last_io: Instant::now(),
        })
    }

    // One command per peer per turn. Partial input and slow readers must
    // never block keep-alive, privacy commands or another client.
    fn service(&mut self, shared: &Shared) -> io::Result<bool> {
        if self.last_io.elapsed() > Duration::from_secs(30) {
            return Ok(false);
        }
        if self.output.is_empty() {
            if !self.input.contains(&b'\n') {
                let mut chunk = [0; 4096];
                match self.stream.read(&mut chunk) {
                    Ok(0) => return Ok(false),
                    Ok(n) => {
                        self.input.extend_from_slice(&chunk[..n]);
                        self.last_io = Instant::now();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(true),
                    Err(e) => return Err(e),
                }
            }
            let Some(end) = self.input.iter().position(|&b| b == b'\n') else {
                return Ok(self.input.len() <= MAX_LINE);
            };
            if end > MAX_LINE {
                return Ok(false);
            }
            let response = shared.request(&self.input[..end]);
            self.input.drain(..=end);
            serde_json::to_writer(&mut self.output, &response)?;
            self.output.push(b'\n');
        }
        match self.stream.write(&self.output) {
            Ok(0) => return Ok(false),
            Ok(n) => {
                self.output.drain(..n);
                self.last_io = Instant::now();
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        Ok(true)
    }
}

pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    inode: u64,
    peers: Vec<Peer>,
}

// Called before the worker threads start. UnixListener captures errno in
// the returned io::Error before the process-wide mask is restored.
fn bind_private(path: &Path) -> io::Result<UnixListener> {
    // SAFETY: both masks are valid mode bits.
    unsafe {
        let previous = libc::umask(0o177);
        let result = UnixListener::bind(path);
        libc::umask(previous);
        result
    }
}

impl Server {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let listener = match bind_private(path) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                let meta = fs::symlink_metadata(path)?;
                // SAFETY: geteuid has no preconditions.
                if !meta.file_type().is_socket()
                    || meta.uid() != unsafe { libc::geteuid() }
                    || !matches!(UnixStream::connect(path),Err(err) if err.kind()==io::ErrorKind::ConnectionRefused)
                {
                    return Err(e);
                }
                fs::remove_file(path)?;
                bind_private(path)?
            }
            result => result?,
        };
        let server = Self {
            listener,
            path: path.into(),
            inode: fs::symlink_metadata(path)?.ino(),
            peers: Vec::new(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        server.listener.set_nonblocking(true)?;
        Ok(server)
    }

    pub fn run(mut self, shared: &Shared) {
        let mut fds = Vec::with_capacity(MAX_CLIENTS + 1);
        while !shared.stopping() {
            fds.clear();
            if self.peers.len() < MAX_CLIENTS {
                fds.push(libc::pollfd {
                    fd: self.listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            let mut buffered = false;
            for peer in &self.peers {
                let events = if peer.output.is_empty() {
                    buffered |= peer.input.contains(&b'\n');
                    libc::POLLIN
                } else {
                    libc::POLLOUT
                };
                fds.push(libc::pollfd {
                    fd: peer.stream.as_raw_fd(),
                    events,
                    revents: 0,
                });
            }
            // Readiness wakes T4 immediately. The timeout bounds idle shutdown.
            // SAFETY: fds contains len initialized pollfd entries, all owned here.
            if !buffered && unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 100) } < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("IPC poll failed: {err}");
                break;
            }
            self.poll(shared);
        }
    }

    fn poll(&mut self, shared: &Shared) {
        for _ in self.peers.len()..MAX_CLIENTS {
            let Ok((stream, _)) = self.listener.accept() else {
                break;
            };
            if let Ok(peer) = Peer::new(stream) {
                self.peers.push(peer);
            }
        }
        self.peers
            .retain_mut(|peer| !shared.stopping() && peer.service(shared).unwrap_or(false));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.ino() == self.inode && m.file_type().is_socket())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameline_frame::{GradeParams, SlateKind, StreamProtocol};
    use std::io::{BufRead, BufReader};

    #[test]
    fn peer_credentials_must_match() {
        let (peer, _) = UnixStream::pair().unwrap();
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        verify_peer(&peer, uid).unwrap();
        assert_eq!(
            verify_peer(&peer, uid.wrapping_add(1)).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn private_listener_services_commands_without_control_ticks() {
        let path = std::env::temp_dir().join(format!("frameline-ipc-{}.sock", std::process::id()));
        let server = Server::bind(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let shared = Shared::new(&Default::default());
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| server.run(&shared));
            struct StopOnDrop<'a>(&'a Shared);
            impl Drop for StopOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.stop();
                }
            }
            let _guard = StopOnDrop(&shared);
            let mut reader = BufReader::new(client.try_clone().unwrap());
            for req in [
                ControlRequest::SetAlwaysOn { enabled: true },
                ControlRequest::TogglePrivacy,
                ControlRequest::Status,
                ControlRequest::Shutdown,
            ] {
                writeln!(client, "{}", serde_json::to_string(&req).unwrap()).unwrap();
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                match serde_json::from_str(&line).unwrap() {
                    ControlResponse::Status { status } => {
                        assert!(status.always_on && status.privacy)
                    }
                    ControlResponse::Ack { .. } => assert_ne!(req, ControlRequest::Status),
                    _ => panic!("unexpected response"),
                }
            }
            assert!(shared.stopping());
        });
        assert!(!path.exists());
    }

    #[test]
    fn fragmented_and_pipelined_unix_requests() {
        let (client, server) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let mut client = fs::File::from(OwnedFd::from(client));
        let mut peer = Peer::new(server).unwrap();
        let shared = Shared::new(&Default::default());
        client.write_all(br#"{"cmd":"toggle_priv"#).unwrap();
        assert!(peer.service(&shared).unwrap());
        assert!(!shared.state().fsm.privacy);
        client
            .write_all(b"acy\"}\nbad\n{\"cmd\":\"status\"}\n{\"cmd\":\"shutdown\"}\n")
            .unwrap();
        let mut lines = BufReader::new(client).lines();
        let mut next = || {
            assert!(peer.service(&shared).unwrap());
            serde_json::from_str::<ControlResponse>(&lines.next().unwrap().unwrap()).unwrap()
        };
        assert!(matches!(next(), ControlResponse::Ack { .. }));
        assert!(matches!(next(), ControlResponse::Error { .. }));
        let ControlResponse::Status { status } = next() else {
            panic!()
        };
        assert_eq!(status.active_slate, Some(SlateKind::Privacy));
        assert_eq!(status.generation, 2);
        assert!(matches!(next(), ControlResponse::Ack { .. }));
        assert!(shared.stopping());
    }

    #[test]
    fn demand_counts_all_outputs_and_privacy_survives_disconnect() {
        let mut state = State::new(&Default::default());
        state.pipewire = 2;
        state.obs = 1;
        state.v4l2 = 3;
        assert_eq!(state.consumers(), 6);
        state.apply(ControlRequest::SetPrivacy { enabled: true });
        state.fsm.disconnected();
        let status = state.status();
        assert_eq!(status.active_slate, Some(SlateKind::Privacy));
        assert_eq!(status.pipewire_consumers, 2);
        assert_eq!(status.obs_plugin_consumers, 1);
        assert_eq!(status.v4l2_consumers, 3);
    }

    #[test]
    fn grade_is_validated_and_camera_changes_restart_once() {
        let mut state = State::new(&Default::default());
        let grade = |rotate_deg| ControlRequest::SetGrade {
            params: GradeParams {
                rotate_deg,
                zoom: 2.0,
                ..Default::default()
            },
        };
        assert!(matches!(
            state.apply(grade(42)),
            ControlResponse::Error { .. }
        ));
        assert_eq!(state.grade, GradeParams::default());
        state.fsm.connected();
        state.fsm.temperature(false);
        state.apply(ControlRequest::SetAlwaysOn { enabled: true });
        state.fsm.tick(0, Instant::now());
        state.fsm.started(state.fsm.generation(), Instant::now());
        let before = state.fsm.generation();
        state.apply(grade(90));
        assert_eq!(state.grade.zoom, 1.4);
        assert_eq!(state.fsm.generation(), before);
        for _ in 0..2 {
            state
                .apply(serde_json::from_slice(br#"{"cmd":"set_camera","protocol":"ts"}"#).unwrap());
        }
        assert_eq!(state.camera.protocol, StreamProtocol::Ts);
        assert_eq!(state.fsm.generation(), before + 1);
        assert_eq!(
            state.fsm.tick(0, Instant::now()),
            Some(crate::fsm::Action::Stop)
        );
    }
}
