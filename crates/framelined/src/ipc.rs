use crate::{State, config::Settings};
use frameline_frame::{ControlRequest, ControlResponse, DaemonStatus};
use std::{
    fs,
    io::{self, Read, Write},
    os::fd::OwnedFd,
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

    fn request(&mut self, line: &[u8]) -> ControlResponse {
        let req = match serde_json::from_slice::<ControlRequest>(line) {
            Ok(req) => req,
            Err(e) => {
                return ControlResponse::Error {
                    message: e.to_string(),
                };
            }
        };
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

impl Peer {
    fn new(stream: UnixStream) -> io::Result<Self> {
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
    fn service(&mut self, state: &mut State) -> io::Result<bool> {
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
            let response = state.request(&self.input[..end]);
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

impl Server {
    pub fn bind(path: &Path) -> io::Result<Self> {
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
            path: path.into(),
            inode: fs::symlink_metadata(path)?.ino(),
            peers: Vec::new(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        server.listener.set_nonblocking(true)?;
        Ok(server)
    }

    pub fn poll(&mut self, state: &mut State) {
        for _ in self.peers.len()..MAX_CLIENTS {
            let Ok((stream, _)) = self.listener.accept() else {
                break;
            };
            if let Ok(peer) = Peer::new(stream) {
                self.peers.push(peer);
            }
        }
        self.peers
            .retain_mut(|peer| !state.shutdown && peer.service(state).unwrap_or(false));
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
    fn fragmented_and_pipelined_unix_requests() {
        let (client, server) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let mut client = fs::File::from(OwnedFd::from(client));
        let mut peer = Peer::new(server).unwrap();
        let mut state = State::new(&Default::default());
        client.write_all(br#"{"cmd":"toggle_priv"#).unwrap();
        assert!(peer.service(&mut state).unwrap());
        assert!(!state.fsm.privacy);
        client
            .write_all(b"acy\"}\nbad\n{\"cmd\":\"status\"}\n{\"cmd\":\"shutdown\"}\n")
            .unwrap();
        let mut lines = BufReader::new(client).lines();
        let mut next = || {
            assert!(peer.service(&mut state).unwrap());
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
        assert!(state.shutdown);
    }

    #[test]
    fn demand_counts_all_outputs_and_privacy_survives_disconnect() {
        let mut state = State::new(&Default::default());
        state.pipewire = 2;
        state.obs = 1;
        state.v4l2 = 3;
        assert_eq!(state.consumers(), 6);
        state.request(br#"{"cmd":"set_privacy","enabled":true}"#);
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
        let grade = |rotate_deg| {
            serde_json::to_vec(&ControlRequest::SetGrade {
                params: GradeParams {
                    rotate_deg,
                    zoom: 2.0,
                    ..Default::default()
                },
            })
            .unwrap()
        };
        assert!(matches!(
            state.request(&grade(42)),
            ControlResponse::Error { .. }
        ));
        assert_eq!(state.grade, GradeParams::default());
        state.fsm.connected();
        state.fsm.temperature(false);
        state.request(br#"{"cmd":"set_always_on","enabled":true}"#);
        state.fsm.tick(0, Instant::now());
        state.fsm.started(Instant::now());
        let before = state.fsm.generation();
        state.request(&grade(90));
        assert_eq!(state.grade.zoom, 1.4);
        assert_eq!(state.fsm.generation(), before);
        for _ in 0..2 {
            state.request(br#"{"cmd":"set_camera","protocol":"ts"}"#);
        }
        assert_eq!(state.camera.protocol, StreamProtocol::Ts);
        assert_eq!(state.fsm.generation(), before + 1);
        assert_eq!(
            state.fsm.tick(0, Instant::now()),
            Some(crate::fsm::Action::Stop)
        );
    }
}
