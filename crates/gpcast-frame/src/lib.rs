pub mod color;
pub mod ipc;
pub mod mailbox;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use color::{ColorMatrix, ColorPrimaries, ColorRange, ColorTransfer, Colorimetry, VuiColorInfo};
pub use ipc::{
    CameraTelemetry, ControlRequest, ControlResponse, DaemonStatus, DmaBufWireMsg, StreamStats,
};
pub use mailbox::Mailbox;

/// Default canonical output resolution of the permanent virtual camera node.
pub const DEFAULT_WIDTH: u32 = 1920;
pub const DEFAULT_HEIGHT: u32 = 1080;
pub const DEFAULT_FPS_NUM: u32 = 30;
pub const DEFAULT_FPS_DEN: u32 = 1;

/// Upper bound for one assembled compressed H.264 access unit (512 KiB).
pub const MAX_ACCESS_UNIT_BYTES: usize = 512 * 1024;

/// Current `CLOCK_MONOTONIC` timestamp in nanoseconds.
pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid mutable pointer to `libc::timespec`.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if rc == 0 && ts.tv_sec >= 0 && ts.tv_nsec >= 0 {
        (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
    } else {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    Nv12,
    Yu12,
    Yuy2,
    Bgrx,
}

impl PixelFormat {
    /// Tightly packed byte size for one frame of `width x height`.
    pub const fn packed_size(self, width: u32, height: u32) -> usize {
        let pixels = (width as usize) * (height as usize);
        match self {
            PixelFormat::Nv12 | PixelFormat::Yu12 => pixels * 3 / 2,
            PixelFormat::Yuy2 => pixels * 2,
            PixelFormat::Bgrx => pixels * 4,
        }
    }

    /// Tightly packed stride of plane 0 in bytes.
    pub const fn primary_stride(self, width: u32) -> u32 {
        match self {
            PixelFormat::Nv12 | PixelFormat::Yu12 => width,
            PixelFormat::Yuy2 => width * 2,
            PixelFormat::Bgrx => width * 4,
        }
    }

    /// FourCC integer matching DRM/V4L2 conventions.
    pub const fn drm_fourcc(self) -> u32 {
        match self {
            PixelFormat::Nv12 => u32::from_le_bytes(*b"NV12"),
            PixelFormat::Yu12 => u32::from_le_bytes(*b"YU12"),
            PixelFormat::Yuy2 => u32::from_le_bytes(*b"YUYV"),
            PixelFormat::Bgrx => u32::from_le_bytes(*b"XR24"), // DRM_FORMAT_XRGB8888 (BGRx in memory)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub format: PixelFormat,
    pub color: Colorimetry,
}

impl VideoInfo {
    pub const fn default_nv12_1080p() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            fps_num: DEFAULT_FPS_NUM,
            fps_den: DEFAULT_FPS_DEN,
            format: PixelFormat::Nv12,
            color: Colorimetry::bt709_limited(),
        }
    }

    pub const fn default_bgrx_1080p() -> Self {
        Self {
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            fps_num: DEFAULT_FPS_NUM,
            fps_den: DEFAULT_FPS_DEN,
            format: PixelFormat::Bgrx,
            color: Colorimetry::bt709_full(),
        }
    }

    pub const fn frame_bytes(&self) -> usize {
        self.format.packed_size(self.width, self.height)
    }
}

/// Complete Annex-B compressed H.264 access unit produced by the ingest thread.
#[derive(Debug, Clone)]
pub struct AccessUnit {
    pub generation: u64,
    pub seq: u64,
    pub pts_90k: Option<u64>,
    pub rx_ns: u64,
    pub is_idr: bool,
    pub has_sps: bool,
    pub has_pps: bool,
    pub has_b_slice: bool,
    pub corrupt: bool,
    pub vui: Option<VuiColorInfo>,
    pub data: Vec<u8>,
}

/// Metadata attached to every decoded/graded video frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMeta {
    pub generation: u64,
    pub seq: u64,
    pub pts_90k: Option<u64>,
    pub rx_ns: u64,
    pub ready_ns: u64,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color: Colorimetry,
}

/// Single DMA-BUF plane descriptor for zero-copy GPU handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaBufPlane {
    pub fd: i32,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
}

/// Decoded and graded CPU-readable frame handed to MemFd / V4L2 sinks.
#[derive(Debug, Clone)]
pub struct GradedFrame {
    pub meta: FrameMeta,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlateKind {
    Disconnected,
    Waking,
    Privacy,
    Thermal,
    Fault,
}

impl SlateKind {
    pub const fn headline(self) -> &'static str {
        match self {
            SlateKind::Disconnected => "GOPRO HERO13 BLACK - DISCONNECTED",
            SlateKind::Waking => "GOPRO HERO13 BLACK - STARTING",
            SlateKind::Privacy => "GOPRO HERO13 BLACK - PRIVACY MODE",
            SlateKind::Thermal => "GOPRO HERO13 BLACK - COOLING DOWN",
            SlateKind::Fault => "GOPRO HERO13 BLACK - RECOVERING",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebcamFov {
    Wide,
    Narrow,
    SuperView,
    Linear,
}

impl WebcamFov {
    pub const fn open_gopro_code(self) -> u8 {
        match self {
            WebcamFov::Wide => 0,
            WebcamFov::Narrow => 2,
            WebcamFov::SuperView => 3,
            WebcamFov::Linear => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebcamRes {
    P720,
    P1080,
}

impl WebcamRes {
    pub const fn open_gopro_code(self) -> u8 {
        match self {
            WebcamRes::P720 => 7,
            WebcamRes::P1080 => 12,
        }
    }

    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            WebcamRes::P720 => (1280, 720),
            WebcamRes::P1080 => (1920, 1080),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamProtocol {
    Rtsp,
    Ts,
}

impl StreamProtocol {
    pub const fn query_value(self) -> &'static str {
        match self {
            StreamProtocol::Rtsp => "RTSP",
            StreamProtocol::Ts => "TS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AntiFlicker {
    Hz60,
    Hz50,
}

impl AntiFlicker {
    pub const fn open_gopro_code(self) -> u8 {
        match self {
            AntiFlicker::Hz60 => 2,
            AntiFlicker::Hz50 => 3,
        }
    }
}

#[derive(Debug, Error)]
pub enum ValidationError {
    #[error("invalid rotation {0}; expected 0, 90, 180, or 270")]
    InvalidRotation(u16),
    #[error("pan ({0}, {1}) must be finite and within [-1.0, 1.0]")]
    InvalidPan(f32, f32),
    #[error("non-finite grading parameter {0}")]
    NonFinite(&'static str),
}

/// Real-time GPU grading and framing parameters applied with zero camera restart.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GradeParams {
    /// Digital PTZ zoom factor, clamped to `[1.0, 1.4]` to preserve 6 Mbps 1080p detail.
    pub zoom: f32,
    /// Horizontal pan offset in `[-1.0, 1.0]`.
    pub pan_x: f32,
    /// Vertical pan offset in `[-1.0, 1.0]`.
    pub pan_y: f32,
    /// Rotation in degrees: `0`, `90`, `180`, or `270`.
    pub rotate_deg: u16,
    /// Horizontal mirror flip.
    pub mirror: bool,
    /// 1-pass neighbor deband + ordered dither strength in `[0.0, 1.0]`.
    pub deband: f32,
    /// AMD FidelityFX CAS sharpening strength in `[0.0, 1.0]`.
    pub cas: f32,
    /// Exposure / gain adjustment in EV stops `[-2.0, 2.0]`.
    pub exposure_ev: f32,
    /// Contrast multiplier `[0.5, 1.5]`.
    pub contrast: f32,
    /// Saturation multiplier `[0.0, 2.0]`.
    pub saturation: f32,
    /// Output range selection for YUV sinks (`false` = limited BT.709 default, `true` = preserve full).
    pub preserve_full_range_yuv: bool,
}

impl Default for GradeParams {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            rotate_deg: 0,
            mirror: false,
            deband: 0.45,
            cas: 0.45,
            exposure_ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            preserve_full_range_yuv: false,
        }
    }
}

impl GradeParams {
    /// Validate and clamp parameters into safe studio ranges.
    pub fn validated(mut self) -> Result<Self, ValidationError> {
        if !matches!(self.rotate_deg, 0 | 90 | 180 | 270) {
            return Err(ValidationError::InvalidRotation(self.rotate_deg));
        }
        for (name, val) in [
            ("zoom", self.zoom),
            ("pan_x", self.pan_x),
            ("pan_y", self.pan_y),
            ("deband", self.deband),
            ("cas", self.cas),
            ("exposure_ev", self.exposure_ev),
            ("contrast", self.contrast),
            ("saturation", self.saturation),
        ] {
            if !val.is_finite() {
                return Err(ValidationError::NonFinite(name));
            }
        }
        if !(-1.0..=1.0).contains(&self.pan_x) || !(-1.0..=1.0).contains(&self.pan_y) {
            return Err(ValidationError::InvalidPan(self.pan_x, self.pan_y));
        }
        self.zoom = self.zoom.clamp(1.0, 1.4);
        self.deband = self.deband.clamp(0.0, 1.0);
        self.cas = self.cas.clamp(0.0, 1.0);
        self.exposure_ev = self.exposure_ev.clamp(-2.0, 2.0);
        self.contrast = self.contrast.clamp(0.5, 1.5);
        self.saturation = self.saturation.clamp(0.0, 2.0);
        Ok(self)
    }
}
