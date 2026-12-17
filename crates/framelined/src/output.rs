use crate::{Shared, config::Config};
use frameline_frame::{ColorRange, GradedFrame, PixelFormat, monotonic_ns};
use frameline_pipewire::{PipeWireCamera, Slates, VIDEO};
use frameline_v4l2::{ClientUsageWatcher, V4l2Error, V4l2Loopback};
use std::{
    thread,
    time::{Duration, Instant},
};

const RETRY: Duration = Duration::from_secs(5);
const PW_REFRESH: Duration = Duration::from_millis(500);
const MIRROR_REFRESH: Duration = Duration::from_millis(200);

struct Usage<W> {
    watcher: Option<W>,
    retry: Instant,
    consumers: u32,
}

impl<W> Usage<W> {
    fn poll(
        &mut self,
        now: Instant,
        open: impl FnOnce() -> Result<W, V4l2Error>,
        poll: impl FnOnce(&W) -> Result<Option<u32>, V4l2Error>,
    ) -> u32 {
        if self.watcher.is_none() && now >= self.retry {
            self.retry = now + RETRY;
            self.watcher = open().ok();
        }
        if let Some(watcher) = &self.watcher {
            match poll(watcher) {
                Ok(Some(count)) => self.consumers = count,
                Ok(None) => {}
                Err(err) => {
                    eprintln!("V4L2 usage unavailable: {err}");
                    self.watcher = None;
                    self.retry = now + RETRY;
                }
            }
        }
        self.consumers
    }
}

struct Mirror {
    camera: V4l2Loopback,
    usage: Usage<ClientUsageWatcher>,
    slates: Slates,
}

impl Mirror {
    fn open(config: &Config) -> Result<Option<Self>, V4l2Error> {
        if config.no_v4l2 {
            return Ok(None);
        }
        let camera = match &config.v4l2_device {
            Some(path) => V4l2Loopback::open_device(path, VIDEO)?,
            None => V4l2Loopback::open(VIDEO)?,
        };
        Ok(camera.map(|camera| Self {
            usage: Usage {
                watcher: None,
                retry: Instant::now(),
                consumers: 0,
            },
            camera,
            slates: Slates::default(),
        }))
    }

    fn poll(&mut self) -> u32 {
        self.usage.poll(
            Instant::now(),
            || self.camera.usage_watcher(),
            |watcher| watcher.poll(0),
        )
    }
}

fn limited_chroma(sample: u8) -> u8 {
    let scaled = (i32::from(sample) - 128) * 224;
    (128 + (scaled + 127).div_euclid(255)) as u8
}

// The permanent sinks negotiate 1080p limited BT.709. Upscale luma and
// interleaved UV pairs separately so the 720p option never splits a pair.
fn upscale<const SAMPLE: usize>(src: &[u8], dst: &mut [u8]) {
    // NV12 has the same byte stride on both planes, with half as many UV pairs.
    let (rows, _) = src.as_chunks::<1280>();
    for (y, row) in dst.as_chunks_mut::<1920>().0.iter_mut().enumerate() {
        for (pair, triple) in rows[y * 2 / 3]
            .chunks_exact(2 * SAMPLE)
            .zip(row.chunks_exact_mut(3 * SAMPLE))
        {
            triple[..2 * SAMPLE].copy_from_slice(pair);
            triple[2 * SAMPLE..].copy_from_slice(&pair[SAMPLE..]);
        }
    }
}

fn normalize<'a>(frame: &'a mut GradedFrame, scratch: &'a mut Vec<u8>) -> Option<&'a [u8]> {
    let (w, h) = (frame.meta.width, frame.meta.height);
    if frame.meta.format != PixelFormat::Nv12
        || !matches!((w, h), (1920, 1080) | (1280, 720))
        || frame.data.len() != PixelFormat::Nv12.packed_size(w, h)
    {
        return None;
    }
    if frame.meta.color.range == ColorRange::Full {
        let (y, uv) = frame.data.split_at_mut((w * h) as usize);
        for sample in y {
            *sample = (16 + (u16::from(*sample) * 219 + 127) / 255) as u8;
        }
        for sample in uv {
            *sample = limited_chroma(*sample);
        }
        frame.meta.color = VIDEO.color;
    }
    if w == 1280 {
        scratch.resize(VIDEO.frame_bytes(), 0);
        let (y, uv) = frame.data.split_at((w * h) as usize);
        let (out_y, out_uv) = scratch.split_at_mut((VIDEO.width * VIDEO.height) as usize);
        upscale::<1>(y, out_y);
        upscale::<2>(uv, out_uv);
        Some(scratch)
    } else {
        Some(&frame.data)
    }
}

fn slate_due(now: Instant, next: &mut Instant, interval: Duration, changed: bool) -> bool {
    if changed || now >= *next {
        *next = now + interval;
        true
    } else {
        false
    }
}

// Check the native stream on idle ticks too. The retry deadline is set
// when opening so a long-lived stream can reconnect on the next tick.
fn check_pipewire<C>(
    pw: &mut Option<C>,
    health: impl FnOnce(&C) -> Result<(), frameline_pipewire::CameraError>,
) {
    if let Some(camera) = pw
        && let Err(err) = health(camera)
    {
        eprintln!("PipeWire disconnected: {err}");
        *pw = None;
    }
}

pub fn run(shared: &Shared, config: &Config) {
    let mut mirror = None;
    let mut v4l2_retry = Instant::now();
    let mut pw = None;
    let mut reconnect = Instant::now();
    let mut previous = None;
    let mut pw_refresh = reconnect;
    let mut mirror_refresh = reconnect;
    let mut scratch = Vec::new();
    while !shared.stopping() {
        let now = Instant::now();
        if pw.is_none() && now >= reconnect {
            reconnect = now + RETRY;
            match PipeWireCamera::new() {
                Ok(camera) => {
                    pw = Some(camera);
                    previous = None;
                }
                Err(e) => eprintln!("PipeWire unavailable: {e}"),
            }
        }
        check_pipewire(&mut pw, PipeWireCamera::check_health);
        if mirror.is_none() && !config.no_v4l2 && now >= v4l2_retry {
            v4l2_retry = now + RETRY;
            match Mirror::open(config) {
                Ok(Some(m)) => {
                    eprintln!("V4L2 mirror attached: {}", m.camera.path().display());
                    mirror = Some(m);
                    previous = None;
                }
                Ok(None) => {}
                Err(e) => eprintln!("V4L2 mirror unavailable: {e}"),
            }
        }
        let usage = mirror.as_mut().map_or(0, Mirror::poll);
        let (mut frame, published_to_obs) = {
            let mut state = shared.state();
            state.pipewire = pw.as_ref().map_or(0, |p| p.consumer_count() as u32);
            state.v4l2 = usage;
            (state.fsm.frames.take(), state.published_to_obs)
        };
        let live = frame.as_mut().and_then(|frame| {
            let generation = frame.meta.generation;
            normalize(frame, &mut scratch).map(|data| (generation, data))
        });
        let had_frame = live.is_some();
        let mut pw_error = None;
        let mut mirror_result = None;
        let mut submitted = false;
        if let Some((generation, data)) = live {
            if let Some(camera) = &pw
                && let Some(result) =
                    shared.publish_live(generation, || camera.push_nv12_frame(data, monotonic_ns()))
            {
                submitted = result.is_ok();
                pw_error = result.err();
            }
            if let Some(m) = &mut mirror {
                mirror_result = shared.publish_live(generation, || m.camera.write_frame(data));
                submitted |= matches!(mirror_result, Some(Ok(())));
            }
        }
        // Sample again after both gated writes. If privacy intervened between
        // sinks, overwrite both immediately and omit this frame from delivery stats.
        let output = {
            let mut state = shared.state();
            if submitted
                && !published_to_obs
                && !shared.stopping()
                && live.is_some_and(|(generation, _)| state.fsm.live(generation))
            {
                state.stats.frames_published += 1;
            }
            if let Some(frame) = frame {
                state.recycled_nv12 = Some(frame.data);
            }
            state.fsm.output()
        };
        if let Some(kind) = output.slate() {
            let changed = previous != Some(output) || had_frame;
            if let Some(camera) = &pw
                && slate_due(now, &mut pw_refresh, PW_REFRESH, changed)
            {
                pw_error = camera.push_slate(kind).err();
            }
            if let Some(m) = &mut mirror
                && slate_due(now, &mut mirror_refresh, MIRROR_REFRESH, changed)
            {
                mirror_result = Some(m.camera.write_frame(m.slates.get(kind)));
            }
        }
        previous = Some(output);
        match mirror_result {
            Some(Ok(())) | None => {}
            Some(Err(V4l2Error::WouldBlock)) => mirror_refresh = now,
            Some(Err(err)) => {
                eprintln!("V4L2 mirror failed: {err}");
                mirror = None;
            }
        }
        if let Some(err) = pw_error {
            eprintln!("PipeWire submission failed: {err}");
            pw = None;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use frameline_frame::{Colorimetry, FrameMeta};

    #[test]
    fn idle_health_error_releases_pipewire_for_reconnect() {
        let mut pw = Some(());
        check_pipewire(&mut pw, |_| Ok(()));
        assert!(pw.is_some());
        check_pipewire(&mut pw, |_| {
            Err(frameline_pipewire::CameraError::PipeWire(
                std::io::ErrorKind::BrokenPipe.into(),
            ))
        });
        assert!(pw.is_none());
        assert_eq!(RETRY, Duration::from_secs(5));
    }

    #[test]
    fn unchanged_slates_refresh_and_privacy_preempts_timer() {
        let start = Instant::now();
        for (interval, ms) in [(PW_REFRESH, 500), (MIRROR_REFRESH, 200)] {
            let mut next = start;
            assert!(slate_due(start, &mut next, interval, false));
            assert!(!slate_due(
                start + Duration::from_millis(ms - 1),
                &mut next,
                interval,
                false
            ));
            let deadline = start + Duration::from_millis(ms);
            assert!(slate_due(deadline, &mut next, interval, false));
            assert!(slate_due(deadline, &mut next, interval, true));
        }
    }

    #[test]
    fn chroma_rounds_symmetrically_about_neutral() {
        for sample in 0..=255 {
            let expected = 128. + ((f64::from(sample) - 128.) * 224. / 255.).round();
            assert_eq!(limited_chroma(sample), expected as u8);
        }
    }

    #[test]
    fn usage_error_preserves_demand_through_reopen() {
        let now = Instant::now();
        let mut usage = Usage {
            watcher: Some(()),
            retry: now,
            consumers: 3,
        };
        let error = || Err(V4l2Error::UsageEventsUnsupported);
        assert_eq!(usage.poll(now, || panic!(), |_| error()), 3);
        assert_eq!(usage.poll(now + RETRY / 2, || panic!(), |_| panic!()), 3);
        assert_eq!(
            usage.poll(
                now + RETRY,
                || Err(V4l2Error::UsageEventsUnsupported),
                |_| panic!()
            ),
            3
        );
        assert_eq!(usage.poll(now + RETRY * 2, || Ok(()), |_| Ok(None)), 3);
        assert_eq!(usage.poll(now + RETRY * 2, || panic!(), |_| Ok(Some(0))), 0);
    }

    #[test]
    fn converts_720p_and_keeps_chroma_paired() {
        let mut frame = GradedFrame {
            meta: FrameMeta {
                generation: 4,
                seq: 0,
                pts_90k: None,
                rx_ns: 0,
                ready_ns: 0,
                width: 1280,
                height: 720,
                format: PixelFormat::Nv12,
                color: Colorimetry::bt709_full(),
            },
            data: vec![0; 1280 * 720 * 3 / 2],
        };
        frame.data[1] = 255;
        frame.data[1280 * 720..][..4].copy_from_slice(&[0, 255, 255, 0]);
        let mut scratch = Vec::new();
        let data = normalize(&mut frame, &mut scratch).unwrap();
        assert_eq!(data.len(), VIDEO.frame_bytes());
        assert_eq!(&data[..3], &[16, 235, 235]);
        assert_eq!(&data[1920 * 1080..][..6], &[16, 240, 240, 16, 240, 16]);
        assert_eq!(frame.meta.generation, 4);
        assert_eq!(frame.meta.color, VIDEO.color);
    }

    #[test]
    fn uv_rows_follow_the_same_vertical_scale_as_luma() {
        let mut src = vec![0; 1280 * 360];
        for (y, row) in src.as_chunks_mut::<1280>().0.iter_mut().enumerate() {
            row.as_chunks_mut::<2>().0.fill((y as u16).to_le_bytes());
        }
        let mut dst = vec![0; 1920 * 540];
        upscale::<2>(&src, &mut dst);
        for (y, row) in dst.as_chunks::<1920>().0.iter().enumerate() {
            let expected = ((y * 2 / 3) as u16).to_le_bytes();
            assert!(
                row.as_chunks::<2>().0.iter().all(|&uv| uv == expected),
                "UV row {y}"
            );
        }
    }

    #[test]
    fn optional_mirror() {
        assert!(
            Mirror::open(&Config {
                no_v4l2: true,
                ..Default::default()
            })
            .unwrap()
            .is_none()
        );
        assert!(
            Mirror::open(&Config {
                v4l2_device: Some("missing-loopback".into()),
                ..Default::default()
            })
            .unwrap()
            .is_none()
        );
    }
}
