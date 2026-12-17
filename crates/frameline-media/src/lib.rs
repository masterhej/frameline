//! Low-delay Annex-B H.264 decode and dual-output grading for Linux.
//! A pipeline belongs to one media worker. Each AU contains one frame in
//! display order (the webcam stream has no B frames).

mod decoder;
mod dmabuf_ipc;
pub mod gpu;
mod grade;
#[cfg(has_vulkan)]
mod vulkan_grade;

use std::{fs::File, io};

use decoder::Decoder;
use frameline_frame::{
    AccessUnit, Colorimetry, FrameMeta, GradeParams, GradedFrame, PixelFormat, monotonic_ns,
};
use grade::Params;
#[cfg(has_vulkan)]
use {std::os::fd::AsFd, vulkan_grade::VulkanGrader};

pub use dmabuf_ipc::DmaBuf;
pub use dmabuf_ipc::DmaBufBroadcaster;
pub use gpu::{Gpu, GpuSelector};
pub use grade::{CpuGrader, CpuOutput, Nv12};

#[derive(Debug)]
pub enum Bgrx {
    DmaBuf(DmaBuf),
    Cpu(Vec<u8>),
}

#[derive(Debug)]
pub struct GradedOutput {
    pub nv12: GradedFrame,
    /// Full-range BGRx with the same sequence and dimensions as nv12.
    pub bgrx: Bgrx,
    pub input_color: Colorimetry,
    pub vaapi: bool,
}

pub struct MediaPipeline {
    node: Option<File>,
    decoder: Option<Decoder>,
    generation: Option<u64>,
    #[cfg(has_vulkan)]
    vulkan: Option<VulkanGrader>,
    #[cfg(has_vulkan)]
    try_vulkan: bool,
    cpu: CpuGrader,
}

impl MediaPipeline {
    /// Missing or inaccessible hardware selects software. Invalid explicit
    /// render node overrides are reported to the caller.
    pub fn new(selector: GpuSelector) -> io::Result<Self> {
        let opened = selector.select().and_then(|gpu| {
            gpu.map(|g| File::options().read(true).write(true).open(g.render_node))
                .transpose()
        });
        let node = match opened {
            Err(_) if selector.drm_device.is_none() => None,
            result => result?,
        };
        Ok(Self {
            #[cfg(has_vulkan)]
            try_vulkan: node.is_some(),
            node,
            ..Self::cpu()
        })
    }

    pub fn cpu() -> Self {
        Self {
            node: None,
            decoder: None,
            generation: None,
            #[cfg(has_vulkan)]
            vulkan: None,
            #[cfg(has_vulkan)]
            try_vulkan: false,
            cpu: CpuGrader::default(),
        }
    }

    /// Returns None for invalid input, decode errors or a decoder waiting for an IDR.
    pub fn decode_and_grade(
        &mut self,
        au: &AccessUnit,
        params: &GradeParams,
    ) -> Option<GradedOutput> {
        if self.generation != Some(au.generation) {
            // Release the previous VA display before opening the same device again.
            self.decoder = None;
            self.decoder = Decoder::new(self.node.as_ref());
            self.generation = self.decoder.as_ref().map(|_| au.generation);
        }
        let (src, vaapi) = self.decoder.as_mut()?.decode(au)?;
        let p = Params::new(src, params)?;
        #[cfg(has_vulkan)]
        if self.try_vulkan && self.vulkan.as_ref().is_none_or(|vk| !vk.matches(src)) {
            // Release the old surface pool before allocating at the new size.
            self.vulkan = None;
            self.vulkan = self
                .node
                .as_ref()
                .and_then(|node| VulkanGrader::new(node.as_fd(), src));
            self.try_vulkan = self.vulkan.is_some();
        }
        #[cfg(not(has_vulkan))]
        let hardware = None;
        #[cfg(has_vulkan)]
        let hardware = match self.vulkan.as_mut().map(|vk| vk.grade(src, &p)) {
            Some(Ok(frame)) => frame,
            Some(Err(())) => {
                self.vulkan = None;
                self.try_vulkan = false;
                None
            }
            None => None,
        };
        let (data, bgrx) = match hardware {
            Some((nv12, lease)) => (nv12, Bgrx::DmaBuf(lease)),
            None => {
                let out = self.cpu.run(src, &p);
                (out.nv12, Bgrx::Cpu(out.bgrx))
            }
        };
        let meta = FrameMeta {
            generation: au.generation,
            seq: au.seq,
            pts_90k: au.pts_90k,
            rx_ns: au.rx_ns,
            ready_ns: monotonic_ns(),
            width: src.width,
            height: src.height,
            format: PixelFormat::Nv12,
            color: if params.preserve_full_range_yuv {
                Colorimetry::bt709_full()
            } else {
                Colorimetry::bt709_limited()
            },
        };
        Some(GradedOutput {
            nv12: GradedFrame { meta, data },
            bgrx,
            input_color: src.color,
            vaapi,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn black_idr() -> AccessUnit {
        // Annex-B High Profile SPS + PPS + IDR, limited black. The 64x64
        // frame meets the AMD VA-API minimum. black_p is the next x264 frame.
        AccessUnit {
            generation: 7,
            seq: 19,
            pts_90k: Some(3003),
            rx_ns: 1,
            is_idr: true,
            has_sps: true,
            has_pps: true,
            has_b_slice: false,
            corrupt: false,
            vui: None,
            data: vec![
                0, 0, 0, 1, 0x67, 0x64, 0, 0x0a, 0xac, 0xb4, 0x21, 0x36, 2, 0x20, 0, 0, 3, 0, 0x20,
                0, 0, 6, 0x51, 0xe2, 0x44, 0xd4, 0, 0, 0, 1, 0x68, 0xef, 0x0f, 0x2c, 0x8b, 0, 0, 1,
                0x65, 0x88, 0x84, 4, 0xbf, 0xfe, 0xf7, 0xad, 0xdf, 0x81, 0x4d, 0xc3, 0x2b, 0x35,
                0x6b, 0xba, 0x57, 0x38, 0xb4, 0x95, 0xad, 0xe4, 3, 0x93, 0x2d, 0xb0, 0x44, 0xd4,
                0x56, 0x9e, 0x2e, 0xf7,
            ],
        }
    }

    fn black_p() -> AccessUnit {
        AccessUnit {
            seq: 20,
            is_idr: false,
            has_sps: false,
            has_pps: false,
            data: vec![
                0, 0, 0, 1, 0x41, 0x9a, 0x26, 0x20, 0xbf, 0xff, 0xfe, 0xda, 0xa6, 0xa3, 0x40,
            ],
            ..black_idr()
        }
    }

    #[test]
    fn pre_idr_and_invalid_packets_do_not_disable_decode() {
        let params = GradeParams::default();
        let mut pipeline = MediaPipeline::new(GpuSelector::default()).unwrap();
        let idr = black_idr();
        let vaapi = pipeline.decode_and_grade(&idr, &params).unwrap().vaapi;
        eprintln!("64x64 reference IDR decoded with VA-API = {vaapi}");
        let mut next = black_p();
        next.generation += 1;
        assert!(pipeline.decode_and_grade(&next, &params).is_none());
        let mut recovered = idr;
        recovered.generation = next.generation;
        let out = pipeline.decode_and_grade(&recovered, &params).unwrap();
        assert_eq!(out.vaapi, vaapi, "pre-IDR packet changed the backend");

        // A header-only slice must leave both the backend and the live IDR
        // reference intact. The valid P frame carries no replacement SPS/PPS.
        let mut truncated = next.clone();
        truncated.data.truncate(5);
        assert!(pipeline.decode_and_grade(&truncated, &params).is_none());
        let out = pipeline.decode_and_grade(&next, &params).unwrap();
        assert_eq!(out.vaapi, vaapi, "truncated packet changed the backend");
    }

    #[test]
    fn corrupt_au_is_ignored_and_generation_resets_references_and_vui() {
        let params = GradeParams::default();
        let mut pipeline = MediaPipeline::cpu();
        let mut idr = black_idr();
        idr.vui = Some(Default::default());
        let mut corrupt = black_idr();
        corrupt.corrupt = true;
        let mut p = black_p();
        pipeline.decode_and_grade(&idr, &params).unwrap();
        assert!(pipeline.decode_and_grade(&corrupt, &params).is_none());
        let out = pipeline.decode_and_grade(&p, &params).unwrap();
        assert_eq!(out.input_color, Colorimetry::bt709_full());

        p.generation += 1;
        assert!(pipeline.decode_and_grade(&p, &params).is_none());
        let mut fresh = black_idr();
        fresh.generation = p.generation;
        let out = pipeline.decode_and_grade(&fresh, &params).unwrap();
        assert_eq!(out.nv12.meta.generation, fresh.generation);
        assert_eq!(out.input_color, Colorimetry::bt709_limited());
    }

    #[test]
    fn explicit_render_node_errors_are_propagated() {
        let missing = GpuSelector {
            drm_device: Some("unknown-render-node".into()),
        };
        assert!(MediaPipeline::new(missing).is_err());
        // Sysfs can expose a GPU when its device node is inaccessible.
        for gpu in GpuSelector::enumerate().unwrap_or_default() {
            if let Err(error) = File::options()
                .read(true)
                .write(true)
                .open(&gpu.render_node)
            {
                let selector = GpuSelector {
                    drm_device: Some(gpu.render_node),
                };
                assert_eq!(
                    MediaPipeline::new(selector).err().unwrap().kind(),
                    error.kind()
                );
            }
        }
    }

    #[test]
    fn decode_black_idr() {
        let au = black_idr();
        let mut pipeline = MediaPipeline::cpu();
        let out = pipeline
            .decode_and_grade(&au, &GradeParams::default())
            .unwrap();
        assert!(!out.vaapi);
        assert_eq!((out.nv12.meta.width, out.nv12.meta.height), (64, 64));
        assert_eq!(out.nv12.meta.seq, au.seq);
        let (y, uv) = out.nv12.data.split_at(64 * 64);
        assert_eq!(y, &[16; 64 * 64]);
        assert_eq!(uv, &[128; 64 * 32]);
        let Bgrx::Cpu(rgb) = out.bgrx else { panic!() };
        assert!(rgb.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 0, 255]));
    }
}
