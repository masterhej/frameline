mod cli;
mod doctor;
mod ipc;
mod probe;

use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use cli::{CliCommand, PrivacyAction, SetArgs, StatusArgs, WatchArgs};
use frameline_frame::{ControlRequest, ControlResponse, DaemonStatus};

fn main() {
    let parsed = cli::parse_args(std::env::args().skip(1));
    let command = match parsed {
        Ok(command) => command,
        Err(err) if err.starts_with("help requested") => {
            print!("{}", cli::HELP);
            return;
        }
        Err(err) => {
            eprintln!("frameline: {err}");
            std::process::exit(2);
        }
    };

    let result = match command {
        CliCommand::Help => {
            print!("{}", cli::HELP);
            Ok(())
        }
        CliCommand::Probe(args) => probe::run(&args),
        CliCommand::Status(args) => status_command(&args),
        CliCommand::Watch(args) => watch_command(&args),
        CliCommand::Set(args) => set_command(&args),
        CliCommand::Privacy(args) => {
            let request = match args.action {
                PrivacyAction::On => ControlRequest::SetPrivacy { enabled: true },
                PrivacyAction::Off => ControlRequest::SetPrivacy { enabled: false },
                PrivacyAction::Toggle => ControlRequest::TogglePrivacy,
            };
            send_ack(&args.socket, request)
        }
        CliCommand::Stop(args) => send_ack(&args.socket, ControlRequest::Shutdown),
        CliCommand::Doctor(args) => doctor::run(&args.socket),
    };

    if let Err(err) = result {
        eprintln!("frameline: {err}");
        std::process::exit(1);
    }
}

fn status_command(args: &StatusArgs) -> Result<(), String> {
    let status = fetch_status(&args.socket)?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&status)
                .map_err(|err| format!("failed to serialize daemon status: {err}"))?
        );
    } else {
        print_status(&status);
    }
    Ok(())
}

fn watch_command(args: &WatchArgs) -> Result<(), String> {
    let interval = Duration::from_secs_f64(args.interval_secs);
    loop {
        match fetch_status(&args.socket) {
            Ok(status) => println!(
                "camera={} output={} privacy={} consumers(pipewire/obs/v4l2)={}/{}/{} fps={:.2} bitrate={:.2} Mbps battery={}",
                status.camera_state,
                status.output_state,
                status.privacy,
                status.pipewire_consumers,
                status.obs_plugin_consumers,
                status.v4l2_consumers,
                status.stats.fps,
                status.stats.bitrate_mbps,
                status
                    .telemetry
                    .battery_percent
                    .map(|value| format!("{value}%"))
                    .unwrap_or_else(|| "?".to_string())
            ),
            Err(err) => eprintln!("frameline watch: {err}"),
        }
        sleep(interval);
    }
}

fn set_command(args: &SetArgs) -> Result<(), String> {
    if !args.grade.is_empty() {
        let current = fetch_status(&args.socket)?.grade;
        let params = args
            .grade
            .merge(current)
            .validated()
            .map_err(|err| format!("invalid grade parameters: {err}"))?;
        send_ack(&args.socket, ControlRequest::SetGrade { params })?;
    }
    if !args.camera.is_empty() {
        send_ack(
            &args.socket,
            ControlRequest::SetCamera {
                res: args.camera.res,
                fov: args.camera.fov,
                protocol: args.camera.protocol,
                anti_flicker: args.camera.anti_flicker,
            },
        )?;
    }
    if let Some(enabled) = args.always_on {
        send_ack(&args.socket, ControlRequest::SetAlwaysOn { enabled })?;
    }
    Ok(())
}

fn fetch_status(socket: &Path) -> Result<DaemonStatus, String> {
    match ipc::request(socket, &ControlRequest::Status)
        .map_err(|err| format!("failed to query daemon at {}: {err}", socket.display()))?
    {
        ControlResponse::Status { status } => Ok(status),
        ControlResponse::Error { message } => Err(format!("daemon returned an error: {message}")),
        ControlResponse::Ack { message } => {
            Err(format!("daemon returned an unexpected ack: {message}"))
        }
    }
}

fn send_ack(socket: &Path, request: ControlRequest) -> Result<(), String> {
    match ipc::request(socket, &request)
        .map_err(|err| format!("failed to contact daemon at {}: {err}", socket.display()))?
    {
        ControlResponse::Ack { message } => {
            println!("{message}");
            Ok(())
        }
        ControlResponse::Error { message } => Err(format!("daemon returned an error: {message}")),
        ControlResponse::Status { .. } => {
            Err("daemon returned status instead of an acknowledgement".to_string())
        }
    }
}

fn print_status(status: &DaemonStatus) {
    println!("camera state: {}", status.camera_state);
    println!("output state: {}", status.output_state);
    println!("privacy: {}", status.privacy);
    println!("always-on: {}", status.always_on);
    println!(
        "stream: protocol={:?} res={:?} fov={:?} antiflicker={:?}",
        status.protocol, status.res, status.fov, status.anti_flicker
    );
    println!(
        "consumers: pipewire={} obs={} v4l2={}",
        status.pipewire_consumers, status.obs_plugin_consumers, status.v4l2_consumers
    );
    println!(
        "stats: fps={:.2} bitrate={:.2} Mbps decoded={} published={} corrupt-au={}",
        status.stats.fps,
        status.stats.bitrate_mbps,
        status.stats.frames_decoded,
        status.stats.frames_published,
        status.stats.corrupt_aus
    );
    println!(
        "camera: model={} firmware={} battery={} overheat={} busy={}",
        status.telemetry.model_name.as_deref().unwrap_or("unknown"),
        status
            .telemetry
            .firmware_version
            .as_deref()
            .unwrap_or("unknown"),
        status
            .telemetry
            .battery_percent
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "?".to_string()),
        status.telemetry.overheating,
        status.telemetry.system_busy
    );
    println!(
        "grade: zoom={:.2} pan=({:.2},{:.2}) rotate={} mirror={} deband={:.2} cas={:.2} exposure={:.2} contrast={:.2} saturation={:.2} full-range-yuv={}",
        status.grade.zoom,
        status.grade.pan_x,
        status.grade.pan_y,
        status.grade.rotate_deg,
        status.grade.mirror,
        status.grade.deband,
        status.grade.cas,
        status.grade.exposure_ev,
        status.grade.contrast,
        status.grade.saturation,
        status.grade.preserve_full_range_yuv
    );
}
