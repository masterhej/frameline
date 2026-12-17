//! Optional `v4l2loopback` output with explicit BT.709 colorimetry and client-usage events.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use frameline_frame::{PixelFormat, VideoInfo};
use thiserror::Error;

pub const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
pub const V4L2_FIELD_NONE: u32 = 1;

pub const V4L2_COLORSPACE_REC709: u32 = 3;
pub const V4L2_XFER_FUNC_709: u32 = 1;
pub const V4L2_YCBCR_ENC_709: u32 = 2;
pub const V4L2_QUANTIZATION_LIM_RANGE: u32 = 2;
pub const V4L2_PIX_FMT_PRIV_MAGIC: u32 = 0xfeed_cafe;

pub const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const V4L2_PIX_FMT_YU12: u32 = u32::from_le_bytes(*b"YU12");
pub const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");

pub const V4L2_EVENT_PRIVATE_START: u32 = 0x0800_0000;
pub const V4L2_EVENT_PRI_CLIENT_USAGE: u32 = V4L2_EVENT_PRIVATE_START + 0x08e0_0000 + 1;
pub const V4L2_EVENT_SUB_FL_SEND_INITIAL: u32 = 1 << 0;

pub const VIDIOC_QUERYCAP: u64 = 0x8068_5600;
pub const VIDIOC_G_FMT: u64 = 0xc0d0_5604;
pub const VIDIOC_S_FMT: u64 = 0xc0d0_5605;
pub const VIDIOC_DQEVENT: u64 = 0x8088_5659;
pub const VIDIOC_SUBSCRIBE_EVENT: u64 = 0x4020_565a;
pub const VIDIOC_UNSUBSCRIBE_EVENT: u64 = 0x4020_565b;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct v4l2_capability {
    pub driver: [u8; 16],
    pub card: [u8; 32],
    pub bus_info: [u8; 32],
    pub version: u32,
    pub capabilities: u32,
    pub device_caps: u32,
    pub reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct v4l2_pix_format {
    pub width: u32,
    pub height: u32,
    pub pixelformat: u32,
    pub field: u32,
    pub bytesperline: u32,
    pub sizeimage: u32,
    pub colorspace: u32,
    pub priv_: u32,
    pub flags: u32,
    pub ycbcr_enc: u32,
    pub quantization: u32,
    pub xfer_func: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union v4l2_format_payload {
    pub pix: v4l2_pix_format,
    pub raw_data: [u8; 200],
    pub align: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct v4l2_format {
    pub type_: u32,
    pub pad: u32,
    pub fmt: v4l2_format_payload,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union v4l2_event_payload {
    pub data: [u8; 64],
    pub align: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct v4l2_event {
    pub type_: u32,
    pub pad0: u32,
    pub u: v4l2_event_payload,
    pub pending: u32,
    pub sequence: u32,
    pub timestamp_sec: i64,
    pub timestamp_nsec: i64,
    pub id: u32,
    pub reserved: [u32; 8],
    pub pad_end: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct v4l2_event_subscription {
    pub type_: u32,
    pub id: u32,
    pub flags: u32,
    pub reserved: [u32; 5],
}

#[derive(Debug, Error)]
pub enum V4l2Error {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("pixel format {0:?} cannot be written as a BT.709 YUV v4l2loopback frame")]
    UnsupportedPixelFormat(PixelFormat),
    #[error(
        "frame has {actual} bytes, but {expected} bytes are required for the configured format"
    )]
    InvalidFrameSize { expected: usize, actual: usize },
    #[error("driver did not accept the requested dimensions and pixel format")]
    FormatNotHonored,
    #[error("this v4l2 device does not support v4l2loopback client-usage events")]
    UsageEventsUnsupported,
    #[error("v4l2 device accepted only {written} of {expected} frame bytes")]
    ShortWrite { expected: usize, written: usize },
    #[error("v4l2 device write would block")]
    WouldBlock,
}

/// Opened and configured `v4l2loopback` output device.
pub struct V4l2Loopback {
    file: Arc<File>,
    path: PathBuf,
    info: VideoInfo,
    frame_bytes: usize,
    usage_events_enabled: bool,
}

impl V4l2Loopback {
    /// Discover the first sysfs `v4l2loopback` device and configure it.
    ///
    /// Returns `Ok(None)` when the module is not loaded or no loopback device exists.
    pub fn open(info: VideoInfo) -> Result<Option<Self>, V4l2Error> {
        let Some(path) = discover_device()? else {
            return Ok(None);
        };
        Self::open_device(path, info)
    }

    /// Open and configure an explicit `/dev/videoN` device.
    ///
    /// Returns `Ok(None)` when the device node is absent or disappears while being opened.
    pub fn open_device(path: impl AsRef<Path>, info: VideoInfo) -> Result<Option<Self>, V4l2Error> {
        validate_format(info.format)?;
        let path = path.as_ref().to_path_buf();
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(err) if is_absent_device(&err) => return Ok(None),
            Err(err) => return Err(V4l2Error::Io(err)),
        };

        if let Err(err) = configure_format(file.as_raw_fd(), info) {
            if matches!(&err, V4l2Error::Io(io_err) if is_absent_device(io_err)) {
                return Ok(None);
            }
            return Err(err);
        }

        let file = Arc::new(file);
        let usage_events_enabled = subscribe_client_usage(file.as_raw_fd()).is_ok();
        Ok(Some(Self {
            frame_bytes: info.frame_bytes(),
            file,
            path,
            info,
            usage_events_enabled,
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn video_info(&self) -> VideoInfo {
        self.info
    }

    pub fn usage_events_enabled(&self) -> bool {
        self.usage_events_enabled
    }

    /// Write one complete tightly packed NV12/YU12/YUYV frame.
    pub fn write_frame(&mut self, frame: &[u8]) -> Result<(), V4l2Error> {
        if frame.len() != self.frame_bytes {
            return Err(V4l2Error::InvalidFrameSize {
                expected: self.frame_bytes,
                actual: frame.len(),
            });
        }

        let rc = unsafe { libc::write(self.file.as_raw_fd(), frame.as_ptr().cast(), frame.len()) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EAGAIN) {
                return Err(V4l2Error::WouldBlock);
            }
            return Err(V4l2Error::Io(err));
        }
        if rc as usize != frame.len() {
            return Err(V4l2Error::ShortWrite {
                expected: frame.len(),
                written: rc.max(0) as usize,
            });
        }
        Ok(())
    }

    /// Create a POLLPRI watcher for `V4L2_EVENT_PRI_CLIENT_USAGE` on this device.
    pub fn usage_watcher(&self) -> Result<ClientUsageWatcher, V4l2Error> {
        if !self.usage_events_enabled {
            return Err(V4l2Error::UsageEventsUnsupported);
        }
        Ok(ClientUsageWatcher {
            file: Arc::clone(&self.file),
        })
    }
}

/// POLLPRI client-usage event watcher for a configured loopback device.
pub struct ClientUsageWatcher {
    file: Arc<File>,
}

impl ClientUsageWatcher {
    /// Poll for client-usage changes and drain queued events.
    ///
    /// Returns the newest usage count carried by the event payload when one arrives.
    pub fn poll(&self, timeout_ms: i32) -> Result<Option<u32>, V4l2Error> {
        let fd = self.file.as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLPRI,
            revents: 0,
        };

        let rc = loop {
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(V4l2Error::Io(err));
            }
            break rc;
        };

        if rc == 0 {
            return Ok(None);
        }
        if pfd.revents & libc::POLLNVAL != 0 {
            return Err(V4l2Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "v4l2 event file descriptor is invalid",
            )));
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            return Err(V4l2Error::Io(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "v4l2 event file descriptor failed",
            )));
        }
        if pfd.revents & libc::POLLPRI == 0 {
            return Ok(None);
        }

        let mut newest_usage = None;
        loop {
            let mut event: v4l2_event = unsafe { std::mem::zeroed() };
            let rc = ioctl_retry(fd, VIDIOC_DQEVENT, (&mut event as *mut v4l2_event).cast());
            match rc {
                Ok(_) => {
                    if event.type_ == V4L2_EVENT_PRI_CLIENT_USAGE {
                        // v4l2loopback stores the current client use count in the first u32
                        // of the private event payload.
                        let data = unsafe { event.u.data };
                        newest_usage =
                            Some(u32::from_ne_bytes(data[0..4].try_into().expect(
                                "client usage payload always has four bytes available",
                            )));
                    }
                }
                Err(err) if err.raw_os_error() == Some(libc::EAGAIN) => break,
                Err(err) if err.raw_os_error() == Some(libc::ENOENT) => break,
                Err(err) => return Err(V4l2Error::Io(err)),
            }
        }
        Ok(newest_usage)
    }
}

/// Discover the first loopback video node using the standard sysfs location.
pub fn discover_device() -> Result<Option<PathBuf>, V4l2Error> {
    discover_device_in(Path::new("/sys/class/video4linux"), Path::new("/dev"))
        .map_err(V4l2Error::Io)
}

/// Discover a loopback node below explicit sysfs and device roots.
///
/// This is separated from [`discover_device`] so the scan is deterministic and testable.
pub fn discover_device_in(sysfs_root: &Path, dev_root: &Path) -> io::Result<Option<PathBuf>> {
    let entries = match fs::read_dir(sysfs_root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };

    let mut nodes = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(number) = video_node_number(&name) {
            nodes.push((number, name, entry.path()));
        }
    }
    nodes.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, name, path) in nodes {
        let card_name = fs::read_to_string(path.join("name")).unwrap_or_default();
        let named_loopback = is_loopback_name(&card_name);
        let virtual_node = is_virtual_video4linux_node(sysfs_root, &path);
        if !named_loopback && !virtual_node {
            continue;
        }

        let device_path = dev_root.join(name);
        match query_loopback_driver(&device_path) {
            Some(true) => return Ok(Some(device_path)),
            None if named_loopback => return Ok(Some(device_path)),
            _ => continue,
        }
    }
    Ok(None)
}

fn video_node_number(name: &OsStr) -> Option<u32> {
    name.to_str()?.strip_prefix("video")?.parse().ok()
}

fn is_virtual_video4linux_node(sysfs_root: &Path, node_path: &Path) -> bool {
    let virtual_root = Path::new("/sys/devices/virtual/video4linux");
    if sysfs_root == virtual_root {
        return true;
    }
    fs::canonicalize(node_path)
        .map(|canonical| canonical.starts_with(virtual_root))
        .unwrap_or(false)
}

fn query_loopback_driver(device_path: &Path) -> Option<bool> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(device_path)
        .ok()?;
    let mut capability: v4l2_capability = unsafe { std::mem::zeroed() };
    ioctl_retry(
        file.as_raw_fd(),
        VIDIOC_QUERYCAP,
        (&mut capability as *mut v4l2_capability).cast(),
    )
    .ok()?;
    let len = capability
        .driver
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(capability.driver.len());
    Some(&capability.driver[..len] == b"v4l2 loopback")
}

fn validate_format(format: PixelFormat) -> Result<(), V4l2Error> {
    match format {
        PixelFormat::Nv12 | PixelFormat::Yu12 | PixelFormat::Yuy2 => Ok(()),
        PixelFormat::Bgrx => Err(V4l2Error::UnsupportedPixelFormat(format)),
    }
}

fn configure_format(fd: libc::c_int, info: VideoInfo) -> Result<(), V4l2Error> {
    let pixelformat = match info.format {
        PixelFormat::Nv12 => V4L2_PIX_FMT_NV12,
        PixelFormat::Yu12 => V4L2_PIX_FMT_YU12,
        PixelFormat::Yuy2 => V4L2_PIX_FMT_YUYV,
        PixelFormat::Bgrx => return Err(V4l2Error::UnsupportedPixelFormat(info.format)),
    };

    let mut format: v4l2_format = unsafe { std::mem::zeroed() };
    format.type_ = V4L2_BUF_TYPE_VIDEO_OUTPUT;
    format.fmt.pix = v4l2_pix_format {
        width: info.width,
        height: info.height,
        pixelformat,
        field: V4L2_FIELD_NONE,
        bytesperline: info.format.primary_stride(info.width),
        sizeimage: info.frame_bytes() as u32,
        colorspace: V4L2_COLORSPACE_REC709,
        priv_: V4L2_PIX_FMT_PRIV_MAGIC,
        flags: 0,
        ycbcr_enc: V4L2_YCBCR_ENC_709,
        quantization: V4L2_QUANTIZATION_LIM_RANGE,
        xfer_func: V4L2_XFER_FUNC_709,
    };

    ioctl_retry(fd, VIDIOC_S_FMT, (&mut format as *mut v4l2_format).cast())
        .map_err(V4l2Error::Io)?;

    let actual = unsafe { format.fmt.pix };
    if actual.width != info.width
        || actual.height != info.height
        || actual.pixelformat != pixelformat
        || actual.bytesperline != info.format.primary_stride(info.width)
        || actual.sizeimage != info.frame_bytes() as u32
        || actual.colorspace != V4L2_COLORSPACE_REC709
        || actual.ycbcr_enc != V4L2_YCBCR_ENC_709
        || actual.quantization != V4L2_QUANTIZATION_LIM_RANGE
        || actual.xfer_func != V4L2_XFER_FUNC_709
    {
        return Err(V4l2Error::FormatNotHonored);
    }
    Ok(())
}

fn subscribe_client_usage(fd: libc::c_int) -> io::Result<()> {
    let mut subscription = v4l2_event_subscription {
        type_: V4L2_EVENT_PRI_CLIENT_USAGE,
        id: 0,
        flags: V4L2_EVENT_SUB_FL_SEND_INITIAL,
        reserved: [0; 5],
    };
    let rc = ioctl_retry(
        fd,
        VIDIOC_SUBSCRIBE_EVENT,
        (&mut subscription as *mut v4l2_event_subscription).cast(),
    );
    match rc {
        Ok(_) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::EINVAL) => {
            subscription.flags = 0;
            ioctl_retry(
                fd,
                VIDIOC_SUBSCRIBE_EVENT,
                (&mut subscription as *mut v4l2_event_subscription).cast(),
            )
            .map(|_| ())
        }
        Err(err) => Err(err),
    }
}

fn ioctl_retry(fd: libc::c_int, request: u64, arg: *mut libc::c_void) -> io::Result<libc::c_int> {
    loop {
        let rc = unsafe { libc::ioctl(fd, request as _, arg) };
        if rc >= 0 {
            return Ok(rc);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(err);
    }
}

fn is_absent_device(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::ENOENT) | Some(libc::ENODEV) | Some(libc::ENXIO)
    ) || err.kind() == io::ErrorKind::NotFound
}

fn is_loopback_name(name: &str) -> bool {
    let normalized = name.trim().to_ascii_lowercase();
    normalized.contains("v4l2loopback")
        || normalized.starts_with("dummy video device")
        || normalized.starts_with("gopro")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn linux_x86_64_uapi_struct_sizes() {
        assert_eq!(std::mem::size_of::<v4l2_format>(), 208);
        assert_eq!(std::mem::size_of::<v4l2_event>(), 136);
        assert_eq!(std::mem::size_of::<v4l2_event_subscription>(), 32);
        assert_eq!(std::mem::size_of::<v4l2_capability>(), 104);
    }

    #[test]
    fn ioctl_constants_match_linux_uapi() {
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600);
        assert_eq!(VIDIOC_G_FMT, 0xc0d0_5604);
        assert_eq!(VIDIOC_S_FMT, 0xc0d0_5605);
        assert_eq!(VIDIOC_DQEVENT, 0x8088_5659);
        assert_eq!(VIDIOC_SUBSCRIBE_EVENT, 0x4020_565a);
        assert_eq!(VIDIOC_UNSUBSCRIBE_EVENT, 0x4020_565b);
    }

    #[test]
    fn bt709_format_constants_are_explicit() {
        assert_eq!(V4L2_COLORSPACE_REC709, 3);
        assert_eq!(V4L2_YCBCR_ENC_709, 2);
        assert_eq!(V4L2_QUANTIZATION_LIM_RANGE, 2);
        assert_eq!(V4L2_XFER_FUNC_709, 1);
        assert_eq!(V4L2_PIX_FMT_PRIV_MAGIC, 0xfeed_cafe);
        assert_eq!(V4L2_EVENT_PRI_CLIENT_USAGE, 0x0800_0000 + 0x08e0_0000 + 1);
        assert_eq!(V4L2_PIX_FMT_NV12, PixelFormat::Nv12.drm_fourcc());
        assert_eq!(V4L2_PIX_FMT_YU12, PixelFormat::Yu12.drm_fourcc());
        assert_eq!(V4L2_PIX_FMT_YUYV, PixelFormat::Yuy2.drm_fourcc());
    }

    #[test]
    fn missing_explicit_device_is_gracefully_none() {
        let missing = Path::new("/dev/frameline-v4l2-device-that-should-not-exist");
        let result = V4l2Loopback::open_device(missing, VideoInfo::default_nv12_1080p())
            .expect("missing device lookup must not fail");
        assert!(result.is_none());
    }

    #[test]
    fn missing_sysfs_root_is_gracefully_none() {
        let missing = Path::new("/sys/class/video4linux-frameline-test-missing");
        assert_eq!(
            discover_device_in(missing, Path::new("/dev")).expect("missing sysfs scan"),
            None
        );
    }

    #[test]
    fn sysfs_discovery_matches_loopback_name() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sysfs/video4linux");
        let dev_root = Path::new("/dev");
        let discovered = discover_device_in(&root, dev_root)
            .expect("fixture scan")
            .expect("fixture contains a loopback node");
        assert_eq!(discovered, PathBuf::from("/dev/video2"));
    }

    #[test]
    fn stock_loopback_card_labels_are_recognized() {
        assert!(is_loopback_name("v4l2loopback"));
        assert!(is_loopback_name("Dummy video device (0x0000)"));
        assert!(is_loopback_name("GoPro"));
        assert!(is_loopback_name("GoPro HERO13 Black"));
        assert!(!is_loopback_name("USB Video Camera"));
    }

    #[test]
    fn rgb_output_is_rejected_for_yuv_loopback_writer() {
        let result = V4l2Loopback::open_device(
            "/dev/frameline-v4l2-device-that-should-not-exist",
            VideoInfo::default_bgrx_1080p(),
        );
        assert!(matches!(
            result,
            Err(V4l2Error::UnsupportedPixelFormat(PixelFormat::Bgrx))
        ));
    }
}
