//! Permanent PipeWire camera with a single, fixed NV12 output format.

mod slates;

use std::{
    io,
    ptr::{self, NonNull},
    sync::{Arc, Once},
    time::{Duration, Instant},
};

pub use frameline_frame::SlateKind;
use frameline_frame::VideoInfo;
use libc::{c_char, c_int, c_void};
pub use slates::Slates;
use thiserror::Error;

pub const VIDEO: VideoInfo = VideoInfo::default_nv12_1080p();

/// Debounce wake requests across all output sinks. The idle grace period is
/// independent, so a zero count resets demand immediately.
#[derive(Debug, Default)]
pub struct DemandDebouncer {
    since: Option<Instant>,
}

impl DemandDebouncer {
    pub const WAKE_DELAY: Duration = Duration::from_millis(400);

    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the latest total periodically, including while it stays nonzero.
    pub fn update(&mut self, consumers: usize, now: Instant) -> bool {
        if consumers == 0 {
            self.since = None;
            return false;
        }
        now.saturating_duration_since(*self.since.get_or_insert(now)) >= Self::WAKE_DELAY
    }
}

#[derive(Debug, Error)]
pub enum CameraError {
    #[error("expected {expected} bytes of packed NV12, got {actual}")]
    FrameSize { expected: usize, actual: usize },
    #[error("presentation timestamp exceeds the signed SPA nanosecond range")]
    Timestamp,
    #[error("PipeWire camera failed: {0}")]
    PipeWire(#[from] io::Error),
}

unsafe extern "C" {
    fn pw_init(argc: *mut c_int, argv: *mut *mut *mut c_char);
    fn frameline_pw_open(out: *mut *mut c_void, initial: *const u8, frame_bytes: usize) -> c_int;
    fn frameline_pw_close(camera: *mut c_void);
    fn frameline_pw_error(camera: *const c_void) -> c_int;
    fn frameline_pw_consumers(camera: *const c_void) -> u32;
    fn frameline_pw_push(camera: *mut c_void, bytes: *const u8, pts: i64, slate: bool) -> c_int;
}

fn check(rc: c_int) -> Result<(), CameraError> {
    if rc < 0 {
        return Err(io::Error::from_raw_os_error(-rc).into());
    }
    Ok(())
}

fn init_pipewire() {
    static INIT: Once = Once::new();
    // SAFETY: PipeWire initialization is process-wide and accepts null argv.
    INIT.call_once(|| unsafe { pw_init(ptr::null_mut(), ptr::null_mut()) });
}

fn validate_frame(bytes: &[u8], pts_ns: u64) -> Result<i64, CameraError> {
    if bytes.len() != VIDEO.frame_bytes() {
        return Err(CameraError::FrameSize {
            expected: VIDEO.frame_bytes(),
            actual: bytes.len(),
        });
    }
    i64::try_from(pts_ns).map_err(|_| CameraError::Timestamp)
}

/// Share with `Arc`. The node stays registered until the final handle drops.
pub struct PipeWireCamera {
    native: NonNull<c_void>,
    slates: Arc<Slates>,
}

// SAFETY: The native loop owns all stream operations. Submissions serialize
// through the pending slot mutex, counts are atomic and close joins the loop.
unsafe impl Send for PipeWireCamera {}
// SAFETY: The shared methods only use those synchronized operations and
// immutable slate storage held by the Arc until the loop has stopped.
unsafe impl Sync for PipeWireCamera {}

impl PipeWireCamera {
    /// Register the source and start with the disconnected slate.
    pub fn new() -> Result<Self, CameraError> {
        init_pipewire();
        let slates = Arc::new(Slates::default());
        let initial = slates.get(SlateKind::Disconnected);
        let mut native = ptr::null_mut();
        // SAFETY: The shim checks the frame size. It releases the initial
        // pointer on failure or during close before the slates are dropped.
        check(unsafe { frameline_pw_open(&mut native, initial.as_ptr(), initial.len()) })?;
        Ok(Self {
            native: NonNull::new(native).expect("successful registration returned null"),
            slates,
        })
    }

    /// Submit tightly packed limited-range BT.709 NV12 with a monotonic PTS.
    /// New submissions can replace a frame that the loop hasn't taken yet.
    pub fn push_nv12_frame(&self, bytes: &[u8], pts_ns: u64) -> Result<(), CameraError> {
        let pts = validate_frame(bytes, pts_ns)?;
        // SAFETY: With slate=false the shim copies the checked slice before returning.
        check(unsafe { frameline_pw_push(self.native.as_ptr(), bytes.as_ptr(), pts, false) })
    }

    /// Switch immediately and refresh at 5 fps until the next submission.
    pub fn push_slate(&self, kind: SlateKind) -> Result<(), CameraError> {
        let bytes = self.slates.get(kind);
        // SAFETY: Slates have the validated size and outlive the loop.
        check(unsafe { frameline_pw_push(self.native.as_ptr(), bytes.as_ptr(), 0, true) })
    }

    /// Raw count of registry links originating at this camera's node.
    pub fn consumer_count(&self) -> usize {
        // SAFETY: The atomic counter lives for the full handle lifetime.
        unsafe { frameline_pw_consumers(self.native.as_ptr()) as usize }
    }

    /// Inspect the stream's native error state without submitting a frame.
    pub fn check_health(&self) -> Result<(), CameraError> {
        // SAFETY: The atomic error lives for the full handle lifetime.
        check(unsafe { frameline_pw_error(self.native.as_ptr()) })
    }
}

impl Drop for PipeWireCamera {
    fn drop(&mut self) {
        // SAFETY: Exclusive ownership. Close joins callbacks before freeing the handle.
        unsafe { frameline_pw_close(self.native.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, path::PathBuf};

    unsafe extern "C" {
        fn frameline_pw_check_format(frame_bytes: usize) -> bool;
        fn frameline_pw_check_links() -> bool;
        fn frameline_pw_check_handoff(live: *const u8, privacy: *const u8) -> bool;
        fn frameline_pw_check_errno() -> bool;
        fn frameline_pw_test_error_camera(error: c_int) -> *mut c_void;
    }

    fn test_error_camera(error: c_int) -> PipeWireCamera {
        // SAFETY: The shim allocates a camera that close can tear down normally.
        let native = unsafe { frameline_pw_test_error_camera(error) };
        PipeWireCamera {
            native: NonNull::new(native).expect("test camera allocation failed"),
            slates: Arc::new(Slates::default()),
        }
    }

    #[test]
    fn health_check_reports_native_error_without_submitting() {
        assert!(test_error_camera(0).check_health().is_ok());
        for error in [libc::EPIPE, libc::ENOMEM] {
            assert!(matches!(
                test_error_camera(-error).check_health(),
                Err(CameraError::PipeWire(err)) if err.raw_os_error() == Some(error)
            ));
        }
    }

    #[test]
    fn paused_privacy_supersedes_live_in_either_callback_order() {
        init_pipewire();
        let slates = Arc::new(Slates::default());
        let live = slates.get(SlateKind::Waking);
        let privacy = slates.get(SlateKind::Privacy);
        // SAFETY: Both full-sized frames outlive the local, unconnected stream.
        assert!(unsafe { frameline_pw_check_handoff(live.as_ptr(), privacy.as_ptr()) });
    }

    #[test]
    fn rejects_invalid_frame_size_and_timestamp_offline() {
        let frame = vec![0; VIDEO.frame_bytes()];
        for actual in [0, frame.len() - 1, frame.len() + 1] {
            assert!(matches!(
                validate_frame(&vec![0; actual], 0),
                Err(CameraError::FrameSize { expected, actual: got })
                    if expected == frame.len() && got == actual
            ));
        }
        assert_eq!(validate_frame(&frame, i64::MAX as u64).unwrap(), i64::MAX);
        assert!(matches!(
            validate_frame(&frame, i64::MAX as u64 + 1),
            Err(CameraError::Timestamp)
        ));
    }

    #[test]
    fn native_failures_are_negative_even_without_errno() {
        // SAFETY: Only changes errno on this thread and restores it before returning.
        assert!(unsafe { frameline_pw_check_errno() });
        assert!(matches!(
            check(-libc::ENOMEM),
            Err(CameraError::PipeWire(e)) if e.raw_os_error() == Some(libc::ENOMEM)
        ));
    }

    #[test]
    fn spa_format_and_memfd_buffers_round_trip() {
        // SAFETY: Both calls build and parse stack-local SPA pods.
        unsafe {
            assert!(frameline_pw_check_format(VIDEO.frame_bytes()));
            assert!(!frameline_pw_check_format(VIDEO.frame_bytes() - 1));
        }
    }

    #[test]
    fn links_follow_node_id_and_removal() {
        // SAFETY: Exercises the registry callbacks on a local tracker.
        assert!(unsafe { frameline_pw_check_links() });
    }

    #[test]
    fn wake_requires_continuous_demand() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut demand = DemandDebouncer::new();
        assert!(!demand.update(1, start));
        assert!(!demand.update(0, at(300)));
        assert!(!demand.update(1, at(350)));
        assert!(!demand.update(2, at(749)));
        assert!(demand.update(1, at(750)));
        assert!(demand.update(3, at(900)));
        assert!(!demand.update(0, at(901)));
        assert!(!demand.update(1, at(902)));
    }

    #[test]
    fn attach_and_submit_when_daemon_is_available() {
        fn assert_shared<T: Send + Sync>() {}
        assert_shared::<PipeWireCamera>();
        let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") else {
            return;
        };
        if !PathBuf::from(runtime).join("pipewire-0").exists() {
            return;
        }
        let camera = match PipeWireCamera::new() {
            Ok(camera) => camera,
            Err(CameraError::PipeWire(err))
                if matches!(
                    err.raw_os_error(),
                    Some(
                        libc::EACCES
                            | libc::EPERM
                            | libc::ENOENT
                            | libc::ECONNREFUSED
                            | libc::EHOSTDOWN
                    )
                ) =>
            {
                eprintln!("Skipping inaccessible PipeWire socket ({err})");
                return;
            }
            Err(err) => panic!("{err}"),
        };
        let _ = camera.consumer_count();
        camera.check_health().unwrap();
        let frame = camera.slates.get(SlateKind::Waking);
        camera
            .push_nv12_frame(frame, frameline_frame::monotonic_ns())
            .unwrap();
        camera.push_slate(SlateKind::Privacy).unwrap();
    }
}
