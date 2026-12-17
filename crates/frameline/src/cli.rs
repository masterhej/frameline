use std::path::PathBuf;

use frameline_frame::{AntiFlicker, GradeParams, StreamProtocol, WebcamFov, WebcamRes};

use crate::ipc::default_socket_path;

pub const HELP: &str = "frameline - GoPro HERO13 virtual camera control

USAGE:
    frameline probe [OPTIONS]
    frameline status [--json] [--socket PATH]
    frameline watch [--interval SECS] [--socket PATH]
    frameline set [GRADE OR CAMERA OPTIONS] [--socket PATH]
    frameline privacy [on|off|toggle] [--socket PATH]
    frameline stop [--socket PATH]
    frameline doctor [--socket PATH]

PROBE OPTIONS:
    --protocol rtsp|ts|both   Ingest protocol (default: rtsp)
    --duration SECS           Capture measurement duration (default: 5)
    --save-h264 PATH          Save Annex-B H.264 elementary stream
    --probe-preview           Also check the webcam preview endpoint
    --socket PATH             Check this daemon socket before capture
    --force                   Override daemon and overheating safeguards
    --json                    Print the complete probe report as JSON

SET GRADE OPTIONS:
    --zoom FLOAT              Digital zoom, clamped to 1.0..=1.4
    --pan-x FLOAT             Horizontal pan in -1.0..=1.0
    --pan-y FLOAT             Vertical pan in -1.0..=1.0
    --rotate DEG              0, 90, 180, or 270
    --mirror [BOOL]           Horizontal mirror (bare flag means true)
    --deband FLOAT            Deband/dither strength 0.0..=1.0
    --cas FLOAT               FidelityFX CAS strength 0.0..=1.0
    --exposure FLOAT          Exposure compensation -2.0..=2.0 EV
    --contrast FLOAT          Contrast multiplier 0.5..=1.5
    --saturation FLOAT        Saturation multiplier 0.0..=2.0
    --full-range-yuv [BOOL]   Preserve full-range YUV output

SET CAMERA OPTIONS:
    --fov wide|narrow|superview|linear
    --res 720|1080
    --protocol rtsp|ts
    --antiflicker 50|60
    --always-on [BOOL]        Keep the camera streaming without consumers

The daemon IPC socket defaults to $XDG_RUNTIME_DIR/frameline.sock.
Specify --socket PATH when XDG_RUNTIME_DIR is unset.
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeProtocol {
    Rtsp,
    Ts,
    Both,
}

impl ProbeProtocol {
    pub fn protocols(self) -> &'static [StreamProtocol] {
        match self {
            Self::Rtsp => &[StreamProtocol::Rtsp],
            Self::Ts => &[StreamProtocol::Ts],
            Self::Both => &[StreamProtocol::Rtsp, StreamProtocol::Ts],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeArgs {
    pub protocol: ProbeProtocol,
    pub duration_secs: f64,
    pub save_h264: Option<PathBuf>,
    pub probe_preview: bool,
    pub force: bool,
    pub socket: Option<PathBuf>,
    pub json: bool,
}

impl Default for ProbeArgs {
    fn default() -> Self {
        Self {
            protocol: ProbeProtocol::Rtsp,
            duration_secs: 5.0,
            save_h264: None,
            probe_preview: false,
            force: false,
            socket: None,
            json: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StatusArgs {
    pub json: bool,
    pub socket: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WatchArgs {
    pub interval_secs: f64,
    pub socket: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivacyAction {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrivacyArgs {
    pub action: PrivacyAction,
    pub socket: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SocketArgs {
    pub socket: PathBuf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GradeOverrides {
    pub zoom: Option<f32>,
    pub pan_x: Option<f32>,
    pub pan_y: Option<f32>,
    pub rotate_deg: Option<u16>,
    pub mirror: Option<bool>,
    pub deband: Option<f32>,
    pub cas: Option<f32>,
    pub exposure_ev: Option<f32>,
    pub contrast: Option<f32>,
    pub saturation: Option<f32>,
    pub preserve_full_range_yuv: Option<bool>,
}

impl GradeOverrides {
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// Apply the explicitly provided fields over the daemon's current grade.
    pub fn merge(self, base: GradeParams) -> GradeParams {
        GradeParams {
            zoom: self.zoom.unwrap_or(base.zoom),
            pan_x: self.pan_x.unwrap_or(base.pan_x),
            pan_y: self.pan_y.unwrap_or(base.pan_y),
            rotate_deg: self.rotate_deg.unwrap_or(base.rotate_deg),
            mirror: self.mirror.unwrap_or(base.mirror),
            deband: self.deband.unwrap_or(base.deband),
            cas: self.cas.unwrap_or(base.cas),
            exposure_ev: self.exposure_ev.unwrap_or(base.exposure_ev),
            contrast: self.contrast.unwrap_or(base.contrast),
            saturation: self.saturation.unwrap_or(base.saturation),
            preserve_full_range_yuv: self
                .preserve_full_range_yuv
                .unwrap_or(base.preserve_full_range_yuv),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CameraOverrides {
    pub res: Option<WebcamRes>,
    pub fov: Option<WebcamFov>,
    pub protocol: Option<StreamProtocol>,
    pub anti_flicker: Option<AntiFlicker>,
}

impl CameraOverrides {
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetArgs {
    pub grade: GradeOverrides,
    pub camera: CameraOverrides,
    pub always_on: Option<bool>,
    pub socket: PathBuf,
}

impl SetArgs {
    pub fn is_empty(&self) -> bool {
        self.grade.is_empty() && self.camera.is_empty() && self.always_on.is_none()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CliCommand {
    Help,
    Probe(ProbeArgs),
    Status(StatusArgs),
    Watch(WatchArgs),
    Set(SetArgs),
    Privacy(PrivacyArgs),
    Stop(SocketArgs),
    Doctor(Option<PathBuf>),
}

pub fn parse_args<I, S>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }

    let rest = &args[1..];
    match args[0].as_str() {
        "probe" => parse_probe(rest).map(CliCommand::Probe),
        "status" => parse_status(rest).map(CliCommand::Status),
        "watch" => parse_watch(rest).map(CliCommand::Watch),
        "set" => parse_set(rest).map(CliCommand::Set),
        "privacy" => parse_privacy(rest).map(CliCommand::Privacy),
        "stop" => Ok(CliCommand::Stop(SocketArgs {
            socket: resolve_socket(parse_socket_only(rest, "stop")?)?,
        })),
        "doctor" => parse_socket_only(rest, "doctor").map(CliCommand::Doctor),
        "-V" | "--version" => Ok(CliCommand::Help),
        other => Err(format!(
            "unknown subcommand {other:?}; run frameline --help"
        )),
    }
}

fn parse_probe(args: &[String]) -> Result<ProbeArgs, String> {
    let mut out = ProbeArgs::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if is_help(arg) {
            return Err(help_requested());
        } else if let Some(inline) = long_value(arg, "--protocol") {
            let value = take_value(args, &mut i, inline, "--protocol")?;
            out.protocol = parse_probe_protocol(&value)?;
        } else if let Some(inline) = long_value(arg, "--duration") {
            let value = take_value(args, &mut i, inline, "--duration")?;
            out.duration_secs = parse_positive_secs(&value, "--duration")?;
        } else if let Some(inline) = long_value(arg, "--save-h264") {
            let value = take_value(args, &mut i, inline, "--save-h264")?;
            out.save_h264 = Some(PathBuf::from(value));
        } else if arg == "--force" {
            out.force = true;
        } else if let Some(inline) = long_value(arg, "--socket") {
            out.socket = Some(take_value(args, &mut i, inline, "--socket")?.into());
        } else if arg == "--probe-preview" {
            out.probe_preview = true;
        } else if arg == "--json" {
            out.json = true;
        } else {
            return Err(format!("unknown probe option {arg:?}"));
        }
        i += 1;
    }
    Ok(out)
}

pub fn resolve_socket(socket: Option<PathBuf>) -> Result<PathBuf, String> {
    match socket {
        Some(path) if path.as_os_str().is_empty() => {
            Err("--socket requires a non-empty path".into())
        }
        Some(path) => Ok(path),
        None => default_socket_path(),
    }
}

fn parse_status(args: &[String]) -> Result<StatusArgs, String> {
    let mut socket = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if is_help(arg) {
            return Err(help_requested());
        } else if let Some(inline) = long_value(arg, "--socket") {
            socket = Some(take_value(args, &mut i, inline, "--socket")?.into());
        } else if arg == "--json" {
            json = true;
        } else {
            return Err(format!("unknown status option {arg:?}"));
        }
        i += 1;
    }
    Ok(StatusArgs {
        json,
        socket: resolve_socket(socket)?,
    })
}

fn parse_watch(args: &[String]) -> Result<WatchArgs, String> {
    let mut socket = None;
    let mut interval_secs = 1.0;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if is_help(arg) {
            return Err(help_requested());
        } else if let Some(inline) = long_value(arg, "--interval") {
            let value = take_value(args, &mut i, inline, "--interval")?;
            interval_secs = parse_positive_secs(&value, "--interval")?;
        } else if let Some(inline) = long_value(arg, "--socket") {
            socket = Some(take_value(args, &mut i, inline, "--socket")?.into());
        } else {
            return Err(format!("unknown watch option {arg:?}"));
        }
        i += 1;
    }
    Ok(WatchArgs {
        interval_secs,
        socket: resolve_socket(socket)?,
    })
}

fn parse_privacy(args: &[String]) -> Result<PrivacyArgs, String> {
    let mut action = PrivacyAction::Toggle;
    let mut action_seen = false;
    let mut socket = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if is_help(arg) {
            return Err(help_requested());
        } else if let Some(inline) = long_value(arg, "--socket") {
            socket = Some(take_value(args, &mut i, inline, "--socket")?.into());
        } else if !arg.starts_with('-') && !action_seen {
            action = match arg.as_str() {
                "on" => PrivacyAction::On,
                "off" => PrivacyAction::Off,
                "toggle" => PrivacyAction::Toggle,
                other => {
                    return Err(format!(
                        "privacy action must be on, off, or toggle, got {other:?}"
                    ));
                }
            };
            action_seen = true;
        } else {
            return Err(format!("unknown privacy option {arg:?}"));
        }
        i += 1;
    }
    Ok(PrivacyArgs {
        action,
        socket: resolve_socket(socket)?,
    })
}

fn parse_socket_only(args: &[String], command: &str) -> Result<Option<PathBuf>, String> {
    let mut socket = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if is_help(arg) {
            return Err(help_requested());
        } else if let Some(inline) = long_value(arg, "--socket") {
            socket = Some(take_value(args, &mut i, inline, "--socket")?.into());
        } else {
            return Err(format!("unknown {command} option {arg:?}"));
        }
        i += 1;
    }
    Ok(socket)
}

fn parse_set(args: &[String]) -> Result<SetArgs, String> {
    let mut socket = None;
    let mut out = SetArgs {
        grade: GradeOverrides::default(),
        camera: CameraOverrides::default(),
        always_on: None,
        socket: PathBuf::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if is_help(arg) {
            return Err(help_requested());
        } else if let Some(inline) = long_value(arg, "--socket") {
            socket = Some(take_value(args, &mut i, inline, "--socket")?.into());
        } else if let Some(inline) = long_value(arg, "--zoom") {
            out.grade.zoom = Some(parse_f32(
                &take_value(args, &mut i, inline, "--zoom")?,
                "--zoom",
            )?);
        } else if let Some(inline) = long_value(arg, "--pan-x") {
            out.grade.pan_x = Some(parse_f32(
                &take_value(args, &mut i, inline, "--pan-x")?,
                "--pan-x",
            )?);
        } else if let Some(inline) = long_value(arg, "--pan-y") {
            out.grade.pan_y = Some(parse_f32(
                &take_value(args, &mut i, inline, "--pan-y")?,
                "--pan-y",
            )?);
        } else if let Some(inline) = long_value(arg, "--rotate") {
            let value = take_value(args, &mut i, inline, "--rotate")?;
            let rotate = value
                .parse::<u16>()
                .map_err(|_| format!("--rotate expects 0, 90, 180, or 270, got {value:?}"))?;
            if !matches!(rotate, 0 | 90 | 180 | 270) {
                return Err(format!(
                    "--rotate expects 0, 90, 180, or 270, got {value:?}"
                ));
            }
            out.grade.rotate_deg = Some(rotate);
        } else if let Some(inline) = long_value(arg, "--mirror") {
            out.grade.mirror = Some(parse_optional_bool(args, &mut i, inline, "--mirror")?);
        } else if let Some(inline) = long_value(arg, "--deband") {
            out.grade.deband = Some(parse_f32(
                &take_value(args, &mut i, inline, "--deband")?,
                "--deband",
            )?);
        } else if let Some(inline) = long_value(arg, "--cas") {
            out.grade.cas = Some(parse_f32(
                &take_value(args, &mut i, inline, "--cas")?,
                "--cas",
            )?);
        } else if let Some(inline) = long_value(arg, "--exposure") {
            out.grade.exposure_ev = Some(parse_f32(
                &take_value(args, &mut i, inline, "--exposure")?,
                "--exposure",
            )?);
        } else if let Some(inline) = long_value(arg, "--contrast") {
            out.grade.contrast = Some(parse_f32(
                &take_value(args, &mut i, inline, "--contrast")?,
                "--contrast",
            )?);
        } else if let Some(inline) = long_value(arg, "--saturation") {
            out.grade.saturation = Some(parse_f32(
                &take_value(args, &mut i, inline, "--saturation")?,
                "--saturation",
            )?);
        } else if let Some(inline) = long_value(arg, "--full-range-yuv") {
            out.grade.preserve_full_range_yuv = Some(parse_optional_bool(
                args,
                &mut i,
                inline,
                "--full-range-yuv",
            )?);
        } else if let Some(inline) = long_value(arg, "--fov") {
            let value = take_value(args, &mut i, inline, "--fov")?;
            out.camera.fov = Some(parse_fov(&value)?);
        } else if let Some(inline) = long_value(arg, "--res") {
            let value = take_value(args, &mut i, inline, "--res")?;
            out.camera.res = Some(parse_res(&value)?);
        } else if let Some(inline) = long_value(arg, "--protocol") {
            let value = take_value(args, &mut i, inline, "--protocol")?;
            out.camera.protocol = Some(parse_stream_protocol(&value)?);
        } else if let Some(inline) = long_value(arg, "--antiflicker") {
            let value = take_value(args, &mut i, inline, "--antiflicker")?;
            out.camera.anti_flicker = Some(parse_antiflicker(&value)?);
        } else if let Some(inline) = long_value(arg, "--always-on") {
            out.always_on = Some(parse_optional_bool(args, &mut i, inline, "--always-on")?);
        } else {
            return Err(format!("unknown set option {arg:?}"));
        }
        i += 1;
    }
    if out.is_empty() {
        return Err("set requires at least one grade, camera, or always-on option".to_string());
    }
    out.socket = resolve_socket(socket)?;
    Ok(out)
}

fn is_help(arg: &str) -> bool {
    matches!(arg, "-h" | "--help")
}

fn help_requested() -> String {
    "help requested; run frameline --help".to_string()
}

fn long_value(arg: &str, name: &str) -> Option<Option<String>> {
    if arg == name {
        return Some(None);
    }
    let prefix = format!("{name}=");
    arg.strip_prefix(&prefix)
        .map(|value| Some(value.to_string()))
}

fn take_value(
    args: &[String],
    index: &mut usize,
    inline: Option<String>,
    name: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(format!("{name} requires a non-empty value"));
        }
        return Ok(value);
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{name} requires a value"))
}

fn parse_optional_bool(
    args: &[String],
    index: &mut usize,
    inline: Option<String>,
    name: &str,
) -> Result<bool, String> {
    if let Some(value) = inline {
        return parse_bool(&value, name);
    }
    if let Some(next) = args.get(*index + 1)
        && is_bool_literal(next)
    {
        *index += 1;
        return parse_bool(next, name);
    }
    Ok(true)
}

fn is_bool_literal(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "false" | "on" | "off" | "yes" | "no" | "1" | "0"
    )
}

fn parse_bool(value: &str, name: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Ok(true),
        "false" | "off" | "no" | "0" => Ok(false),
        _ => Err(format!("{name} expects a boolean, got {value:?}")),
    }
}

fn parse_f32(value: &str, name: &str) -> Result<f32, String> {
    value
        .parse::<f32>()
        .map_err(|_| format!("{name} expects a floating-point value, got {value:?}"))
}

fn parse_positive_secs(value: &str, name: &str) -> Result<f64, String> {
    let parsed = value
        .parse::<f64>()
        .map_err(|_| format!("{name} expects seconds as a number, got {value:?}"))?;
    if !parsed.is_finite() || parsed <= 0.0 || parsed > 86_400.0 {
        return Err(format!(
            "{name} must be a positive finite number of seconds no greater than 86400"
        ));
    }
    Ok(parsed)
}

fn parse_probe_protocol(value: &str) -> Result<ProbeProtocol, String> {
    match value.to_ascii_lowercase().as_str() {
        "rtsp" => Ok(ProbeProtocol::Rtsp),
        "ts" => Ok(ProbeProtocol::Ts),
        "both" => Ok(ProbeProtocol::Both),
        _ => Err(format!(
            "--protocol expects rtsp, ts, or both, got {value:?}"
        )),
    }
}

fn parse_stream_protocol(value: &str) -> Result<StreamProtocol, String> {
    match value.to_ascii_lowercase().as_str() {
        "rtsp" => Ok(StreamProtocol::Rtsp),
        "ts" => Ok(StreamProtocol::Ts),
        _ => Err(format!("--protocol expects rtsp or ts, got {value:?}")),
    }
}

fn parse_fov(value: &str) -> Result<WebcamFov, String> {
    match value.to_ascii_lowercase().as_str() {
        "wide" => Ok(WebcamFov::Wide),
        "narrow" => Ok(WebcamFov::Narrow),
        "superview" | "super-view" => Ok(WebcamFov::SuperView),
        "linear" => Ok(WebcamFov::Linear),
        _ => Err(format!(
            "--fov expects wide, narrow, superview, or linear, got {value:?}"
        )),
    }
}

fn parse_res(value: &str) -> Result<WebcamRes, String> {
    match value.to_ascii_lowercase().as_str() {
        "720" | "720p" | "p720" => Ok(WebcamRes::P720),
        "1080" | "1080p" | "p1080" => Ok(WebcamRes::P1080),
        _ => Err(format!("--res expects 720 or 1080, got {value:?}")),
    }
}

fn parse_antiflicker(value: &str) -> Result<AntiFlicker, String> {
    match value.to_ascii_lowercase().as_str() {
        "50" | "50hz" | "hz50" => Ok(AntiFlicker::Hz50),
        "60" | "60hz" | "hz60" => Ok(AntiFlicker::Hz60),
        _ => Err(format!("--antiflicker expects 50 or 60, got {value:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(argv: &[&str]) -> Result<CliCommand, String> {
        parse_args(argv.iter().copied())
    }

    #[test]
    fn parses_probe_flags() {
        let cmd = parse(&[
            "probe",
            "--protocol",
            "both",
            "--duration=2.5",
            "--save-h264",
            "capture.h264",
            "--probe-preview",
            "--force",
            "--socket=custom.sock",
            "--json",
        ])
        .unwrap();
        let CliCommand::Probe(args) = cmd else {
            panic!("expected probe");
        };
        assert_eq!(args.protocol, ProbeProtocol::Both);
        assert_eq!(args.duration_secs, 2.5);
        assert_eq!(args.save_h264, Some(PathBuf::from("capture.h264")));
        assert!(args.probe_preview);
        assert!(args.force);
        assert!(!ProbeArgs::default().force);
        assert_eq!(args.socket, Some("custom.sock".into()));
        assert!(args.json);
    }

    #[test]
    fn parses_negative_pan_values() {
        let cmd = parse(&[
            "set",
            "--pan-x",
            "-0.25",
            "--pan-y=-0.5",
            "--socket=ctl.sock",
        ])
        .unwrap();
        let CliCommand::Set(args) = cmd else {
            panic!("expected set");
        };
        assert_eq!(args.grade.pan_x, Some(-0.25));
        assert_eq!(args.grade.pan_y, Some(-0.5));
    }

    #[test]
    fn parses_set_grade_camera_and_boolean_forms() {
        let cmd = parse(&[
            "set",
            "--zoom",
            "1.2",
            "--rotate",
            "90",
            "--mirror",
            "--full-range-yuv=false",
            "--deband",
            "0.4",
            "--cas",
            "0.5",
            "--exposure",
            "-0.25",
            "--contrast",
            "1.1",
            "--saturation",
            "0.9",
            "--fov",
            "linear",
            "--res",
            "1080",
            "--protocol",
            "rtsp",
            "--antiflicker",
            "50",
            "--always-on",
            "off",
            "--socket",
            "test.sock",
        ])
        .unwrap();
        let CliCommand::Set(args) = cmd else {
            panic!("expected set");
        };
        assert_eq!(args.grade.zoom, Some(1.2));
        assert_eq!(args.grade.rotate_deg, Some(90));
        assert_eq!(args.grade.mirror, Some(true));
        assert_eq!(args.grade.preserve_full_range_yuv, Some(false));
        assert_eq!(args.camera.fov, Some(WebcamFov::Linear));
        assert_eq!(args.camera.res, Some(WebcamRes::P1080));
        assert_eq!(args.camera.protocol, Some(StreamProtocol::Rtsp));
        assert_eq!(args.camera.anti_flicker, Some(AntiFlicker::Hz50));
        assert_eq!(args.always_on, Some(false));
        assert_eq!(args.socket, PathBuf::from("test.sock"));
    }

    #[test]
    fn rejects_empty_set_and_bad_values() {
        assert!(parse(&["set"]).is_err());
        assert!(parse(&["probe", "--duration", "0"]).is_err());
        assert!(parse(&["probe", "--duration", "86400"]).is_ok());
        assert!(parse(&["probe", "--duration", "86400.01"]).is_err());
        assert!(parse(&["watch", "--interval", "86400.01"]).is_err());
        assert!(parse(&["set", "--rotate", "45"]).is_err());
        assert!(parse(&["set", "--protocol", "both"]).is_err());
        assert!(parse(&["privacy", "sometimes"]).is_err());
    }

    #[test]
    fn parses_privacy_and_socket_commands() {
        assert_eq!(parse(&["doctor"]).unwrap(), CliCommand::Doctor(None));
        assert_eq!(
            parse(&["doctor", "--socket=ctl"]).unwrap(),
            CliCommand::Doctor(Some("ctl".into()))
        );
        for cmd in ["watch", "status", "stop", "privacy"] {
            assert!(parse(&[cmd, "--socket=ctl"]).is_ok());
        }
        let CliCommand::Privacy(args) = parse(&["privacy", "off", "--socket", "ctl.sock"]).unwrap()
        else {
            panic!("expected privacy");
        };
        assert_eq!(args.action, PrivacyAction::Off);
        assert_eq!(args.socket, PathBuf::from("ctl.sock"));

        let CliCommand::Stop(args) = parse(&["stop", "--socket=ctl.sock"]).unwrap() else {
            panic!("expected stop");
        };
        assert_eq!(args.socket, PathBuf::from("ctl.sock"));
    }

    #[test]
    fn grade_overrides_merge_validate_and_clamp() {
        let base = GradeParams {
            zoom: 1.1,
            pan_x: 0.2,
            mirror: true,
            ..GradeParams::default()
        };
        let overrides = GradeOverrides {
            zoom: Some(9.0),
            pan_y: Some(-0.4),
            cas: Some(2.0),
            mirror: Some(false),
            ..GradeOverrides::default()
        };
        let merged = overrides.merge(base).validated().unwrap();
        assert_eq!(merged.zoom, 1.4);
        assert_eq!(merged.pan_x, 0.2);
        assert_eq!(merged.pan_y, -0.4);
        assert_eq!(merged.cas, 1.0);
        assert!(!merged.mirror);

        let invalid = GradeOverrides {
            rotate_deg: Some(45),
            ..GradeOverrides::default()
        }
        .merge(base)
        .validated();
        assert!(invalid.is_err());

        let invalid_pan = GradeOverrides {
            pan_x: Some(1.5),
            ..GradeOverrides::default()
        }
        .merge(base)
        .validated();
        assert!(invalid_pan.is_err());
    }
}
