use frameline_frame::{GradedFrame, Mailbox, SlateKind};
use frameline_pipewire::DemandDebouncer;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraState {
    Absent,
    NetUp,
    Ready,
    Starting,
    WaitIdr,
    Live,
    Stopping,
    Recovering,
    Cooling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputState {
    Disconnected,
    Waking,
    Live,
    Privacy,
    Thermal,
    Fault,
}

impl OutputState {
    pub fn slate(self) -> Option<SlateKind> {
        Some(match self {
            Self::Disconnected => SlateKind::Disconnected,
            Self::Waking => SlateKind::Waking,
            Self::Privacy => SlateKind::Privacy,
            Self::Thermal => SlateKind::Thermal,
            Self::Fault => SlateKind::Fault,
            Self::Live => return None,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Prepare,
    Start,
    Stop,
    Exit,
    Poll,
    KeepAlive,
}

const GRACE: Duration = Duration::from_secs(15);
const IDLE_EXIT: Duration = Duration::from_secs(600);

pub struct Fsm {
    pub camera: CameraState,
    pub always_on: bool,
    pub privacy: bool,
    pub frames: Mailbox<GradedFrame>,
    demand: DemandDebouncer,
    idle_since: Option<Instant>,
    exited: bool,
    stop_pending: bool,
    // A failed HTTP request leaves the sensor state uncertain.
    pub camera_streaming: bool,
    pub reset_pool_pending: bool,
    retry_at: Option<Instant>,
    backoff: Duration,
    frame_deadline: Option<Instant>,
}

impl Fsm {
    pub fn new(always_on: bool) -> Self {
        Self {
            camera: CameraState::Absent,
            always_on,
            privacy: false,
            frames: Mailbox::new(),
            demand: DemandDebouncer::new(),
            idle_since: None,
            exited: false,
            stop_pending: false,
            camera_streaming: false,
            reset_pool_pending: false,
            retry_at: None,
            backoff: Duration::from_secs(1),
            frame_deadline: None,
        }
    }

    // Privacy masks every transport state, including unplug and recovery.
    pub fn output(&self) -> OutputState {
        if self.privacy {
            return OutputState::Privacy;
        }
        match self.camera {
            CameraState::Cooling => OutputState::Thermal,
            CameraState::Recovering => OutputState::Fault,
            CameraState::Starting | CameraState::WaitIdr => OutputState::Waking,
            CameraState::Live => OutputState::Live,
            _ => OutputState::Disconnected,
        }
    }

    pub fn generation(&self) -> u64 {
        self.frames.generation()
    }

    pub fn connected(&mut self) {
        self.camera = CameraState::NetUp;
        self.exited = false;
        self.idle_since = None;
    }

    pub fn disconnected(&mut self) {
        self.frames.advance_generation();
        self.camera = CameraState::Absent;
        self.camera_streaming = false;
        self.stop_pending = false;
        self.retry_at = None;
        self.frame_deadline = None;
        self.backoff = Duration::from_secs(1);
    }

    pub fn temperature(&mut self, hot: bool) {
        if hot && self.camera != CameraState::Cooling {
            self.invalidate();
            self.camera = CameraState::Cooling;
        } else if !hot && matches!(self.camera, CameraState::Cooling | CameraState::NetUp) {
            self.camera = CameraState::Ready;
        }
    }

    fn invalidate(&mut self) {
        self.frames.advance_generation();
        self.frame_deadline = None;
        if matches!(
            self.camera,
            CameraState::Starting | CameraState::WaitIdr | CameraState::Live
        ) {
            self.stop_pending = true;
            self.camera = CameraState::Stopping;
        }
    }

    pub fn privacy(&mut self, enabled: bool) {
        if self.privacy != enabled {
            self.privacy = enabled;
            self.reset_pool_pending |= enabled;
            self.invalidate();
        }
    }

    pub fn reconfigure(&mut self) {
        if matches!(
            self.camera,
            CameraState::Starting | CameraState::WaitIdr | CameraState::Live
        ) {
            self.invalidate();
        }
    }

    pub fn failed(&mut self, now: Instant) {
        self.exited = false;
        self.invalidate();
        if self.camera != CameraState::Cooling {
            self.camera = CameraState::Recovering;
        }
        self.retry_at = Some(now + self.backoff);
        self.backoff = (self.backoff * 2).min(Duration::from_secs(30));
    }

    pub fn prepared(&mut self) {
        self.exited = false;
    }

    pub fn exited(&mut self) {
        self.stopped();
        self.exited = true;
    }

    pub fn stopped(&mut self) {
        self.camera_streaming = false;
        self.stop_pending = false;
        if self.camera == CameraState::Stopping {
            self.camera = CameraState::Ready;
        }
    }

    pub fn started(&mut self, expected_gen: u64, now: Instant) -> bool {
        if self.camera != CameraState::Starting || self.privacy || self.generation() != expected_gen
        {
            return false;
        }
        self.camera = CameraState::WaitIdr;
        // Includes the TCP listener startup window and first GOP.
        self.frame_deadline = Some(now + Duration::from_secs(7));
        true
    }

    pub fn live(&self, generation: u64) -> bool {
        self.generation() == generation && self.output() == OutputState::Live
    }

    pub fn stalled(&self, now: Instant) -> bool {
        self.frame_deadline.is_some_and(|deadline| now >= deadline)
    }

    pub fn backing_off(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|at| now < at)
    }

    pub fn decoded(&mut self, generation: u64, clean_idr: bool, now: Instant) -> bool {
        if self.generation() != generation || self.privacy {
            return false;
        }
        if self.camera == CameraState::WaitIdr && clean_idr {
            self.camera = CameraState::Live;
            self.backoff = Duration::from_secs(1);
        }
        if self.output() != OutputState::Live {
            return false;
        }
        self.frame_deadline = Some(now + Duration::from_secs(3));
        true
    }

    pub fn tick(&mut self, consumers: usize, now: Instant) -> Option<Action> {
        let wake = self.demand.update(consumers, now) || self.always_on;
        let idle = if self.privacy || (!self.always_on && consumers == 0) {
            now.saturating_duration_since(*self.idle_since.get_or_insert(now))
        } else {
            self.idle_since = None;
            Duration::ZERO
        };
        if self.stalled(now) {
            self.failed(now);
        } else if matches!(self.camera, CameraState::Live | CameraState::WaitIdr) && idle >= GRACE {
            self.invalidate();
        }
        // Dispatch each stop once. Even a failed HTTP stop must allow the
        // recovery timer to run and wired USB control to be prepared again.
        if std::mem::take(&mut self.stop_pending) {
            return Some(Action::Stop);
        }
        if self.backing_off(now) {
            return None;
        }
        if self.retry_at.take().is_some() && self.camera == CameraState::Cooling {
            return Some(Action::Prepare);
        }
        match self.camera {
            CameraState::Recovering | CameraState::NetUp => {
                self.camera = CameraState::NetUp;
                Some(Action::Prepare)
            }
            CameraState::Ready if wake && !self.privacy => {
                self.frames.advance_generation();
                self.camera = CameraState::Starting;
                self.camera_streaming = true;
                self.exited = false;
                Some(Action::Start)
            }
            CameraState::Ready if idle >= IDLE_EXIT && !self.exited => Some(Action::Exit),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ready(always_on: bool) -> Fsm {
        let mut f = Fsm::new(always_on);
        f.connected();
        assert_eq!(f.tick(0, Instant::now()), Some(Action::Prepare));
        f.temperature(false);
        f.prepared();
        f
    }
    fn live(now: Instant) -> Fsm {
        let mut f = ready(true);
        assert_eq!(f.tick(0, now), Some(Action::Start));
        assert_eq!(f.output(), OutputState::Waking);
        f.started(f.generation(), now);
        assert!(!f.decoded(f.generation(), false, now));
        assert!(f.decoded(f.generation(), true, now));
        assert_eq!(f.output(), OutputState::Live);
        f
    }
    #[test]
    fn continuous_demand_grace_and_single_idle_exit() {
        let mut f = ready(false);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for (ms, count) in [(0, 1), (300, 0), (320, 2), (719, 1)] {
            assert_eq!(f.tick(count, at(ms)), None);
        }
        assert_eq!(f.tick(1, at(720)), Some(Action::Start));
        f.started(f.generation(), at(720));
        assert!(f.decoded(f.generation(), true, at(800)));
        assert_eq!(f.tick(0, at(900)), None);
        assert_eq!(f.tick(1, at(1100)), None);
        assert_eq!(f.tick(0, at(1200)), None);
        assert!(f.decoded(f.generation(), false, at(16199)));
        assert_eq!(f.tick(0, at(16199)), None);
        assert_eq!(f.tick(0, at(16200)), Some(Action::Stop));
        assert_eq!(f.camera, CameraState::Stopping);
        f.stopped();
        assert_eq!(f.tick(0, at(601199)), None);
        assert_eq!(f.tick(0, at(601200)), Some(Action::Exit));
        f.exited();
        assert_eq!(f.tick(0, at(620000)), None);
    }

    #[test]
    fn failed_idle_exit_retries_after_prepare() {
        let mut f = ready(false);
        let now = Instant::now() + IDLE_EXIT;
        assert_eq!(f.tick(0, now), Some(Action::Exit));
        assert!(!f.exited);
        f.failed(now);
        assert_eq!(f.tick(0, now), None);
        let retry = now + Duration::from_secs(1);
        assert_eq!(f.tick(0, retry), Some(Action::Prepare));
        f.temperature(false);
        f.prepared();
        assert_eq!(f.camera, CameraState::Ready);
        assert_eq!(f.tick(0, retry), Some(Action::Exit));
    }

    #[test]
    fn periodic_failure_after_exit_rearms_idle_exit() {
        let mut f = ready(false);
        let now = Instant::now() + IDLE_EXIT;
        assert_eq!(f.tick(0, now), Some(Action::Exit));
        f.exited();
        let poll = now + Duration::from_secs(2);
        assert_eq!(f.tick(0, poll), None);
        f.failed(poll);
        assert!(!f.exited);
        let retry = poll + Duration::from_secs(1);
        assert_eq!(f.tick(0, retry), Some(Action::Prepare));
        f.temperature(false);
        f.prepared();
        assert_eq!(f.camera, CameraState::Ready);
        assert_eq!(f.tick(0, retry), Some(Action::Exit));
    }

    #[test]
    fn privacy_overrides_always_on_and_rejects_late_idr() {
        let now = Instant::now();
        let mut f = live(now);
        let old = f.generation();
        f.privacy(true);
        f.privacy(true);
        assert_eq!(f.generation(), old + 1);
        assert_eq!(f.output().slate(), Some(SlateKind::Privacy));
        assert_eq!(f.tick(1, now), Some(Action::Stop));
        f.stopped();
        assert_eq!(f.tick(1, now), None);
        f.privacy(false);
        assert_eq!(f.tick(0, now), Some(Action::Start));
        f.started(f.generation(), now);
        assert!(!f.decoded(old, true, now));
        assert_eq!(f.camera, CameraState::WaitIdr);
        f.disconnected();
        assert!(!f.decoded(f.generation(), true, now));
        assert_eq!(f.output(), OutputState::Disconnected);
    }

    #[test]
    fn start_completion_cannot_undo_invalidation_or_replace_a_new_start() {
        for privacy in [true, false] {
            let mut f = ready(true);
            let now = Instant::now();
            assert_eq!(f.tick(0, now), Some(Action::Start));
            assert!(f.camera_streaming);
            let old = f.generation();
            if privacy {
                f.privacy(true);
            } else {
                f.reconfigure();
            }
            assert!(!f.started(old, now));
            assert!(!f.started(f.generation(), now));
            assert_eq!(f.camera, CameraState::Stopping);
            assert!(f.camera_streaming);
            f.stopped();
            assert!(!f.camera_streaming);
            f.privacy(false);
            assert_eq!(f.tick(0, now), Some(Action::Start));
            assert!(!f.started(old, now));
            assert!(f.started(f.generation(), now));
            f.disconnected();
            assert!(!f.camera_streaming);
        }
    }

    #[test]
    fn pool_reset_survives_fast_privacy_cycles() {
        let mut f = ready(false);
        f.privacy(true);
        f.privacy(false);
        assert!(std::mem::take(&mut f.reset_pool_pending));
        f.privacy(true);
        assert!(std::mem::take(&mut f.reset_pool_pending));
        f.privacy(true);
        assert!(!f.reset_pool_pending);
    }

    #[test]
    fn cooling_requires_confirmed_clear() {
        let now = Instant::now();
        let mut f = live(now);
        f.temperature(true);
        assert_eq!(f.camera, CameraState::Cooling);
        assert_eq!(f.output().slate(), Some(SlateKind::Thermal));
        assert_eq!(f.tick(0, now), Some(Action::Stop));
        f.stopped();
        assert_eq!(f.tick(10, now + IDLE_EXIT), None);
        f.temperature(false);
        assert_eq!(f.tick(0, now + IDLE_EXIT), Some(Action::Start));
    }

    #[test]
    fn failed_stop_backs_off_then_prepares_even_during_privacy() {
        let now = Instant::now();
        let mut f = live(now);
        f.privacy(true);
        assert_eq!(f.tick(1, now), Some(Action::Stop));
        f.failed(now);
        assert_eq!(f.camera, CameraState::Recovering);
        assert_eq!(f.output(), OutputState::Privacy);
        assert_eq!(f.tick(1, now + Duration::from_millis(999)), None);
        let retry = now + Duration::from_secs(1);
        assert_eq!(f.tick(1, retry), Some(Action::Prepare));
        assert!(f.camera_streaming);
        f.stopped();
        f.temperature(false);
        assert_eq!(f.tick(1, retry), None);
        f.privacy(false);
        assert_eq!(f.tick(1, retry), Some(Action::Start));
    }

    #[test]
    fn failed_recovery_stop_does_not_starve_prepare() {
        let now = Instant::now();
        let mut f = live(now);
        f.failed(now);
        assert_eq!(f.tick(0, now), Some(Action::Stop));
        f.failed(now);
        assert_eq!(f.tick(0, now + Duration::from_secs(1)), None);
        assert_eq!(
            f.tick(0, now + Duration::from_secs(2)),
            Some(Action::Prepare)
        );
    }

    #[test]
    fn stalled_decoder_backs_off_until_clean_recovery() {
        let now = Instant::now();
        let at = |s| now + Duration::from_secs(s);
        let mut f = live(now);
        assert_eq!(f.tick(0, at(3)), Some(Action::Stop));
        assert_eq!(f.output(), OutputState::Fault);
        f.stopped();
        assert_eq!(f.tick(0, at(3)), None);
        assert_eq!(f.tick(0, at(4)), Some(Action::Prepare));
        f.failed(at(4));
        assert_eq!(f.tick(0, at(5)), None);
        assert_eq!(f.tick(0, at(6)), Some(Action::Prepare));
        f.temperature(false);
        assert_eq!(f.tick(0, at(6)), Some(Action::Start));
        f.started(f.generation(), at(6));
        assert_eq!(f.tick(0, at(13)), Some(Action::Stop));
    }
}
