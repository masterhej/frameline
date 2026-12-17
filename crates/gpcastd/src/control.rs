use crate::{
    Shared, State,
    config::{Config, Settings},
    fsm::Action,
    ingest::{self, Session},
    ipc::Server,
};
use gpcast_frame::{CameraTelemetry, StreamProtocol};
use gpcast_proto::{GoProClient, UsbCameraNetwork, discover_devices, ensure_nmcli_auto_connect};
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
}

impl Camera {
    fn new(network: UsbCameraNetwork) -> Self {
        let now = Instant::now();
        let client = GoProClient::new(network.camera_ipv4, network.host_ipv4)
            .with_connect_timeout(Duration::from_millis(500))
            .with_read_timeout(Duration::from_millis(1500))
            .with_write_timeout(Duration::from_millis(500));
        Self {
            network,
            client,
            next_poll: now,
            next_keep_alive: now,
            wired: false,
        }
    }

    fn poll(&mut self, shared: &Shared) -> gpcast_proto::Result<()> {
        self.next_poll = Instant::now() + POLL;
        let status = self.client.camera_state()?;
        let mut state = shared.state();
        state.telemetry.battery_percent = status.battery_percent();
        state.telemetry.usb_power_connected = status.usb_power_connected();
        state.telemetry.system_busy = status.system_busy();
        // A partial response must not release a thermal lockout.
        if status
            .status_value(gpcast_proto::state::STATUS_OVERHEAT)
            .is_some()
        {
            state.telemetry.overheating = status.overheating();
        }
        let hot = state.telemetry.overheating;
        state.fsm.temperature(hot);
        Ok(())
    }

    fn prepare(&mut self, shared: &Shared) -> gpcast_proto::Result<()> {
        self.client.disable_wired_usb()?;
        self.wired = true;
        self.next_keep_alive = Instant::now() + KEEP_ALIVE;
        let info = self.client.camera_info().ok();
        let webcam_status = self.client.webcam_status().ok();
        {
            let mut state = shared.state();
            state.telemetry.webcam_status = webcam_status;
            if let Some(info) = info {
                state.telemetry.model_name = info.model_name;
                state.telemetry.firmware_version = info.firmware_version;
                state.telemetry.serial_number = info.serial_number;
            }
        }
        self.poll(shared)
    }

    fn start(
        &mut self,
        shared: &Shared,
        settings: Settings,
        ts: &mut TsSocket,
    ) -> gpcast_proto::Result<()> {
        let host = self.network.host_ipv4;
        let udp = match settings.protocol {
            StreamProtocol::Rtsp => None,
            StreamProtocol::Ts => Some(ts.prebind(host, 8554)?),
        };
        if let Err(err) = self.client.set_anti_flicker(settings.anti_flicker) {
            eprintln!("could not apply anti-flicker: {err}");
        }
        if shared.stopping() {
            return Ok(());
        }
        self.client
            .start_webcam(settings.res, settings.fov, settings.protocol)?;
        let mut state = shared.state();
        state.fsm.started(Instant::now());
        state.telemetry.webcam_status = None;
        shared.sessions.replace(Session {
            generation: state.fsm.generation(),
            host,
            camera: self.network.camera_ipv4,
            udp,
        });
        Ok(())
    }

    fn next_action(&self, state: &mut State, now: Instant) -> Option<Action> {
        let action = state.fsm.tick(state.consumers(), now);
        // Cooling retains the thermal lockout during recovery. A failed
        // periodic request would reset its retry deadline before Prepare.
        if action.is_some() || state.fsm.backing_off(now) {
            return action;
        }
        if now >= self.next_keep_alive {
            Some(Action::KeepAlive)
        } else if now >= self.next_poll {
            Some(Action::Poll)
        } else {
            None
        }
    }

    fn step(&mut self, shared: &Shared, ts: &mut TsSocket) -> gpcast_proto::Result<()> {
        let now = Instant::now();
        let (action, settings) = {
            let mut s = shared.state();
            (self.next_action(&mut s, now), s.camera)
        };
        match action {
            Some(Action::Stop) => {
                self.client.stop_webcam()?;
                let mut state = shared.state();
                state.fsm.stopped();
                state.telemetry.webcam_status = None;
            }
            Some(Action::Prepare) => {
                self.prepare(shared)?;
                shared.state().fsm.prepared();
            }
            Some(Action::Start) => self.start(shared, settings, ts)?,
            Some(Action::Exit) => {
                self.client.exit_webcam()?;
                shared.state().fsm.exited();
            }
            Some(Action::Poll) => self.poll(shared)?,
            Some(Action::KeepAlive) => {
                self.next_keep_alive = now + KEEP_ALIVE;
                self.client.keep_alive()?;
            }
            None => {}
        }
        Ok(())
    }

    fn shutdown(&self) {
        if self.wired {
            if let Err(err) = self.client.stop_webcam() {
                eprintln!("camera stop failed: {err}");
            }
            if let Err(err) = self.client.exit_webcam() {
                eprintln!("camera exit failed: {err}");
            }
        }
    }
}

fn discover(
    nmcli: bool,
    next_nmcli: &mut Instant,
) -> gpcast_proto::Result<Option<UsbCameraNetwork>> {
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

pub fn run(
    shared: &Shared,
    config: &Config,
    mut server: Server,
    worker_finished: impl Fn() -> bool,
) {
    let mut camera: Option<Camera> = None;
    let mut ts = TsSocket::default();
    let mut next_scan = Instant::now();
    let mut next_nmcli = next_scan;
    while !shared.stopping() && !worker_finished() {
        ingest::interrupt_connect(shared);
        {
            let mut state = shared.state();
            server.poll(&mut state);
            if state.shutdown {
                break;
            }
        }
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
                        let mut state = shared.state();
                        if camera.is_some() {
                            state.fsm.disconnected();
                            state.telemetry = CameraTelemetry::default();
                        }
                        camera = network.map(|net| {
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
        if let Some(camera) = &mut camera
            && let Err(err) = camera.step(shared, &mut ts)
        {
            eprintln!("camera control failed: {err}");
            shared.state().fsm.failed(Instant::now());
        }
        thread::sleep(Duration::from_millis(10));
    }
    shared.stop();
    shared.state().fsm.disconnected();
    if let Some(camera) = camera {
        camera.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsm::CameraState;
    use gpcast_proto::UsbCameraDevice;
    use std::{
        fs::File,
        io::{Read, Write},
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
