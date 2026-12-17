use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use frameline_frame::{AntiFlicker, StreamProtocol, WebcamFov, WebcamRes};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::http::{BlockingHttpClient, HttpResponse};
use crate::state::{CameraInfo, CameraState, json_value_as_i64};

pub const WEBCAM_STATUS_IDLE: u8 = 1;
pub const ERR_CANNOT_CAPTURE: i64 = 4;
pub const START_WEBCAM_RETRIES: usize = 3;
pub const SETTING_ANTI_FLICKER: u32 = 134;
pub const SETTING_HYPERSMOOTH: u32 = 135;

/// HyperSmooth option values for Open GoPro setting 135.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HyperSmooth {
    Off = 0,
    On = 1,
    Boost = 2,
    Auto = 3,
}

impl HyperSmooth {
    pub const fn open_gopro_code(self) -> u8 {
        self as u8
    }
}

/// Serialized blocking Open GoPro HTTP 2.0 control client.
#[derive(Debug, Clone)]
pub struct GoProClient {
    http: BlockingHttpClient,
    retry_backoff: Duration,
}

impl GoProClient {
    /// Construct a client for a camera control IP (normally `<subnet>.51`) while
    /// explicitly binding every local TCP socket to the USB-network host IPv4.
    pub fn new(camera_ip: Ipv4Addr, local_ip: Ipv4Addr) -> Self {
        Self {
            http: BlockingHttpClient::new(camera_ip, local_ip),
            retry_backoff: Duration::from_millis(250),
        }
    }

    /// Construct a client for a non-default camera port. This is also the constructor
    /// used by loopback integration tests.
    pub fn with_camera_addr(camera_addr: SocketAddrV4, local_ip: Ipv4Addr) -> Self {
        let mut client = Self::new(*camera_addr.ip(), local_ip);
        client.http = client.http.with_port(camera_addr.port());
        client
    }

    pub fn http(&self) -> &BlockingHttpClient {
        &self.http
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.with_connect_timeout(timeout);
        self
    }

    pub fn with_read_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.with_read_timeout(timeout);
        self
    }

    pub fn with_write_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.with_write_timeout(timeout);
        self
    }

    pub fn with_retry_backoff(mut self, backoff: Duration) -> Self {
        self.retry_backoff = backoff;
        self
    }

    /// Exact ordered webcam-start query required by Open GoPro.
    ///
    /// RTSP intentionally omits `port`; TS places `port=8554` before `protocol=TS`.
    pub fn webcam_start_path(res: WebcamRes, fov: WebcamFov, protocol: StreamProtocol) -> String {
        match protocol {
            StreamProtocol::Rtsp => format!(
                "/gopro/webcam/start?res={}&fov={}&protocol=RTSP",
                res.open_gopro_code(),
                fov.open_gopro_code()
            ),
            StreamProtocol::Ts => format!(
                "/gopro/webcam/start?res={}&fov={}&port=8554&protocol=TS",
                res.open_gopro_code(),
                fov.open_gopro_code()
            ),
        }
    }

    /// Required before webcam control commands. `p=0` selects wired USB control off
    /// in the Open GoPro 2.0 wired-USB control API.
    pub fn disable_wired_usb(&self) -> Result<()> {
        self.request_json("/gopro/camera/control/wired_usb?p=0")?;
        Ok(())
    }

    /// Numeric `/gopro/webcam/status` value. Post-plug IDLE is `1`.
    pub fn webcam_status(&self) -> Result<u8> {
        let json = self.request_json("/gopro/webcam/status")?;
        let value = find_numeric_field(&json, "status").ok_or(Error::MissingField("status"))?;
        u8::try_from(value).map_err(|_| Error::InvalidInput(format!("webcam status {value} does not fit u8")))
    }

    /// Raw `/gopro/webcam/version` response. The shape is firmware-dependent.
    pub fn webcam_version(&self) -> Result<Value> {
        self.request_json("/gopro/webcam/version")
    }

    /// Parsed `/gopro/camera/info` response.
    pub fn camera_info(&self) -> Result<CameraInfo> {
        Ok(CameraInfo::from_json(self.request_json("/gopro/camera/info")?))
    }

    /// Parsed `/gopro/camera/state` response with numeric status/settings maps.
    pub fn camera_state(&self) -> Result<CameraState> {
        CameraState::from_json(&self.request_json("/gopro/camera/state")?)
    }

    pub fn keep_alive(&self) -> Result<()> {
        self.request_json("/gopro/camera/keep_alive")?;
        Ok(())
    }

    /// Anti-flicker is Open GoPro setting 134.
    ///
    /// HERO11/12 accept `option=2` (60 Hz) and `option=3` (50 Hz). HERO13 Black
    /// reports those as unsupported (`error=4`, `ERR_CANNOT_CAPTURE`) and only
    /// accepts NTSC (`0`) or PAL (`1`). On that error, retry the matching legacy
    /// option once.
    pub fn set_anti_flicker(&self, mode: AntiFlicker) -> Result<()> {
        match self.set_anti_flicker_option(mode.open_gopro_code()) {
            Ok(()) => Ok(()),
            Err(err) if err.is_err_cannot_capture() => {
                let fallback = match mode {
                    AntiFlicker::Hz60 => 0,
                    AntiFlicker::Hz50 => 1,
                };
                self.set_anti_flicker_option(fallback)
            }
            Err(err) => Err(err),
        }
    }

    fn set_anti_flicker_option(&self, option: u8) -> Result<()> {
        self.request_json(&format!(
            "/gopro/camera/setting?setting={}&option={option}",
            SETTING_ANTI_FLICKER
        ))?;
        Ok(())
    }

    /// HyperSmooth is Open GoPro setting 135.
    pub fn set_hypersmooth(&self, mode: HyperSmooth) -> Result<()> {
        self.set_hypersmooth_option(mode.open_gopro_code())
    }

    /// Raw variant for firmwares that add newer HyperSmooth option values.
    pub fn set_hypersmooth_option(&self, option: u8) -> Result<()> {
        self.request_json(&format!(
            "/gopro/camera/setting?setting={}&option={option}",
            SETTING_HYPERSMOOTH
        ))?;
        Ok(())
    }

    /// Start webcam mode, including the live-verified post-plug IDLE workaround.
    ///
    /// If `/gopro/webcam/status` reports `1` (IDLE), one warmup start followed by
    /// stop is issued before the real start. OpenGoPro `ErrCannotCapture`
    /// (`error=4`, normally HTTP 500) is retried up to three times after the initial
    /// start attempt.
    pub fn start_webcam(
        &self,
        res: WebcamRes,
        fov: WebcamFov,
        protocol: StreamProtocol,
    ) -> Result<()> {
        if self.webcam_status()? == WEBCAM_STATUS_IDLE {
            // The first post-plug IDLE start is only a state-machine reset. Errors are
            // intentionally ignored here; the real start below is fully validated.
            let _ = self.start_webcam_once(res, fov, protocol);
            let _ = self.stop_webcam();
        }

        let max_attempts = START_WEBCAM_RETRIES + 1;
        for attempt in 1..=max_attempts {
            match self.start_webcam_once(res, fov, protocol) {
                Ok(()) => return Ok(()),
                Err(err) if err.is_err_cannot_capture() && attempt < max_attempts => {
                    if !self.retry_backoff.is_zero() {
                        std::thread::sleep(self.retry_backoff);
                    }
                }
                Err(err) => return Err(err),
            }
        }
        unreachable!("start retry loop always returns")
    }

    fn start_webcam_once(
        &self,
        res: WebcamRes,
        fov: WebcamFov,
        protocol: StreamProtocol,
    ) -> Result<()> {
        self.request_json(&Self::webcam_start_path(res, fov, protocol))?;
        Ok(())
    }

    pub fn stop_webcam(&self) -> Result<()> {
        self.request_json("/gopro/webcam/stop")?;
        Ok(())
    }

    pub fn exit_webcam(&self) -> Result<()> {
        self.request_json("/gopro/webcam/exit")?;
        Ok(())
    }

    pub fn preview_webcam(&self) -> Result<()> {
        self.request_json("/gopro/webcam/preview")?;
        Ok(())
    }

    /// Power the camera down using the legacy gpControl command endpoint.
    pub fn sleep_camera(&self) -> Result<()> {
        self.request_json("/gp/gpControl/command/system/sleep")?;
        Ok(())
    }

    fn request_json(&self, path: &str) -> Result<Value> {
        decode_command_response(self.http.get(path)?)
    }
}

fn decode_command_response(response: HttpResponse) -> Result<Value> {
    let body = String::from_utf8_lossy(&response.body).to_string();
    let trimmed = body.trim();
    let parsed = if trimmed.is_empty() {
        None
    } else {
        serde_json::from_str::<Value>(trimmed).ok()
    };

    if let Some(error) = parsed
        .as_ref()
        .and_then(|json| json.get("error"))
        .and_then(json_value_as_i64)
        .filter(|error| *error != 0)
    {
        return Err(Error::CameraCommand { error, body });
    }

    if !(200..=299).contains(&response.status) {
        return Err(Error::HttpStatus {
            status: response.status,
            body,
        });
    }

    if trimmed.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_str(trimmed)?)
    }
}

fn find_numeric_field(value: &Value, key: &str) -> Option<i64> {
    match value {
        Value::Object(map) => map
            .get(key)
            .and_then(json_value_as_i64)
            .or_else(|| map.values().find_map(|nested| find_numeric_field(nested, key))),
        Value::Array(items) => items
            .iter()
            .find_map(|nested| find_numeric_field(nested, key)),
        _ => None,
    }
}
