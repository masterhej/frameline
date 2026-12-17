use serde::{Deserialize, Serialize};

use crate::{AntiFlicker, Colorimetry, GradeParams, SlateKind, StreamProtocol, WebcamFov, WebcamRes};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraTelemetry {
    pub model_name: Option<String>,
    pub firmware_version: Option<String>,
    pub serial_number: Option<String>,
    pub iface: Option<String>,
    pub host_ip: Option<String>,
    pub camera_ip: Option<String>,
    pub battery_percent: Option<u8>,
    pub usb_power_connected: bool,
    pub overheating: bool,
    pub system_busy: bool,
    pub webcam_status: Option<u8>,
}

impl Default for CameraTelemetry {
    fn default() -> Self {
        Self {
            model_name: None,
            firmware_version: None,
            serial_number: None,
            iface: None,
            host_ip: None,
            camera_ip: None,
            battery_percent: None,
            usb_power_connected: false,
            overheating: false,
            system_busy: false,
            webcam_status: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamStats {
    pub packets_rx: u64,
    pub bytes_rx: u64,
    pub frames_decoded: u64,
    pub frames_published: u64,
    pub frames_dropped_mailbox: u64,
    pub corrupt_aus: u64,
    pub bitrate_mbps: f32,
    pub fps: f32,
    pub decode_grade_p50_ms: f32,
    pub decode_grade_p95_ms: f32,
    pub input_color: Option<Colorimetry>,
}

impl Default for StreamStats {
    fn default() -> Self {
        Self {
            packets_rx: 0,
            bytes_rx: 0,
            frames_decoded: 0,
            frames_published: 0,
            frames_dropped_mailbox: 0,
            corrupt_aus: 0,
            bitrate_mbps: 0.0,
            fps: 0.0,
            decode_grade_p50_ms: 0.0,
            decode_grade_p95_ms: 0.0,
            input_color: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub camera_state: String,
    pub output_state: String,
    pub active_slate: Option<SlateKind>,
    pub generation: u64,
    pub pipewire_consumers: u32,
    pub obs_plugin_consumers: u32,
    pub v4l2_consumers: u32,
    pub privacy: bool,
    pub always_on: bool,
    pub protocol: StreamProtocol,
    pub res: WebcamRes,
    pub fov: WebcamFov,
    pub anti_flicker: AntiFlicker,
    pub gpu_device: Option<String>,
    pub backend: String,
    pub grade: GradeParams,
    pub telemetry: CameraTelemetry,
    pub stats: StreamStats,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ControlRequest {
    Status,
    SetPrivacy { enabled: bool },
    TogglePrivacy,
    SetAlwaysOn { enabled: bool },
    SetGrade { params: GradeParams },
    SetCamera {
        res: Option<WebcamRes>,
        fov: Option<WebcamFov>,
        protocol: Option<StreamProtocol>,
        anti_flicker: Option<AntiFlicker>,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ok", rename_all = "snake_case")]
pub enum ControlResponse {
    Status { status: DaemonStatus },
    Ack { message: String },
    Error { message: String },
}

/// Fixed binary wire message sent alongside an `SCM_RIGHTS` DMA-BUF FD to `obs-frameline.so`.
///
/// Layout matches `struct frameline_dmabuf_msg` in `obs/obs-frameline.c` (packed/repr(C), 48 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaBufWireMsg {
    pub magic: u32,
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub drm_format: u32,
    pub stride: u32,
    pub offset: u32,
    pub flags: u32,
    pub modifier: u64,
    pub seq: u64,
}

impl DmaBufWireMsg {
    pub const MAGIC: u32 = 0x4652_4D31; // "FRM1"
    pub const VERSION: u32 = 1;
    pub const FLAG_SLATE: u32 = 1 << 0;

    pub fn to_ne_bytes(self) -> [u8; 48] {
        // SAFETY: DmaBufWireMsg is repr(C) with no padding bytes (8*u32 + 2*u64 = 48 bytes).
        unsafe { std::mem::transmute(self) }
    }

    pub fn from_ne_bytes(bytes: [u8; 48]) -> Self {
        // SAFETY: All bit patterns are valid for integer fields.
        unsafe { std::mem::transmute(bytes) }
    }
}
