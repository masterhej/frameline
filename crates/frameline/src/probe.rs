use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use frameline_frame::{AccessUnit, StreamProtocol, WebcamFov, WebcamRes};
use frameline_proto::{GoProClient, UsbCameraNetwork, discover_devices};
use frameline_ts::{Error as TsError, RtspTcpClient, SpsInfo, TsDemuxer};
use serde::Serialize;

use crate::cli::ProbeArgs;

const PROBE_RES: WebcamRes = WebcamRes::P1080;
const PROBE_FOV: WebcamFov = WebcamFov::Linear;
const TS_PORT: u16 = 8554;

#[derive(Debug, Default, Serialize)]
struct CameraReport {
    model_name: Option<String>,
    firmware_version: Option<String>,
    serial_number: Option<String>,
    interface: String,
    host_ip: String,
    camera_ip: String,
    battery_percent: Option<u8>,
    usb_power_connected: bool,
    overheating: bool,
    system_busy: bool,
    webcam_status: Option<u8>,
}

#[derive(Debug, Serialize)]
struct PreviewReport {
    success: bool,
    latency_ms: f64,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct SpsReport {
    profile_level: String,
    width: u32,
    height: u32,
    chroma_format_idc: u8,
    bit_depth_luma: u8,
    bit_depth_chroma: u8,
    video_full_range_flag: bool,
    colour_primaries: Option<u8>,
    transfer_characteristics: Option<u8>,
    matrix_coefficients: Option<u8>,
    num_units_in_tick: Option<u32>,
    time_scale: Option<u32>,
    fixed_frame_rate_flag: bool,
    vui_fps: Option<f64>,
    max_num_reorder_frames: Option<u32>,
}

impl SpsReport {
    fn new(info: &SpsInfo) -> Self {
        let vui_fps = match (info.time_scale, info.num_units_in_tick) {
            (Some(time_scale), Some(units)) if units != 0 => {
                Some(f64::from(time_scale) / (2.0 * f64::from(units)))
            }
            _ => None,
        };
        Self {
            profile_level: info.profile_level(),
            width: info.width,
            height: info.height,
            chroma_format_idc: info.chroma_format_idc,
            bit_depth_luma: info.bit_depth_luma,
            bit_depth_chroma: info.bit_depth_chroma,
            video_full_range_flag: info.video_full_range_flag,
            colour_primaries: info.colour_primaries,
            transfer_characteristics: info.transfer_characteristics,
            matrix_coefficients: info.matrix_coefficients,
            num_units_in_tick: info.num_units_in_tick,
            time_scale: info.time_scale,
            fixed_frame_rate_flag: info.fixed_frame_rate_flag,
            vui_fps,
            max_num_reorder_frames: info.max_num_reorder_frames,
        }
    }
}

#[derive(Debug, Serialize)]
struct ProtocolReport {
    protocol: String,
    start_command_ms: Option<f64>,
    tcp_connect_ms: Option<f64>,
    rtsp_port_ready_ms: Option<f64>,
    rtsp_setup_ms: Option<f64>,
    udp_first_packet_ms: Option<f64>,
    first_au_ms: Option<f64>,
    first_idr_ms: Option<f64>,
    measured_duration_s: f64,
    frames: u64,
    corrupt_aus: u64,
    compressed_bytes: u64,
    network_bytes: u64,
    payload_bitrate_mbps: f64,
    network_bitrate_mbps: f64,
    fps: f64,
    b_frames_present: bool,
    idr_indices: Vec<u64>,
    gop_lengths: Vec<u64>,
    sps: Option<SpsReport>,
    save_h264: Option<String>,
    warm_stop_ms: Option<f64>,
    warm_start_ms: Option<f64>,
    warm_restart_ms: Option<f64>,
    clean_final_stop: bool,
    error: Option<String>,
}

impl ProtocolReport {
    fn new(protocol: StreamProtocol) -> Self {
        Self {
            protocol: protocol_name(protocol).to_string(),
            start_command_ms: None,
            tcp_connect_ms: None,
            rtsp_port_ready_ms: None,
            rtsp_setup_ms: None,
            udp_first_packet_ms: None,
            first_au_ms: None,
            first_idr_ms: None,
            measured_duration_s: 0.0,
            frames: 0,
            corrupt_aus: 0,
            compressed_bytes: 0,
            network_bytes: 0,
            payload_bitrate_mbps: 0.0,
            network_bitrate_mbps: 0.0,
            fps: 0.0,
            b_frames_present: false,
            idr_indices: Vec::new(),
            gop_lengths: Vec::new(),
            sps: None,
            save_h264: None,
            warm_stop_ms: None,
            warm_start_ms: None,
            warm_restart_ms: None,
            clean_final_stop: false,
            error: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct ProbeReport {
    camera: CameraReport,
    preview: Option<PreviewReport>,
    protocols: Vec<ProtocolReport>,
    warnings: Vec<String>,
}

type StopErrors = Rc<RefCell<Vec<String>>>;
type StopAttempted = Rc<Cell<bool>>;

struct StopGuard<'a> {
    client: &'a GoProClient,
    attempted: StopAttempted,
    errors: StopErrors,
    armed: bool,
}

impl StopGuard<'_> {
    fn attempt(
        &mut self,
        capture: impl FnOnce(&GoProClient) -> frameline_proto::Result<()>,
    ) -> frameline_proto::Result<()> {
        // Even an HTTP timeout can leave the camera running.
        self.armed = true;
        capture(self.client)
    }
}

impl Drop for StopGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.attempted.set(true);
        if let Err(err) = self.client.stop_webcam() {
            self.errors.borrow_mut().push(err.to_string());
        }
    }
}

pub fn run(args: &ProbeArgs) -> Result<(), String> {
    let (report, success) = collect_probe(args)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|err| format!("failed to serialize probe report: {err}"))?
        );
    } else {
        print_human_report(&report);
    }
    if success {
        Ok(())
    } else {
        Err("probe completed with one or more protocol errors".to_string())
    }
}

fn check_daemon(args: &ProbeArgs) -> Result<(), String> {
    if args.force {
        return Ok(());
    }
    let socket = crate::cli::resolve_socket(args.socket.clone())?;
    match UnixStream::connect(&socket) {
        Ok(_) => Err("framelined is running, stop it before probing or pass --force".into()),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(format!(
            "cannot check framelined at {}: {err}",
            socket.display()
        )),
    }
}

fn check_temperature(overheating: bool, force: bool) -> Result<(), String> {
    if overheating && !force {
        return Err(
            "camera reports overheating, let it cool before probing or pass --force".into(),
        );
    }
    Ok(())
}

fn collect_probe(args: &ProbeArgs) -> Result<(ProbeReport, bool), String> {
    check_daemon(args)?;
    let devices =
        discover_devices().map_err(|err| format!("USB camera discovery failed: {err}"))?;
    let network = devices
        .iter()
        .find_map(|d| d.resolve_network().ok())
        .ok_or_else(|| "no GoPro USB camera with a resolved IPv4 network found".to_owned())?;
    let client = GoProClient::new(network.camera_ipv4, network.host_ipv4);
    client
        .disable_wired_usb()
        .map_err(|err| format!("failed to select wired USB webcam control: {err}"))?;

    let mut warnings = Vec::new();
    let mut camera = CameraReport {
        interface: network.interface.clone(),
        host_ip: network.host_ipv4.to_string(),
        camera_ip: network.camera_ipv4.to_string(),
        ..CameraReport::default()
    };

    match client.camera_info() {
        Ok(info) => {
            camera.model_name = info.model_name;
            camera.firmware_version = info.firmware_version;
            camera.serial_number = info.serial_number;
        }
        Err(err) => warnings.push(format!("camera info query failed: {err}")),
    }
    match client.camera_state() {
        Ok(state) => {
            camera.battery_percent = state.battery_percent();
            camera.usb_power_connected = state.usb_power_connected();
            camera.overheating = state.overheating();
            check_temperature(camera.overheating, args.force)?;
            camera.system_busy = state.system_busy();
        }
        Err(err) => warnings.push(format!("camera state query failed: {err}")),
    }
    match client.webcam_status() {
        Ok(status) => camera.webcam_status = Some(status),
        Err(err) => warnings.push(format!("webcam status query failed: {err}")),
    }

    let preview = if args.probe_preview {
        let (report, preview_stop_errors) = check_preview(&client);
        if !preview_stop_errors.is_empty() {
            warnings.push(format!(
                "preview webcam stop failed: {}",
                preview_stop_errors.join("; ")
            ));
        }
        Some(report)
    } else {
        None
    };

    let multiple = args.protocol.protocols().len() > 1;
    let protocols = args
        .protocol
        .protocols()
        .iter()
        .copied()
        .map(|protocol| {
            let save = args
                .save_h264
                .as_ref()
                .map(|base| protocol_save_path(base, protocol, multiple));
            probe_one(&client, &network, protocol, args.duration_secs, save)
        })
        .collect::<Vec<_>>();
    let success = protocols
        .iter()
        .all(|report| report.error.is_none() && report.frames > 0)
        && preview.as_ref().is_none_or(|preview| preview.success);
    Ok((
        ProbeReport {
            camera,
            preview,
            protocols,
            warnings,
        },
        success,
    ))
}

fn check_preview(client: &GoProClient) -> (PreviewReport, Vec<String>) {
    let stop_errors: StopErrors = Rc::new(RefCell::new(Vec::new()));
    let stop_attempted: StopAttempted = Rc::new(Cell::new(false));
    let started = Instant::now();
    let outcome = {
        let mut guard = StopGuard {
            armed: false,
            client,
            attempted: Rc::clone(&stop_attempted),
            errors: Rc::clone(&stop_errors),
        };
        guard.attempt(GoProClient::preview_webcam)
    };
    debug_assert!(stop_attempted.get());
    let report = match outcome {
        Ok(()) => PreviewReport {
            success: true,
            latency_ms: elapsed_ms(started),
            error: None,
        },
        Err(err) => PreviewReport {
            success: false,
            latency_ms: elapsed_ms(started),
            error: Some(err.to_string()),
        },
    };
    (report, stop_errors.borrow().clone())
}

fn clean_final_stop(stop_attempted: bool, stop_errors: &[String]) -> bool {
    stop_attempted && stop_errors.is_empty()
}

fn probe_one(
    client: &GoProClient,
    network: &UsbCameraNetwork,
    protocol: StreamProtocol,
    duration_secs: f64,
    save_path: Option<PathBuf>,
) -> ProtocolReport {
    let mut report = ProtocolReport::new(protocol);
    let stop_errors: StopErrors = Rc::new(RefCell::new(Vec::new()));
    let stop_attempted: StopAttempted = Rc::new(Cell::new(false));
    let outcome = match protocol {
        StreamProtocol::Rtsp => probe_rtsp(
            client,
            network,
            duration_secs,
            save_path,
            &mut report,
            Rc::clone(&stop_errors),
            Rc::clone(&stop_attempted),
        ),
        StreamProtocol::Ts => probe_ts(
            client,
            network,
            duration_secs,
            save_path,
            &mut report,
            Rc::clone(&stop_errors),
            Rc::clone(&stop_attempted),
        ),
    };
    if let Err(err) = outcome {
        report.error = Some(err);
    }
    let stop_errors = stop_errors.borrow();
    report.clean_final_stop = clean_final_stop(stop_attempted.get(), &stop_errors);
    if !stop_errors.is_empty() {
        let message = format!("final webcam stop failed: {}", stop_errors.join("; "));
        report.error = match report.error.take() {
            Some(existing) => Some(format!("{existing}; {message}")),
            None => Some(message),
        };
    }
    report
}

fn probe_rtsp(
    client: &GoProClient,
    network: &UsbCameraNetwork,
    duration_secs: f64,
    save_path: Option<PathBuf>,
    report: &mut ProtocolReport,
    stop_errors: StopErrors,
    stop_attempted: StopAttempted,
) -> Result<(), String> {
    let mut guard = StopGuard {
        armed: false,
        client,
        attempted: stop_attempted,
        errors: stop_errors,
    };
    let start_command = Instant::now();
    guard
        .attempt(|client| client.start_webcam(PROBE_RES, PROBE_FOV, StreamProtocol::Rtsp))
        .map_err(|err| format!("webcam RTSP start failed: {err}"))?;
    report.start_command_ms = Some(elapsed_ms(start_command));

    let stream_origin = Instant::now();
    let (mut rtsp, connect_ms) = connect_rtsp(
        network.camera_ipv4,
        network.host_ipv4,
        Duration::from_secs(4),
        RtspTcpClient::connect_with_timeout,
    )?;
    report.rtsp_port_ready_ms = Some(elapsed_ms(stream_origin));
    report.tcp_connect_ms = Some(connect_ms);
    rtsp.set_timeout(Some(Duration::from_millis(500)))
        .map_err(|err| format!("failed to configure RTSP timeouts: {err}"))?;

    let setup_started = Instant::now();
    rtsp.start()
        .map_err(|err| format!("RTSP DESCRIBE/SETUP/PLAY failed: {err}"))?;
    report.rtsp_setup_ms = Some(elapsed_ms(setup_started));

    let capture_started = Instant::now();
    let capture_duration = Duration::from_secs_f64(duration_secs);
    let mut save = open_save(save_path, report)?;
    while capture_started.elapsed() < capture_duration {
        match rtsp.read_access_unit_deadline(capture_started + capture_duration) {
            Ok(au) => {
                if let Some(file) = save.as_mut() {
                    file.write_all(&au.data)
                        .map_err(|err| format!("failed to write H.264 capture: {err}"))?;
                }
                observe_au(report, &au, stream_origin);
            }
            Err(err) if is_ts_timeout(&err) => {}
            Err(err) => return Err(format!("RTSP ingest failed: {err}")),
        }
    }
    let measured_elapsed = capture_started.elapsed();
    report.network_bytes = report.compressed_bytes;
    finish_metrics(report, measured_elapsed);
    report.sps = rtsp.sps_info().map(SpsReport::new);
    if let Err(err) = rtsp.teardown() {
        // TEARDOWN failure does not prevent the mandatory webcam stop below.
        eprintln!("frameline probe: RTSP teardown failed: {err}");
    }
    measure_warm_restart(client, StreamProtocol::Rtsp, report)?;
    if report.frames == 0 {
        return Err("no RTSP access units were received".to_string());
    }
    Ok(())
}

fn probe_ts(
    client: &GoProClient,
    network: &UsbCameraNetwork,
    duration_secs: f64,
    save_path: Option<PathBuf>,
    report: &mut ProtocolReport,
    stop_errors: StopErrors,
    stop_attempted: StopAttempted,
) -> Result<(), String> {
    let socket = UdpSocket::bind((network.host_ipv4, TS_PORT)).map_err(|err| {
        format!("failed to bind UDP port {TS_PORT} on the GoPro interface: {err}")
    })?;
    socket
        .set_read_timeout(Some(Duration::from_millis(250)))
        .map_err(|err| format!("failed to configure UDP timeout: {err}"))?;

    let mut guard = StopGuard {
        armed: false,
        client,
        attempted: stop_attempted,
        errors: stop_errors,
    };
    let start_command = Instant::now();
    guard
        .attempt(|client| client.start_webcam(PROBE_RES, PROBE_FOV, StreamProtocol::Ts))
        .map_err(|err| format!("webcam MPEG-TS start failed: {err}"))?;
    report.start_command_ms = Some(elapsed_ms(start_command));
    let stream_origin = Instant::now();

    let capture_started = Instant::now();
    let capture_duration = Duration::from_secs_f64(duration_secs);
    let mut framer = TsFramer::new();
    let mut datagram = [0u8; 64 * 1024];
    let mut save = open_save(save_path, report)?;
    while capture_started.elapsed() < capture_duration {
        match socket.recv_from(&mut datagram) {
            Ok((len, peer)) => {
                if peer.ip() != IpAddr::V4(network.camera_ipv4) {
                    continue;
                }
                report.network_bytes += len as u64;
                if report.udp_first_packet_ms.is_none() {
                    report.udp_first_packet_ms = Some(elapsed_ms(stream_origin));
                }
                for au in framer
                    .push_datagram(&datagram[..len])
                    .map_err(|err| format!("MPEG-TS demux failed: {err}"))?
                {
                    if let Some(file) = save.as_mut() {
                        file.write_all(&au.data)
                            .map_err(|err| format!("failed to write H.264 capture: {err}"))?;
                    }
                    observe_au(&mut *report, &au, stream_origin);
                }
            }
            Err(err) if is_io_timeout(&err) => {}
            Err(err) => return Err(format!("UDP receive failed: {err}")),
        }
    }
    for au in framer.flush() {
        if let Some(file) = save.as_mut() {
            file.write_all(&au.data)
                .map_err(|err| format!("failed to write H.264 capture: {err}"))?;
        }
        observe_au(&mut *report, &au, stream_origin);
    }

    let measured_elapsed = capture_started.elapsed();
    finish_metrics(report, measured_elapsed);
    report.sps = framer.sps_info().map(SpsReport::new);
    measure_warm_restart(client, StreamProtocol::Ts, report)?;
    if report.frames == 0 {
        return Err("no MPEG-TS access units were received".to_string());
    }
    Ok(())
}

fn measure_warm_restart(
    client: &GoProClient,
    protocol: StreamProtocol,
    report: &mut ProtocolReport,
) -> Result<(), String> {
    let restart_started = Instant::now();
    let stop_started = Instant::now();
    client
        .stop_webcam()
        .map_err(|err| format!("warm webcam stop failed: {err}"))?;
    report.warm_stop_ms = Some(elapsed_ms(stop_started));
    let start_started = Instant::now();
    client
        .start_webcam(PROBE_RES, PROBE_FOV, protocol)
        .map_err(|err| format!("warm webcam start failed: {err}"))?;
    report.warm_start_ms = Some(elapsed_ms(start_started));
    report.warm_restart_ms = Some(elapsed_ms(restart_started));
    Ok(())
}

fn connect_rtsp<C>(
    camera: Ipv4Addr,
    host: Ipv4Addr,
    timeout: Duration,
    mut connect: impl FnMut(Ipv4Addr, Ipv4Addr, Duration) -> Result<C, TsError>,
) -> Result<(C, f64), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let started = Instant::now();
        let remaining = deadline.saturating_duration_since(started);
        if remaining.is_zero() {
            return Err("bound RTSP TCP connect timed out".into());
        }
        match connect(camera, host, remaining.min(Duration::from_millis(200))) {
            Ok(client) => return Ok((client, elapsed_ms(started))),
            Err(err) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(format!("bound RTSP TCP connect failed: {err}"));
                }
                sleep(Duration::from_millis(50).min(remaining));
            }
        }
    }
}

fn open_save(
    save_path: Option<PathBuf>,
    report: &mut ProtocolReport,
) -> Result<Option<File>, String> {
    let Some(path) = save_path else {
        return Ok(None);
    };
    let file = File::create(&path)
        .map_err(|err| format!("failed to create H.264 capture {}: {err}", path.display()))?;
    report.save_h264 = Some(path.display().to_string());
    Ok(Some(file))
}

fn observe_au(report: &mut ProtocolReport, au: &AccessUnit, origin: Instant) {
    if report.first_au_ms.is_none() {
        report.first_au_ms = Some(elapsed_ms(origin));
    }
    report.frames += 1;
    report.compressed_bytes += au.data.len() as u64;
    report.corrupt_aus += u64::from(au.corrupt);
    report.b_frames_present |= au.has_b_slice;
    if au.is_idr {
        if report.first_idr_ms.is_none() {
            report.first_idr_ms = Some(elapsed_ms(origin));
        }
        report.idr_indices.push(au.seq);
    }
}

fn finish_metrics(report: &mut ProtocolReport, elapsed: Duration) {
    let seconds = elapsed.as_secs_f64();
    report.measured_duration_s = seconds;
    if seconds > 0.0 {
        report.fps = report.frames as f64 / seconds;
        report.payload_bitrate_mbps = report.compressed_bytes as f64 * 8.0 / seconds / 1_000_000.0;
        report.network_bitrate_mbps = report.network_bytes as f64 * 8.0 / seconds / 1_000_000.0;
    }
    report.gop_lengths = report
        .idr_indices
        .windows(2)
        .map(|pair| pair[1].saturating_sub(pair[0]))
        .collect();
}

fn is_ts_timeout(err: &TsError) -> bool {
    match err {
        TsError::Io(io) => is_io_timeout(io),
        _ => false,
    }
}

fn is_io_timeout(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

struct TsFramer {
    demuxer: TsDemuxer,
    pending: Vec<u8>,
}

impl TsFramer {
    fn new() -> Self {
        Self {
            demuxer: TsDemuxer::new(),
            pending: Vec::new(),
        }
    }

    fn push_datagram(&mut self, data: &[u8]) -> Result<Vec<AccessUnit>, TsError> {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(data);
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            if bytes[pos] != 0x47 {
                let scan_from = pos + 1;
                let Some(relative) = bytes[scan_from..].iter().position(|byte| *byte == 0x47)
                else {
                    pos = bytes.len();
                    break;
                };
                pos = scan_from + relative;
            }
            if bytes.len() - pos < 188 {
                break;
            }
            if bytes.len() >= pos + 376 && bytes[pos + 188] != 0x47 {
                pos += 1;
                continue;
            }
            out.extend(self.demuxer.push(&bytes[pos..pos + 188])?);
            pos += 188;
        }
        self.pending.extend_from_slice(&bytes[pos..]);
        Ok(out)
    }

    fn flush(&mut self) -> Vec<AccessUnit> {
        self.demuxer.flush()
    }

    fn sps_info(&self) -> Option<&SpsInfo> {
        self.demuxer.sps_info()
    }
}

fn protocol_name(protocol: StreamProtocol) -> &'static str {
    match protocol {
        StreamProtocol::Rtsp => "rtsp",
        StreamProtocol::Ts => "ts",
    }
}

fn protocol_save_path(base: &Path, protocol: StreamProtocol, multiple: bool) -> PathBuf {
    if !multiple {
        return base.to_path_buf();
    }
    let mut name = base.as_os_str().to_os_string();
    name.push(".");
    name.push(protocol_name(protocol));
    PathBuf::from(name)
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

fn print_human_report(report: &ProbeReport) {
    println!(
        "camera: {} firmware {} serial {}",
        report.camera.model_name.as_deref().unwrap_or("unknown"),
        report
            .camera
            .firmware_version
            .as_deref()
            .unwrap_or("unknown"),
        report.camera.serial_number.as_deref().unwrap_or("unknown")
    );
    println!(
        "usb-net: interface={} host={} camera={} battery={}% overheat={} busy={}",
        report.camera.interface,
        report.camera.host_ip,
        report.camera.camera_ip,
        report
            .camera
            .battery_percent
            .map(|value| value.to_string())
            .unwrap_or_else(|| "?".to_string()),
        report.camera.overheating,
        report.camera.system_busy
    );
    if let Some(preview) = &report.preview {
        println!(
            "preview: {} in {:.1} ms{}",
            if preview.success { "ok" } else { "failed" },
            preview.latency_ms,
            preview
                .error
                .as_ref()
                .map(|err| format!(" ({err})"))
                .unwrap_or_default()
        );
    }
    for protocol in &report.protocols {
        println!(
            "{}: frames={} corrupt={} fps={:.2} payload={:.2} Mbps network={:.2} Mbps b-frames={}",
            protocol.protocol,
            protocol.frames,
            protocol.corrupt_aus,
            protocol.fps,
            protocol.payload_bitrate_mbps,
            protocol.network_bitrate_mbps,
            protocol.b_frames_present
        );
        println!(
            "  latency: start={} rtsp-port={} tcp-connect={} rtsp-setup={} first-au={} first-idr={} warm-restart={} ms",
            fmt_ms(protocol.start_command_ms),
            fmt_ms(protocol.rtsp_port_ready_ms),
            fmt_ms(protocol.tcp_connect_ms),
            fmt_ms(protocol.rtsp_setup_ms),
            fmt_ms(protocol.first_au_ms),
            fmt_ms(protocol.first_idr_ms),
            fmt_ms(protocol.warm_restart_ms)
        );
        println!(
            "  idr-indices={:?} gop-lengths={:?} final-stop={}",
            protocol.idr_indices,
            protocol.gop_lengths,
            if protocol.clean_final_stop {
                "clean"
            } else {
                "failed"
            }
        );
        if let Some(sps) = &protocol.sps {
            println!(
                "  sps: {} {}x{} {} bits full-range={} primaries={} transfer={} matrix={} vui-fps={}",
                sps.profile_level,
                sps.width,
                sps.height,
                sps.bit_depth_luma,
                sps.video_full_range_flag,
                fmt_opt_u8(sps.colour_primaries),
                fmt_opt_u8(sps.transfer_characteristics),
                fmt_opt_u8(sps.matrix_coefficients),
                sps.vui_fps
                    .map(|fps| format!("{fps:.3}"))
                    .unwrap_or_else(|| "?".to_string())
            );
        }
        if let Some(path) = &protocol.save_h264 {
            println!("  saved-h264: {path}");
        }
        if let Some(error) = &protocol.error {
            println!("  error: {error}");
        }
    }
    for warning in &report.warnings {
        println!("warning: {warning}");
    }
}

fn fmt_ms(value: Option<f64>) -> String {
    value
        .map(|value| format!("{value:.1}"))
        .unwrap_or_else(|| "-".to_string())
}

fn fmt_opt_u8(value: Option<u8>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unspecified".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::thread;

    fn mpeg_crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte) << 24;
            for _ in 0..8 {
                if crc & 0x8000_0000 != 0 {
                    crc = (crc << 1) ^ 0x04C1_1DB7;
                } else {
                    crc <<= 1;
                }
            }
        }
        crc
    }

    fn with_crc(mut body: Vec<u8>) -> Vec<u8> {
        let crc = mpeg_crc32(&body);
        body.extend_from_slice(&crc.to_be_bytes());
        body
    }

    fn pat(pmt_pid: u16) -> Vec<u8> {
        let mut body = vec![0x00, 0xB0, 13, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01];
        let pid = 0xE000 | pmt_pid;
        body.push((pid >> 8) as u8);
        body.push(pid as u8);
        let mut payload = vec![0x00];
        payload.extend(with_crc(body));
        payload
    }

    fn pmt(streams: &[(u8, u16)]) -> Vec<u8> {
        let section_length = 13 + streams.len() * 5;
        let mut body = vec![
            0x02,
            0xB0 | ((section_length >> 8) as u8),
            (section_length & 0xFF) as u8,
            0x00,
            0x01,
            0xC1,
            0x00,
            0x00,
        ];
        let pcr = 0xE000 | streams.first().map(|s| s.1).unwrap_or(0x100);
        body.push((pcr >> 8) as u8);
        body.push(pcr as u8);
        body.push(0xF0);
        body.push(0x00);
        for &(stream_type, pid) in streams {
            body.push(stream_type);
            let epid = 0xE000 | pid;
            body.push((epid >> 8) as u8);
            body.push(epid as u8);
            body.push(0xF0);
            body.push(0x00);
        }
        let mut payload = vec![0x00];
        payload.extend(with_crc(body));
        payload
    }

    fn ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; 188] {
        assert!(payload.len() <= 184);
        let mut pkt = [0xFFu8; 188];
        pkt[0] = 0x47;
        pkt[1] = ((pusi as u8) << 6) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = pid as u8;
        if payload.len() == 184 {
            pkt[3] = 0x10 | (cc & 0x0F);
            pkt[4..].copy_from_slice(payload);
            return pkt;
        }
        let afl = 183 - payload.len();
        pkt[3] = 0x30 | (cc & 0x0F);
        pkt[4] = afl as u8;
        if afl > 0 {
            pkt[5] = 0x00;
            for byte in pkt.iter_mut().skip(6).take(afl - 1) {
                *byte = 0xFF;
            }
        }
        let off = 5 + afl;
        pkt[off..off + payload.len()].copy_from_slice(payload);
        pkt
    }

    fn table_packets() -> Vec<u8> {
        let pat = ts_packet(0, true, 0, &pat(0x1000));
        let pmt = ts_packet(0x1000, true, 0, &pmt(&[(0x1B, 0x0101)]));
        let mut bytes = Vec::with_capacity(376);
        bytes.extend_from_slice(&pat);
        bytes.extend_from_slice(&pmt);
        bytes
    }

    fn json_response(status: u16, reason: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn read_request_head(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 2048];
        while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            let n = stream.read(&mut chunk).expect("read mock request");
            assert!(n > 0, "connection closed before HTTP headers completed");
            bytes.extend_from_slice(&chunk[..n]);
            assert!(bytes.len() < 16 * 1024, "test request too large");
        }
        String::from_utf8(bytes).unwrap()
    }

    fn spawn_one_response(response: String) -> (GoProClient, thread::JoinHandle<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = match listener.local_addr().unwrap() {
            std::net::SocketAddr::V4(addr) => addr,
            std::net::SocketAddr::V6(_) => unreachable!("loopback listener is IPv4"),
        };
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = read_request_head(&mut stream);
            stream.write_all(response.as_bytes()).unwrap();
            request
        });
        let client = GoProClient::with_camera_addr(addr, Ipv4Addr::LOCALHOST)
            .with_connect_timeout(Duration::from_secs(1))
            .with_read_timeout(Duration::from_secs(1));
        (client, handle)
    }

    #[test]
    fn hot_camera_requires_explicit_override() {
        assert!(check_temperature(true, false).is_err());
        assert!(check_temperature(false, false).is_ok());
        assert!(check_temperature(true, true).is_ok());
    }

    #[test]
    fn active_daemon_requires_explicit_override() {
        use std::os::unix::net::UnixListener;
        let path =
            std::env::temp_dir().join(format!("frameline-probe-{}.sock", std::process::id()));
        let mut args = ProbeArgs {
            socket: Some(path.clone()),
            ..Default::default()
        };
        let listener = UnixListener::bind(&path).unwrap();
        assert!(check_daemon(&args).is_err());

        args.force = true;
        assert!(check_daemon(&args).is_ok());

        drop(listener);
        args.force = false;
        assert!(check_daemon(&args).is_ok());
        std::fs::remove_file(path).unwrap();
        assert!(check_daemon(&args).is_ok());
    }

    #[test]
    fn bound_rtsp_retries_return_the_first_connected_socket() {
        let camera = Ipv4Addr::new(127, 0, 0, 51);
        let host = Ipv4Addr::new(127, 0, 0, 50);
        let mut attempts = 0;
        let (socket, _) = connect_rtsp(
            camera,
            host,
            Duration::from_secs(1),
            |remote, local, timeout| {
                assert_eq!((remote, local), (camera, host));
                assert!(timeout <= Duration::from_millis(200));
                attempts += 1;
                if attempts == 1 {
                    Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into())
                } else {
                    Ok(attempts)
                }
            },
        )
        .unwrap();
        assert_eq!((socket, attempts), (2, 2));
        assert!(connect_rtsp::<()>(camera, host, Duration::ZERO, |_, _, _| panic!()).is_err());
    }

    #[test]
    fn no_stop_before_capture_attempt() {
        let attempted = Rc::new(Cell::new(false));
        let errors = Rc::new(RefCell::new(Vec::new()));
        let client = GoProClient::new(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST);
        drop(StopGuard {
            armed: false,
            client: &client,
            attempted: attempted.clone(),
            errors: errors.clone(),
        });
        assert!(!attempted.get());
        assert!(errors.borrow().is_empty());
    }

    #[test]
    fn both_protocol_save_paths_are_distinct() {
        let base = Path::new("capture.h264");
        assert_eq!(
            protocol_save_path(base, StreamProtocol::Rtsp, true),
            PathBuf::from("capture.h264.rtsp")
        );
        assert_eq!(
            protocol_save_path(base, StreamProtocol::Ts, true),
            PathBuf::from("capture.h264.ts")
        );
        assert_eq!(
            protocol_save_path(base, StreamProtocol::Rtsp, false),
            PathBuf::from("capture.h264")
        );
    }

    #[test]
    fn ts_framer_consumes_syncless_window_and_resynchronizes() {
        let mut framer = TsFramer::new();
        assert!(framer.push_datagram(&[0u8; 188]).unwrap().is_empty());
        assert!(framer.pending.is_empty());

        assert!(framer.push_datagram(&table_packets()).unwrap().is_empty());
        assert!(framer.pending.is_empty());
        assert_eq!(framer.demuxer.video_pid(), Some(0x0101));
    }

    #[test]
    fn ts_framer_preserves_trailing_packet_bytes() {
        let packets = table_packets();
        let split = 100;
        let mut framer = TsFramer::new();
        assert!(framer.push_datagram(&packets[..split]).unwrap().is_empty());
        assert_eq!(framer.pending, packets[..split]);
        assert!(framer.push_datagram(&packets[split..]).unwrap().is_empty());
        assert!(framer.pending.is_empty());
        assert_eq!(framer.demuxer.video_pid(), Some(0x0101));
    }

    #[test]
    fn clean_final_stop_requires_a_successful_attempt() {
        assert!(!clean_final_stop(false, &[]));
        assert!(clean_final_stop(true, &[]));
        assert!(!clean_final_stop(true, &["stop failed".to_string()]));
    }

    #[test]
    fn stop_guard_marks_attempt_and_records_success_or_failure() {
        let (client, server) = spawn_one_response(json_response(200, "OK", "{}"));
        let attempted: StopAttempted = Rc::new(Cell::new(false));
        let errors: StopErrors = Rc::new(RefCell::new(Vec::new()));
        {
            let mut guard = StopGuard {
                armed: false,
                client: &client,
                attempted: Rc::clone(&attempted),
                errors: Rc::clone(&errors),
            };
            guard.attempt(|_| Ok(())).unwrap();
            assert!(!clean_final_stop(attempted.get(), &errors.borrow()));
        }
        assert!(attempted.get());
        assert!(errors.borrow().is_empty());
        assert!(clean_final_stop(attempted.get(), &errors.borrow()));
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("GET /gopro/webcam/stop HTTP/1.1")
        );

        let (client, server) =
            spawn_one_response(json_response(500, "Internal Server Error", "{\"error\":4}"));
        let attempted: StopAttempted = Rc::new(Cell::new(false));
        let errors: StopErrors = Rc::new(RefCell::new(Vec::new()));
        {
            let mut guard = StopGuard {
                armed: false,
                client: &client,
                attempted: Rc::clone(&attempted),
                errors: Rc::clone(&errors),
            };
            guard.attempt(|_| Ok(())).unwrap();
        }
        assert!(attempted.get());
        assert_eq!(errors.borrow().len(), 1);
        assert!(!clean_final_stop(attempted.get(), &errors.borrow()));
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("GET /gopro/webcam/stop HTTP/1.1")
        );
    }
}
