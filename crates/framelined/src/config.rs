use frameline_frame::{AntiFlicker, StreamProtocol, WebcamFov, WebcamRes};
use std::path::PathBuf;

pub const USAGE: &str = "framelined [--protocol rtsp|ts] [--res 1080|720]
    [--fov linear|wide|narrow|superview] [--antiflicker 60hz|50hz]
    [--drm-device PATH] [--always-on] [--no-v4l2] [--v4l2-device PATH]
    [--socket PATH] [--dmabuf-socket PATH] [--no-nmcli]";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub protocol: StreamProtocol,
    pub res: WebcamRes,
    pub fov: WebcamFov,
    pub anti_flicker: AntiFlicker,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            protocol: StreamProtocol::Rtsp,
            res: WebcamRes::P1080,
            fov: WebcamFov::Linear,
            anti_flicker: AntiFlicker::Hz60,
        }
    }
}

pub struct Config {
    pub camera: Settings,
    pub always_on: bool,
    pub nmcli: bool,
    pub no_v4l2: bool,
    pub v4l2_device: Option<PathBuf>,
    pub drm_device: Option<PathBuf>,
    pub socket: PathBuf,
    pub dmabuf_socket: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            camera: Settings::default(),
            always_on: false,
            nmcli: true,
            no_v4l2: false,
            v4l2_device: None,
            drm_device: None,
            socket: PathBuf::new(),
            dmabuf_socket: PathBuf::new(),
        }
    }
}

impl Config {
    pub fn parse(
        mut args: impl Iterator<Item = String>,
        runtime: Option<PathBuf>,
    ) -> Result<Self, String> {
        let mut config = Self::default();
        while let Some(flag) = args.next() {
            let mut value = || {
                args.next()
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or_else(|| format!("missing value for {flag}"))
            };
            let invalid = || format!("invalid value for {flag}");
            match flag.as_str() {
                "--always-on" => config.always_on = true,
                "--nmcli" => config.nmcli = true,
                "--no-nmcli" => config.nmcli = false,
                "--no-v4l2" => config.no_v4l2 = true,
                "--v4l2-device" => config.v4l2_device = Some(value()?.into()),
                "--drm-device" => config.drm_device = Some(value()?.into()),
                "--socket" => config.socket = value()?.into(),
                "--dmabuf-socket" => config.dmabuf_socket = value()?.into(),
                "--protocol" => {
                    config.camera.protocol = match value()?.as_str() {
                        "rtsp" => StreamProtocol::Rtsp,
                        "ts" => StreamProtocol::Ts,
                        _ => return Err(invalid()),
                    }
                }
                "--res" => {
                    config.camera.res = match value()?.as_str() {
                        "1080" => WebcamRes::P1080,
                        "720" => WebcamRes::P720,
                        _ => return Err(invalid()),
                    }
                }
                "--fov" => {
                    config.camera.fov = match value()?.as_str() {
                        "linear" => WebcamFov::Linear,
                        "wide" => WebcamFov::Wide,
                        "narrow" => WebcamFov::Narrow,
                        "superview" => WebcamFov::SuperView,
                        _ => return Err(invalid()),
                    }
                }
                "--antiflicker" => {
                    config.camera.anti_flicker = match value()?.as_str() {
                        "60hz" => AntiFlicker::Hz60,
                        "50hz" => AntiFlicker::Hz50,
                        _ => return Err(invalid()),
                    }
                }
                _ => return Err(format!("unknown argument {flag}")),
            }
        }
        for (path, name) in [
            (&mut config.socket, "frameline.sock"),
            (&mut config.dmabuf_socket, "frameline-dmabuf.sock"),
        ] {
            if path.as_os_str().is_empty() {
                *path = runtime
                    .as_ref()
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .ok_or_else(|| format!("XDG_RUNTIME_DIR is unset, specify a path for {name}"))?
                    .join(name);
            }
        }
        if config.socket == config.dmabuf_socket {
            return Err("control and DMA-BUF sockets must be distinct".into());
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_overrides() {
        let parse =
            |s: &str| Config::parse(s.split_whitespace().map(str::to_owned), Some("run".into()));
        let defaults = parse("").unwrap();
        assert_eq!(defaults.camera.protocol, StreamProtocol::Rtsp);
        assert!(defaults.nmcli);
        assert_eq!(defaults.socket, PathBuf::from("run/frameline.sock"));
        assert_eq!(
            defaults.dmabuf_socket,
            PathBuf::from("run/frameline-dmabuf.sock")
        );
        let c = parse("--res 720 --protocol ts --antiflicker 50hz --fov superview --always-on --no-v4l2 --no-nmcli --socket ctl --dmabuf-socket obs --drm-device gpu --v4l2-device video").unwrap();
        assert_eq!(
            c.camera,
            Settings {
                res: WebcamRes::P720,
                protocol: StreamProtocol::Ts,
                anti_flicker: AntiFlicker::Hz50,
                fov: WebcamFov::SuperView
            }
        );
        assert!(c.always_on && c.no_v4l2 && !c.nmcli);
        assert_eq!(c.drm_device, Some("gpu".into()));
        assert_eq!(c.v4l2_device, Some("video".into()));
        for bad in [
            "--res 60",
            "--protocol udp",
            "--fov",
            "--socket --always-on",
            "--unknown",
            "--socket a --dmabuf-socket a",
        ] {
            assert!(parse(bad).is_err());
        }
    }
}
