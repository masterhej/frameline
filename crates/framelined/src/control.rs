use crate::{
    Shared, State,
    config::{Config, Settings},
    fsm::Action,
    ingest::Session,
};
use frameline_frame::{CameraTelemetry, StreamProtocol};
use frameline_proto::{GoProClient, UsbCameraNetwork, discover_devices, ensure_nmcli_auto_connect};
use std::{
    io,
    net::{Ipv4Addr, UdpSocket},
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_secs(2);
const KEEP_ALIVE: Duration = Duration::from_millis(2500);

// T0 keeps the binding across camera reconfiguration. T1 may still be inside
// recv_from on its previous descriptor when the next start is requested.
#[derive(Default)]
struct TsSocket(Option<UdpSocket>);

impl TsSocket {
    fn for_protocol(
        &mut self,
        protocol: StreamProtocol,
        host: Ipv4Addr,
    ) -> io::Result<Option<UdpSocket>> {
        match protocol {
            StreamProtocol::Rtsp => {
                self.0 = None;
                Ok(None)
            }
            StreamProtocol::Ts => self.prebind(host, 8554).map(Some),
        }
    }

    fn prebind(&mut self, host: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
        if let Some(socket) = &self.0
            && socket.local_addr()? == (host, port).into()
        {
            discard_pending(socket.as_fd())?;
            return socket.try_clone();
        }
        let socket = UdpSocket::bind((host, port))?;
        self.0 = Some(socket.try_clone()?);
        Ok(socket)
    }
}

// Drain old datagrams before /start. MSG_DONTWAIT applies only to this call,
// unlike O_NONBLOCK which also changes the previous ingest descriptor.
fn discard_pending(socket: BorrowedFd<'_>) -> io::Result<()> {
    let mut byte = 0u8;
    // Bound control work even if the previous stream is still sending.
    for _ in 0..4096 {
        // SAFETY: the borrowed socket is live and the buffer holds one byte.
        // A datagram receive discards any remaining bytes of that packet.
        let n = unsafe {
            libc::recv(
                socket.as_raw_fd(),
                (&raw mut byte).cast(),
                1,
                libc::MSG_DONTWAIT,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::WouldBlock => break,
                io::ErrorKind::Interrupted => continue,
                _ => return Err(err),
            }
        }
    }
    Ok(())
}

fn same_network(a: &UsbCameraNetwork, b: &UsbCameraNetwork) -> bool {
    a.interface == b.interface
        && a.host_ipv4 == b.host_ipv4
        && a.camera_ipv4 == b.camera_ipv4
        && a.device.sysfs_path == b.device.sysfs_path
        && a.device.serial_number == b.device.serial_number
}

struct Camera {
    network: UsbCameraNetwork,
    client: GoProClient,
    next_poll: Instant,
    next_keep_alive: Instant,
    wired: bool,
    last_was_keep_alive: bool,
}

impl Camera {
    fn new(network: UsbCameraNetwork) -> Self {
        let now = Instant::now();
        let client = GoProClient::new(network.camera_ipv4, network.host_ipv4);
        Self {
            network,
            client,
            next_poll: now,
            next_keep_alive: now,
            wired: false,
            last_was_keep_alive: false,
        }
    }

    fn poll(&mut self, shared: &Shared) -> frameline_proto::Result<()> {
        let status = self.client.camera_state()?;
        self.next_poll = Instant::now() + POLL;
        shared.transition(|state| {
            state.telemetry.battery_percent = status.battery_percent();
            state.telemetry.usb_power_connected = status.usb_power_connected();
            state.telemetry.system_busy = status.system_busy();
            // A partial response must not release a thermal lockout.
            if status
                .status_value(frameline_proto::state::STATUS_OVERHEAT)
                .is_some()
            {
                state.telemetry.overheating = status.overheating();
            }
            let hot = state.telemetry.overheating;
            state.fsm.temperature(hot);
        });
        Ok(())
    }

    fn prepare(&mut self, shared: &Shared) -> frameline_proto::Result<()> {
        self.client.disable_wired_usb()?;
        self.wired = true;
        self.next_keep_alive = Instant::now() + KEEP_ALIVE;
        let webcam_status = self.client.webcam_status().ok();
        let retry_stop = {
            let mut state = shared.state();
            state.telemetry.webcam_status = webcam_status;
            if webcam_status.is_some_and(|status| status <= 1) {
                state.fsm.stopped();
            }
            state.fsm.camera_streaming
        };
        if retry_stop {
            self.stop(shared)?;
        }
        if let Ok(info) = self.client.camera_info() {
            let mut state = shared.state();
            state.telemetry.model_name = info.model_name;
            state.telemetry.firmware_version = info.firmware_version;
            state.telemetry.serial_number = info.serial_number;
        }
        self.poll(shared)
    }

    fn stop(&self, shared: &Shared) -> frameline_proto::Result<()> {
        self.client.stop_webcam()?;
        let mut state = shared.state();
        state.fsm.stopped();
        state.telemetry.webcam_status = None;
        Ok(())
    }

    fn start(
        &mut self,
        shared: &Shared,
        settings: Settings,
        generation: u64,
        ts: &mut TsSocket,
    ) -> frameline_proto::Result<()> {
        let host = self.network.host_ipv4;
        let udp = ts.for_protocol(settings.protocol, host)?;
        if let Err(err) = self.client.set_anti_flicker(settings.anti_flicker) {
            eprintln!("could not apply anti-flicker: {err}");
        }
        if shared.stopping() || shared.state().fsm.generation() != generation {
            return Ok(());
        }
        let result = self
            .client
            .start_webcam(settings.res, settings.fov, settings.protocol);
        let mut state = shared.state();
        if shared.stopping() {
            // The control loop will perform the bounded shutdown immediately.
            return Ok(());
        }
        if state.fsm.generation() != generation {
            drop(state);
            return self.stop(shared);
        }
        result?;
        if !state.fsm.started(generation, Instant::now()) {
            drop(state);
            return self.stop(shared);
        }
        state.telemetry.webcam_status = None;
        shared.sessions.replace(Session {
            generation,
            host,
            camera: self.network.camera_ipv4,
            udp,
        });
        Ok(())
    }

    fn next_action(&mut self, state: &mut State, now: Instant) -> Option<Action> {
        let action = state.fsm.tick(state.consumers(), now);
        // Cooling retains the thermal lockout during recovery. A failed
        // periodic request would reset its retry deadline before Prepare.
        if action.is_some() || state.fsm.backing_off(now) {
            return action;
        }
        let poll_due = now >= self.next_poll;
        if now >= self.next_keep_alive && !(poll_due && self.last_was_keep_alive) {
            self.last_was_keep_alive = true;
            Some(Action::KeepAlive)
        } else if poll_due {
            self.last_was_keep_alive = false;
            Some(Action::Poll)
        } else {
            None
        }
    }

    fn step(&mut self, shared: &Shared, ts: &mut TsSocket) -> frameline_proto::Result<()> {
        let now = Instant::now();
        let (action, settings, generation) =
            shared.transition(|s| (self.next_action(s, now), s.camera, s.fsm.generation()));
        match action {
            Some(Action::Stop) => self.stop(shared)?,
            Some(Action::Prepare) => {
                self.prepare(shared)?;
                shared.state().fsm.prepared();
            }
            Some(Action::Start) => self.start(shared, settings, generation, ts)?,
            Some(Action::Exit) => {
                self.client.exit_webcam()?;
                shared.state().fsm.exited();
            }
            Some(Action::Poll) => self.poll(shared)?,
            Some(Action::KeepAlive) => {
                self.client.keep_alive()?;
                self.next_keep_alive = Instant::now() + KEEP_ALIVE;
            }
            None => {}
        }
        Ok(())
    }

    fn shutdown(&self) {
        if self.wired {
            let client = self
                .client
                .clone()
                .with_connect_timeout(Duration::from_secs(1))
                .with_read_timeout(Duration::from_secs(2));
            if let Err(err) = client.stop_webcam() {
                eprintln!("camera stop failed: {err}");
            }
            if let Err(err) = client.exit_webcam() {
                eprintln!("camera exit failed: {err}");
            }
        }
    }
}

fn discover(
    nmcli: bool,
    next_nmcli: &mut Instant,
) -> frameline_proto::Result<Option<UsbCameraNetwork>> {
    let devices = discover_devices()?;
    if let Some(network) = devices
        .iter()
        .find_map(|device| device.resolve_network().ok())
    {
        return Ok(Some(network));
    }
    if nmcli
        && Instant::now() >= *next_nmcli
        && let Some(iface) = devices
            .iter()
            .find_map(|device| device.interface.as_deref())
    {
        *next_nmcli = Instant::now() + Duration::from_secs(30);
        ensure_nmcli_auto_connect(iface)?;
    }
    Ok(None)
}

fn disconnect(shared: &Shared, camera: &mut Option<Camera>, ts: &mut TsSocket) {
    ts.0 = None;
    if let Some(old_camera) = camera.take() {
        shared.transition(|state| {
            state.fsm.disconnected();
            state.telemetry = CameraTelemetry::default();
        });
        shared.sessions.close();
        old_camera.shutdown();
    }
}

pub fn run(shared: &Shared, config: &Config, worker_finished: impl Fn() -> bool) {
    let mut camera: Option<Camera> = None;
    let mut ts = TsSocket::default();
    let mut next_scan = Instant::now();
    let mut next_nmcli = next_scan;
    while !shared.stopping() && !worker_finished() {
        if Instant::now() >= next_scan {
            next_scan = Instant::now() + Duration::from_secs(1);
            match discover(config.nmcli && camera.is_none(), &mut next_nmcli) {
                Ok(network) => {
                    let changed = match (&camera, &network) {
                        (Some(camera), Some(net)) => !same_network(&camera.network, net),
                        (None, None) => false,
                        _ => true,
                    };
                    if changed {
                        disconnect(shared, &mut camera, &mut ts);
                        camera = network.map(|net| {
                            let mut state = shared.state();
                            state.fsm.connected();
                            state.telemetry.iface = Some(net.interface.clone());
                            state.telemetry.host_ip = Some(net.host_ipv4.to_string());
                            state.telemetry.camera_ip = Some(net.camera_ipv4.to_string());
                            Camera::new(net)
                        });
                    }
                }
                Err(err) => eprintln!("USB discovery failed: {err}"),
            }
        }
        if !shared.stopping()
            && let Some(camera) = &mut camera
            && let Err(err) = camera.step(shared, &mut ts)
        {
            eprintln!("camera control failed: {err}");
            shared.transition(|state| state.fsm.failed(Instant::now()));
        }
        thread::sleep(Duration::from_millis(10));
    }
    shared.stop();
    disconnect(shared, &mut camera, &mut ts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsm::CameraState;
    use frameline_proto::UsbCameraDevice;
    use std::{
        fs::File,
        io::{BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener},
        os::{
            fd::OwnedFd,
            unix::{fs::MetadataExt, net::UnixDatagram},
        },
    };

    #[test]
    fn rapid_ts_restarts_reuse_binding() -> io::Result<()> {
        let mut ts = TsSocket::default();
        let host = Ipv4Addr::LOCALHOST;
        let first = match ts.prebind(host, 0) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("UDP loopback unavailable: {e}");
                return Ok(());
            }
            result => result?,
        };
        let addr = first.local_addr()?;
        // Keep the previous ingest descriptors open across the restarts.
        let second = ts.prebind(host, addr.port())?;
        let third = ts.prebind(host, addr.port())?;
        assert_eq!(second.local_addr()?, addr);
        assert_eq!(third.local_addr()?, addr);
        // Verify the same kernel socket without relying on UDP delivery.
        let inode = |socket| {
            File::from(OwnedFd::from(socket))
                .metadata()
                .map(|m| m.ino())
        };
        let original = inode(first)?;
        assert_eq!(inode(second)?, original);
        assert_eq!(inode(third)?, original);
        Ok(())
    }

    #[test]
    fn restart_discards_only_queued_datagrams() -> io::Result<()> {
        let (sender, receiver) = UnixDatagram::pair()?;
        let mut sender = File::from(OwnedFd::from(sender));
        sender.write_all(b"stale")?;
        sender.write_all(b"old")?;
        discard_pending(receiver.as_fd())?;
        sender.write_all(b"new")?;
        receiver.set_nonblocking(true)?;
        let mut receiver = File::from(OwnedFd::from(receiver));
        let mut data = [0; 3];
        assert_eq!(receiver.read(&mut data)?, 3);
        assert_eq!(&data, b"new");
        Ok(())
    }

    fn network() -> UsbCameraNetwork {
        UsbCameraNetwork {
            interface: "usb0".into(),
            host_ipv4: Ipv4Addr::LOCALHOST,
            camera_ipv4: Ipv4Addr::new(127, 0, 0, 51),
            device: UsbCameraDevice {
                sysfs_path: "usb-port".into(),
                id_product: None,
                interface: Some("usb0".into()),
                product: None,
                serial_number: Some("camera".into()),
                power_control: Some("auto".into()),
            },
        }
    }

    // Answer real GoProClient requests, including a hook while /start is in flight.
    fn mock_camera(
        shared: &Shared,
        requests: &[(&str, &str)],
        mut on_request: impl FnMut(&str) + Send,
        exercise: impl FnOnce(Camera),
    ) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let mut camera = Camera::new(network());
        camera.client = GoProClient::with_camera_addr(addr, Ipv4Addr::LOCALHOST)
            .with_read_timeout(Duration::from_secs(1));
        thread::scope(|scope| {
            scope.spawn(move || {
                for &(expected, body) in requests {
                    let deadline = Instant::now() + Duration::from_secs(2);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(e)
                                if e.kind() == io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                thread::sleep(Duration::from_millis(1))
                            }
                            Err(e) => panic!("expected {expected}: {e}"),
                        }
                    };
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    assert!(
                        line.starts_with(&format!("GET /gopro/{expected}")),
                        "{line}"
                    );
                    for header in reader.lines() {
                        if header.unwrap().is_empty() {
                            break;
                        }
                    }
                    assert!(shared.state.try_lock().is_ok());
                    assert!(shared.publish_gate.try_lock().is_ok());
                    on_request(expected);
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            });
            exercise(camera);
        });
    }

    fn starting(shared: &Shared) -> u64 {
        let mut state = shared.state();
        state.fsm.connected();
        state.fsm.temperature(false);
        state.fsm.always_on = true;
        assert_eq!(state.fsm.tick(0, Instant::now()), Some(Action::Start));
        state.fsm.generation()
    }

    #[test]
    fn privacy_during_http_start_stops_immediately_without_waiting_for_idr() {
        let shared = Shared::new(&Config::default());
        let generation = starting(&shared);
        mock_camera(
            &shared,
            &[
                ("camera/setting?", "{}"),
                ("webcam/status", r#"{"status":0}"#),
                ("webcam/start?", "{}"),
                ("webcam/stop", "{}"),
            ],
            |path| {
                if path == "webcam/start?" {
                    shared.transition(|state| state.fsm.privacy(true));
                }
            },
            |mut camera| {
                camera
                    .start(
                        &shared,
                        Settings::default(),
                        generation,
                        &mut TsSocket::default(),
                    )
                    .unwrap();
                let mut state = shared.state();
                assert!(state.fsm.privacy);
                assert!(!state.fsm.camera_streaming);
                assert_eq!(state.fsm.camera, CameraState::Ready);
                assert_eq!(state.fsm.tick(1, Instant::now()), None);
            },
        );
    }

    #[test]
    fn recovery_stops_uncertain_stream_unless_status_confirms_idle() {
        for (hot, status, retry) in [
            (false, r#"{"status":2}"#, true),
            (true, "{}", true),
            (false, r#"{"status":1}"#, false),
        ] {
            let shared = Shared::new(&Config::default());
            starting(&shared);
            let now = Instant::now();
            {
                let mut state = shared.state();
                if hot {
                    state.fsm.temperature(true);
                } else {
                    state.fsm.privacy(true);
                }
                assert_eq!(state.fsm.tick(1, now), Some(Action::Stop));
                state.fsm.failed(now);
                assert_eq!(
                    state.fsm.tick(1, now + Duration::from_secs(1)),
                    Some(Action::Prepare)
                );
                assert!(state.fsm.camera_streaming);
            }
            let mut requests = vec![
                ("camera/control/wired_usb", "{}"),
                ("webcam/status", status),
            ];
            if retry {
                requests.push(("webcam/stop", "{}"));
            }
            requests.push(("camera/info", "{}"));
            requests.push((
                "camera/state",
                if hot {
                    r#"{"status":{"6":1},"settings":{}}"#
                } else {
                    r#"{"status":{},"settings":{}}"#
                },
            ));
            mock_camera(
                &shared,
                &requests,
                |_| {},
                |mut camera| {
                    camera.prepare(&shared).unwrap();
                    let state = shared.state();
                    assert!(!state.fsm.camera_streaming);
                    assert_eq!(state.fsm.camera == CameraState::Cooling, hot);
                },
            );
        }
    }

    #[test]
    fn rtsp_and_disconnect_release_ts_and_shutdown_old_camera_outside_lock() {
        let shared = Shared::new(&Config::default());
        starting(&shared);
        let mut ts = TsSocket::default();
        ts.prebind(Ipv4Addr::LOCALHOST, 0).unwrap();
        assert!(
            ts.for_protocol(StreamProtocol::Rtsp, Ipv4Addr::LOCALHOST)
                .unwrap()
                .is_none()
        );
        assert!(ts.0.is_none());
        ts.prebind(Ipv4Addr::LOCALHOST, 0).unwrap();
        mock_camera(
            &shared,
            &[("webcam/stop", "{}"), ("webcam/exit", "{}")],
            |_| {},
            |mut camera| {
                camera.wired = true;
                disconnect(&shared, &mut Some(camera), &mut ts);
                assert!(ts.0.is_none());
                assert_eq!(shared.state().fsm.camera, CameraState::Absent);
            },
        );
    }

    #[test]
    fn keep_alive_rearms_after_response() {
        let shared = Shared::new(&Config::default());
        mock_camera(
            &shared,
            &[("camera/keep_alive", "{}")],
            |_| {},
            |mut camera| {
                camera.next_keep_alive -= KEEP_ALIVE;
                let before = Instant::now();
                camera.step(&shared, &mut TsSocket::default()).unwrap();
                assert!(camera.next_keep_alive >= before + KEEP_ALIVE);
            },
        );
    }

    #[test]
    fn keep_alive_precedes_overdue_poll() {
        let mut camera = Camera::new(network());
        let mut state = State::new(&Config::default());
        state.fsm.connected();
        state.fsm.temperature(false);
        let start = Instant::now();
        camera.next_poll = start + POLL;
        camera.next_keep_alive = start + KEEP_ALIVE;
        let now = start + Duration::from_millis(2500);
        assert_eq!(camera.next_action(&mut state, now), Some(Action::KeepAlive));
        for action in [Action::Poll, Action::KeepAlive, Action::Poll] {
            assert_eq!(camera.next_action(&mut state, now), Some(action));
        }
        camera.next_keep_alive = now + KEEP_ALIVE;
        assert_eq!(camera.next_action(&mut state, now), Some(Action::Poll));
    }

    #[test]
    fn cooling_backoff_suppresses_periodic_http_until_prepare() {
        let mut camera = Camera::new(network());
        let mut state = State::new(&Config::default());
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        state.fsm.connected();
        assert_eq!(camera.next_action(&mut state, start), Some(Action::Prepare));
        state.fsm.temperature(true);
        camera.next_keep_alive = start + KEEP_ALIVE;
        assert_eq!(camera.next_action(&mut state, start), Some(Action::Poll));
        state.fsm.failed(start);

        // Failed preparations lengthen the retry beyond both periodic timers.
        for s in [1, 3] {
            assert_eq!(camera.next_action(&mut state, at(s)), Some(Action::Prepare));
            state.fsm.failed(at(s));
        }
        camera.next_poll = at(3) + POLL;
        camera.next_keep_alive = at(4);
        for s in 4..7 {
            assert_eq!(camera.next_action(&mut state, at(s)), None);
        }
        assert_eq!(camera.next_action(&mut state, at(7)), Some(Action::Prepare));
        assert_eq!(state.fsm.camera, CameraState::Cooling);
        state.fsm.temperature(true);
        camera.next_poll = at(7) + POLL;
        assert_eq!(
            camera.next_action(&mut state, at(8)),
            Some(Action::KeepAlive)
        );
        camera.next_keep_alive = at(8) + KEEP_ALIVE;
        assert_eq!(camera.next_action(&mut state, at(9)), Some(Action::Poll));
    }

    #[test]
    fn usb_power_policy_change_keeps_session() {
        let original = network();
        let mut next = original.clone();
        next.device.power_control = Some("on".into());
        assert!(same_network(&original, &next));
        next.host_ipv4 = Ipv4Addr::new(127, 0, 0, 2);
        assert!(!same_network(&original, &next));
    }
}
