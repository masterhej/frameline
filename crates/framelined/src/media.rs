use crate::{Shared, config::Config, ingest::corrupt};
use frameline_frame::{AccessUnit, DmaBufWireMsg, GradeParams, StreamStats};
use frameline_media::{Bgrx, DmaBuf, DmaBufBroadcaster, GpuSelector, MediaPipeline};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Timings {
    samples: Vec<f32>,
    next: usize,
}

impl Timings {
    fn record(&mut self, elapsed: Duration, stats: &mut StreamStats) {
        const WINDOW: usize = 120;
        let ms = elapsed.as_secs_f32() * 1000.;
        if self.samples.len() < WINDOW {
            self.samples.push(ms);
        } else {
            self.samples[self.next] = ms;
        }
        self.next = (self.next + 1) % WINDOW;
        let mut sorted = [0.; WINDOW];
        let data = &mut sorted[..self.samples.len()];
        data.copy_from_slice(&self.samples);
        data.sort_unstable_by(f32::total_cmp);
        let percentile = |p: usize| data[(data.len() * p).div_ceil(100) - 1];
        stats.decode_grade_p50_ms = percentile(50);
        stats.decode_grade_p95_ms = percentile(95);
    }
}

// A separate, immutable black surface clears the last camera texture on OBS
// transitions. The media crate exports DMA-BUFs only from decoded pictures,
// so use its 64x64 limited-black H.264 test picture in an isolated decoder.
pub(crate) fn black_idr() -> AccessUnit {
    AccessUnit {
        generation: 1,
        seq: 0,
        pts_90k: None,
        rx_ns: 0,
        is_idr: true,
        has_sps: true,
        has_pps: true,
        has_b_slice: false,
        corrupt: false,
        vui: None,
        data: vec![
            0, 0, 0, 1, 0x67, 0x64, 0, 0x0a, 0xac, 0xb4, 0x21, 0x36, 2, 0x20, 0, 0, 3, 0, 0x20, 0,
            0, 6, 0x51, 0xe2, 0x44, 0xd4, 0, 0, 0, 1, 0x68, 0xef, 0x0f, 0x2c, 0x8b, 0, 0, 1, 0x65,
            0x88, 0x84, 4, 0xbf, 0xfe, 0xf7, 0xad, 0xdf, 0x81, 0x4d, 0xc3, 0x2b, 0x35, 0x6b, 0xba,
            0x57, 0x38, 0xb4, 0x95, 0xad, 0xe4, 3, 0x93, 0x2d, 0xb0, 0x44, 0xd4, 0x56, 0x9e, 0x2e,
            0xf7,
        ],
    }
}

fn black_slate(selector: GpuSelector) -> Option<DmaBuf> {
    let mut pipeline = MediaPipeline::new(selector).ok()?;
    match pipeline
        .decode_and_grade(&black_idr(), &GradeParams::default())?
        .bgrx
    {
        Bgrx::DmaBuf(buf) => Some(buf),
        Bgrx::Cpu(_) => None,
    }
}

fn sink_grade(requested: GradeParams) -> GradeParams {
    // Both NV12 sinks negotiate limited range. Quantize once in the grader.
    GradeParams {
        preserve_full_range_yuv: false,
        ..requested
    }
}

pub fn run(shared: &Shared, config: &Config, mut obs: DmaBufBroadcaster) {
    let selector = GpuSelector {
        drm_device: config.drm_device.clone(),
    };
    let mut pipeline = MediaPipeline::new(selector.clone()).unwrap_or_else(|e| {
        eprintln!("DRM unavailable, using CPU: {e}");
        MediaPipeline::cpu()
    });
    let gpu = selector
        .select()
        .ok()
        .flatten()
        .map(|g| g.render_node.display().to_string());
    let black = gpu.as_ref().and_then(|_| black_slate(selector));
    shared.state().gpu = gpu;
    let mut timings = Timings::default();
    let mut expected = None;
    let mut previous = None;
    let mut refresh = Instant::now();
    let mut sample = refresh;
    let (mut frames, mut bytes) = (0, 0);
    let mut seq = 0;
    while !shared.stopping() {
        // Take the AU before sampling the reset latch. An AU arriving after
        // a privacy cycle must never be graded into the previous pool.
        let pending = shared.queue.pop();
        let clients = obs.client_count() as u32;
        let now = Instant::now();
        let (output, clients_changed, reset_pool, recycled) = {
            let mut state = shared.state();
            let clients_changed = clients != state.obs;
            state.obs = clients;
            let elapsed = now.duration_since(sample).as_secs_f32();
            if elapsed >= 1.0 {
                let stats = &mut state.stats;
                stats.fps = (stats.frames_decoded - frames) as f32 / elapsed;
                stats.bitrate_mbps = (stats.bytes_rx - bytes) as f32 * 8e-6 / elapsed;
                frames = stats.frames_decoded;
                bytes = stats.bytes_rx;
                sample = now;
            }
            (
                state.fsm.output(),
                clients_changed,
                std::mem::take(&mut state.fsm.reset_pool_pending),
                state.recycled_nv12.take(),
            )
        };
        if reset_pool
            || (output.slate().is_some()
                && (previous != Some(output) || clients_changed || now >= refresh))
        {
            obs.publish_slate_clear(seq);
            seq += 1;
            if let Some(buf) = &black {
                obs.publish(buf, seq, DmaBufWireMsg::FLAG_SLATE);
                seq += 1;
            }
            refresh = now + Duration::from_millis(200);
        }
        if reset_pool {
            pipeline.reset_gpu_pool();
        }
        if let Some(data) = recycled {
            pipeline.recycle_nv12(data);
        }
        previous = Some(output);
        let Some(au) = pending else {
            continue;
        };
        let clean_idr = au.is_idr && au.has_sps && au.has_pps;
        let grade = {
            let mut state = shared.state();
            if state.fsm.generation() != au.generation || state.fsm.privacy || shared.stopping() {
                continue;
            }
            if corrupt(&au) {
                state.stats.corrupt_aus += 1;
                expected = None;
                continue;
            }
            // A queue overwrite or damaged reference invalidates the rest of the GOP.
            if !clean_idr && expected != Some((au.generation, au.seq)) {
                continue;
            }
            sink_grade(state.grade)
        };
        let start = Instant::now();
        let Some(frame) = pipeline.decode_and_grade(&au, &grade) else {
            expected = None;
            continue;
        };
        let elapsed = start.elapsed();
        expected = Some((au.generation, au.seq + 1));
        let mut state = shared.state();
        if !state.fsm.decoded(au.generation, clean_idr, Instant::now()) {
            drop(state);
            obs.publish_slate_clear(seq);
            seq += 1;
            pipeline.recycle_nv12(frame.nv12.data);
            continue;
        }
        state.stats.frames_decoded += 1;
        state.stats.input_color = Some(frame.input_color);
        timings.record(elapsed, &mut state.stats);
        state.backend = match (frame.vaapi, &frame.bgrx) {
            (true, Bgrx::DmaBuf(_)) => "vaapi+vulkan",
            (true, _) => "vaapi+cpu",
            (false, Bgrx::DmaBuf(_)) => "cpu+vulkan",
            _ => "cpu",
        };
        let published_to_obs = if let Bgrx::DmaBuf(buf) = &frame.bgrx {
            drop(state);
            let sent = shared.publish_live(au.generation, || obs.publish(buf, seq, 0));
            seq += 1;
            state = shared.state();
            sent.is_some_and(|count| count > 0)
        } else {
            false
        };
        if shared.stopping() || !state.fsm.live(au.generation) {
            drop(state);
            obs.publish_slate_clear(seq);
            seq += 1;
            pipeline.recycle_nv12(frame.nv12.data);
            continue;
        }
        if published_to_obs {
            state.stats.frames_published += 1;
        }
        // Store the delivery marker alongside the accepted mailbox frame.
        if state.fsm.frames.publish(au.generation, frame.nv12) {
            state.published_to_obs = published_to_obs;
        }
    }
    obs.publish_slate_clear(seq);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_gate_excludes_invalidation_without_holding_status_lock() {
        let shared = Shared::new(&Config {
            always_on: true,
            ..Default::default()
        });
        let generation = shared.transition(|state| {
            let fsm = &mut state.fsm;
            let now = Instant::now();
            fsm.connected();
            fsm.temperature(false);
            fsm.tick(0, now);
            let generation = fsm.generation();
            assert!(fsm.started(generation, now));
            assert!(fsm.decoded(generation, true, now));
            generation
        });
        assert!(shared.publish_live(generation - 1, || panic!()).is_none());
        assert!(
            shared
                .publish_live(generation, || {
                    assert!(shared.publish_gate.try_lock().is_err());
                    assert!(shared.state.try_lock().is_ok());
                })
                .is_some()
        );
        shared.transition(|state| state.fsm.privacy(true));
        assert!(shared.publish_live(generation, || panic!()).is_none());
        let current = shared.state().fsm.generation();
        assert!(shared.publish_live(current, || panic!()).is_none());
        assert_eq!(shared.state().stats.frames_published, 0);
    }

    #[test]
    fn cpu_only_obs_receives_disconnect_privacy_and_final_clear() {
        use std::{
            io::Read,
            os::{
                fd::FromRawFd,
                unix::{ffi::OsStrExt, net::UnixStream},
            },
        };
        let config = Config {
            drm_device: Some("missing-render-node".into()),
            ..Default::default()
        };
        let shared = Shared::new(&config);
        let path =
            std::env::temp_dir().join(format!("frameline-clear-{}.sock", std::process::id()));
        let obs = DmaBufBroadcaster::bind_at(&path).unwrap();
        // SAFETY: create a fresh packet socket and transfer sole ownership to
        // the stream wrapper for timed reads. The zeroed address is terminated.
        let mut client = unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
            assert!(fd >= 0);
            let client = UnixStream::from_raw_fd(fd);
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            addr.sun_family = libc::AF_UNIX as _;
            let bytes = path.as_os_str().as_bytes();
            assert!(bytes.len() < addr.sun_path.len());
            for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
                *dst = *src as _;
            }
            assert_eq!(
                libc::connect(
                    fd,
                    (&raw const addr).cast(),
                    size_of::<libc::sockaddr_un>() as _
                ),
                0
            );
            client
        };
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut read_clear = || {
            let mut buf = [0; 48];
            client.read_exact(&mut buf)?;
            Ok::<_, std::io::Error>(DmaBufWireMsg::from_ne_bytes(buf))
        };
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| run(&shared, &config, obs));
            let initial = read_clear();
            shared.transition(|state| state.fsm.privacy(true));
            let privacy = read_clear();
            shared.stop();
            worker.join().unwrap();
            let final_clear = read_clear().unwrap();
            let initial = initial.unwrap();
            let privacy = privacy.unwrap();
            assert!(initial.seq < privacy.seq && privacy.seq < final_clear.seq);
            for msg in [initial, privacy, final_clear] {
                assert_eq!(msg.flags, DmaBufWireMsg::FLAG_SLATE);
                assert_eq!((msg.width, msg.height), (0, 0));
            }
            assert!(!shared.state().fsm.reset_pool_pending);
        });
    }

    #[test]
    fn nv12_is_graded_directly_to_limited_range() {
        let requested = GradeParams {
            preserve_full_range_yuv: true,
            zoom: 1.2,
            ..Default::default()
        };
        let effective = sink_grade(requested);
        assert_eq!(effective.zoom, requested.zoom);
        let frame = MediaPipeline::cpu()
            .decode_and_grade(&black_idr(), &effective)
            .unwrap();
        assert_eq!(frame.nv12.meta.color, frameline_pipewire::VIDEO.color);
    }

    #[test]
    fn privacy_flushes_pending_frame_and_rejects_in_flight_decode() {
        let shared = Shared::new(&Config {
            always_on: true,
            ..Default::default()
        });
        let mut state = shared.state();
        let fsm = &mut state.fsm;
        let now = Instant::now();
        fsm.connected();
        fsm.temperature(false);
        fsm.tick(0, now);
        fsm.started(fsm.generation(), now);
        let mut au = black_idr();
        au.generation = fsm.generation();
        let frame = MediaPipeline::cpu()
            .decode_and_grade(&au, &GradeParams::default())
            .unwrap()
            .nv12;
        assert!(fsm.decoded(au.generation, au.is_idr, now));
        assert!(fsm.frames.publish(au.generation, frame.clone()));
        fsm.privacy(true);
        assert!(fsm.frames.take().is_none());
        assert!(!fsm.decoded(au.generation, true, now));
        assert!(!fsm.frames.publish(au.generation, frame));
    }

    #[test]
    fn percentiles_use_a_bounded_rolling_window() {
        let mut timings = Timings::default();
        let mut stats = StreamStats::default();
        for ms in 1..=220 {
            timings.record(Duration::from_millis(ms), &mut stats);
        }
        assert_eq!(stats.decode_grade_p50_ms.round(), 160.);
        assert_eq!(stats.decode_grade_p95_ms.round(), 214.);
    }
}
