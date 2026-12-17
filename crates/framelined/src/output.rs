use crate::{Shared, config::Config, fsm::OutputState};
use frameline_frame::{ColorRange, GradedFrame, PixelFormat, monotonic_ns};
use frameline_pipewire::{PipeWireCamera, Slates, VIDEO};
use frameline_v4l2::{ClientUsageWatcher, V4l2Error, V4l2Loopback};
use std::{
    thread,
    time::{Duration, Instant},
};

struct Mirror {
    camera: V4l2Loopback,
    watcher: Option<ClientUsageWatcher>,
    consumers: u32,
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
            watcher: camera.usage_watcher().ok(),
            camera,
            consumers: 0,
            slates: Slates::default(),
        }))
    }

    fn poll(&mut self) -> u32 {
        if let Some(watcher) = &self.watcher {
            match watcher.poll(0) {
                Ok(Some(count)) => self.consumers = count,
                Ok(None) => {}
                Err(err) => {
                    eprintln!("V4L2 usage unavailable: {err}");
                    self.watcher = None;
                    self.consumers = 0;
                }
            }
        }
        self.consumers
    }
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
        for (plane, span) in [(y, 219u16), (uv, 224)] {
            for sample in plane {
                *sample = (16 + (*sample as u16 * span + 127) / 255) as u8;
            }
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

pub fn run(shared: &Shared, config: &Config) {
    let mut mirror = None;
    let mut v4l2_retry = Instant::now();
    let mut pw = None;
    let mut reconnect = Instant::now();
    let mut previous = None;
    let mut refresh = reconnect;
    let mut scratch = Vec::new();
    while !shared.stopping() {
        let now = Instant::now();
        if pw.is_none() && now >= reconnect {
            reconnect = now + Duration::from_secs(5);
            match PipeWireCamera::new() {
                Ok(camera) => {
                    pw = Some(camera);
                    previous = None;
                }
                Err(e) => eprintln!("PipeWire unavailable: {e}"),
            }
        }
        if mirror.is_none() && !config.no_v4l2 && now >= v4l2_retry {
            v4l2_retry = now + Duration::from_secs(5);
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
        let (output, current_generation) = {
            let state = shared.state();
            (state.fsm.output(), state.fsm.generation())
        };
        let mut submitted = false;
        let mut pw_error = None;
        let mut mirror_result = None;
        if let Some(kind) = output.slate() {
            if previous != Some(output)
                && let Some(camera) = &pw
            {
                pw_error = camera.push_slate(kind).err();
            }
            if previous != Some(output) || Instant::now() >= refresh {
                if let Some(m) = &mut mirror {
                    mirror_result = Some(m.camera.write_frame(m.slates.get(kind)));
                }
                refresh = Instant::now() + Duration::from_millis(200);
            }
        } else if output == OutputState::Live
            && let Some((generation, data)) = live
            && generation == current_generation
        {
            if let Some(camera) = &pw {
                pw_error = camera.push_nv12_frame(data, monotonic_ns()).err();
                submitted = pw_error.is_none();
            }
            if let Some(m) = &mut mirror {
                // Privacy or reconfiguration may have invalidated the frame
                // while PipeWire was accepting it.
                let current = shared.state().fsm.generation() == generation;
                if current {
                    mirror_result = Some(m.camera.write_frame(data));
                }
            }
        }
        previous = Some(output);
        match mirror_result {
            Some(Ok(())) => submitted = true,
            Some(Err(V4l2Error::WouldBlock)) | None => {}
            Some(Err(err)) => {
                eprintln!("V4L2 mirror failed: {err}");
                mirror = None;
            }
        }
        if submitted && output == OutputState::Live && !published_to_obs {
            shared.state().stats.frames_published += 1;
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
