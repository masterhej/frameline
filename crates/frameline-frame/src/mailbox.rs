use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Capacity-1 latest-wins mailbox with monotonic generation filtering.
///
/// Mirrors Vulkan `MAILBOX` presentation semantics: the producer never blocks
/// on a slow consumer; overwriting an unconsumed slot drops the superseded item
/// immediately, and any publish carrying an older generation is discarded.
#[derive(Debug)]
pub struct Mailbox<T> {
    generation: AtomicU64,
    dropped_overwrites: AtomicU64,
    dropped_stale: AtomicU64,
    slot: Mutex<Option<(u64, T)>>,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Mailbox<T> {
    pub const fn new() -> Self {
        Self {
            generation: AtomicU64::new(1),
            dropped_overwrites: AtomicU64::new(0),
            dropped_stale: AtomicU64::new(0),
            slot: Mutex::new(None),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Increment generation and immediately invalidate any buffered frame from
    /// previous generations (used on unplug, privacy toggle, or restart).
    pub fn advance_generation(&self) -> u64 {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let next = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = None;
        next
    }

    /// Publish a frame tagged with `generation`.
    ///
    /// Returns `true` if accepted into the mailbox, or `false` if rejected as
    /// stale (`generation != current generation`). If an older unconsumed item from
    /// the current generation was present, it is replaced and returned in the
    /// drop path (incrementing `dropped_overwrites`).
    pub fn publish(&self, generation: u64, item: T) -> bool {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if generation != self.generation.load(Ordering::Acquire) {
            self.dropped_stale.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if guard.replace((generation, item)).is_some() {
            self.dropped_overwrites.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Take the latest frame if one is waiting for the current generation.
    pub fn take(&self) -> Option<T> {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.generation.load(Ordering::Acquire);
        match guard.take() {
            Some((generation, item)) if generation == current => Some(item),
            Some(_) => {
                self.dropped_stale.fetch_add(1, Ordering::Relaxed);
                None
            }
            None => None,
        }
    }

    pub fn dropped_overwrites(&self) -> u64 {
        self.dropped_overwrites.load(Ordering::Relaxed)
    }

    pub fn dropped_stale(&self) -> u64 {
        self.dropped_stale.load(Ordering::Relaxed)
    }
}
