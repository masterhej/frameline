mod config;
mod control;
mod fsm;
mod ingest;
mod ipc;
mod media;
mod output;

use config::{Config, Settings};
use frameline_frame::{CameraTelemetry, GradeParams, StreamStats};
use frameline_media::DmaBufBroadcaster;
use fsm::Fsm;
use std::{
    env, io,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn signal(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

fn install_signals() -> io::Result<()> {
    // SAFETY: initialized signal mask, static handler performs only an atomic
    // store.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_sigaction = signal as *const () as libc::sighandler_t;
        for sig in [libc::SIGINT, libc::SIGTERM] {
            if libc::sigaction(sig, &action, std::ptr::null_mut()) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

struct State {
    fsm: Fsm,
    camera: Settings,
    grade: GradeParams,
    telemetry: CameraTelemetry,
    stats: StreamStats,
    // Captured with the mailbox frame so T3 only counts its first delivery.
    published_to_obs: bool,
    recycled_nv12: Option<Vec<u8>>,
    gpu: Option<String>,
    backend: &'static str,
    pipewire: u32,
    obs: u32,
    v4l2: u32,
    shutdown: bool,
}

impl State {
    fn new(config: &Config) -> Self {
        Self {
            fsm: Fsm::new(config.always_on),
            camera: config.camera,
            grade: GradeParams::default(),
            telemetry: CameraTelemetry::default(),
            stats: StreamStats::default(),
            published_to_obs: false,
            recycled_nv12: None,
            gpu: None,
            backend: "idle",
            pipewire: 0,
            obs: 0,
            v4l2: 0,
            shutdown: false,
        }
    }

    fn consumers(&self) -> usize {
        self.pipewire as usize + self.obs as usize + self.v4l2 as usize
    }
}

struct Shared {
    // Serialize generation changes with mailbox access. HTTP, stream reads,
    // decode and output I/O run outside this lock.
    state: Mutex<State>,
    queue: ingest::Queue,
    sessions: ingest::SessionSlot,
    // Acquire before state for generation changes and final sink submissions.
    publish_gate: Mutex<()>,
    quit: AtomicBool,
}

impl Shared {
    fn new(config: &Config) -> Self {
        Self {
            state: Mutex::new(State::new(config)),
            queue: ingest::Queue::default(),
            sessions: ingest::SessionSlot::default(),
            publish_gate: Mutex::new(()),
            quit: AtomicBool::new(false),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn transition<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let _gate = self.publish_gate.lock().unwrap_or_else(|e| e.into_inner());
        change(&mut self.state())
    }

    fn publish_live<R>(&self, generation: u64, submit: impl FnOnce() -> R) -> Option<R> {
        let _gate = self.publish_gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopping() || !self.state().fsm.live(generation) {
            return None;
        }
        // Only the gate spans the nonblocking submission. Status can still run.
        Some(submit())
    }

    fn stopping(&self) -> bool {
        self.quit.load(Ordering::Acquire) || INTERRUPTED.load(Ordering::Relaxed)
    }

    fn stop(&self) {
        self.quit.store(true, Ordering::Release);
        self.sessions.close();
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::args()
        .skip(1)
        .any(|s| matches!(s.as_str(), "--help" | "-h"))
    {
        println!("{}", config::USAGE);
        return Ok(());
    }
    let config = Config::parse(
        env::args().skip(1),
        env::var_os("XDG_RUNTIME_DIR").map(Into::into),
    )?;
    install_signals()?;
    let server = ipc::Server::bind(&config.socket)?;
    let obs = DmaBufBroadcaster::bind_at(&config.dmabuf_socket)?;
    let shared = Shared::new(&config);
    thread::scope(|scope| -> io::Result<()> {
        let ingest = thread::Builder::new()
            .name("T1 Ingest".into())
            .spawn_scoped(scope, || ingest::run(&shared))?;
        let media = thread::Builder::new()
            .name("T2 Media".into())
            .spawn_scoped(scope, || media::run(&shared, &config, obs))
            .inspect_err(|_| shared.stop())?;
        let output = thread::Builder::new()
            .name("T3 Output".into())
            .spawn_scoped(scope, || output::run(&shared, &config))
            .inspect_err(|_| shared.stop())?;
        let ipc = thread::Builder::new()
            .name("T4 IPC".into())
            .spawn_scoped(scope, || server.run(&shared))
            .inspect_err(|_| shared.stop())?;
        // The main thread is T0 and owns the only HTTP client.
        control::run(&shared, &config, || {
            ingest.is_finished() || media.is_finished() || output.is_finished() || ipc.is_finished()
        });
        Ok(())
    })?;
    Ok(())
}
