use std::{
    ffi::{c_int, c_void},
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
    ptr::NonNull,
    sync::Arc,
};

use crate::DmaBuf;

use crate::{Nv12, grade::Params};

const SLOTS: usize = 8;
const SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/grade.spv"));

unsafe extern "C" {
    fn gp_vk_new(fd: c_int, width: u32, height: u32, code: *const u32, len: usize) -> *mut c_void;
    fn gp_vk_free(ctx: *mut c_void);
    fn gp_vk_export(ctx: *mut c_void, slot: u32) -> c_int;
    fn gp_vk_run(
        ctx: *mut c_void,
        slot: u32,
        params: *const Params,
        input: *const u8,
        nv12: *mut u8,
        readback: *mut u8,
    ) -> c_int;
}

pub(crate) struct VulkanGrader {
    ctx: NonNull<c_void>,
    size: (u32, u32),
    slots: Vec<Arc<OwnedFd>>,
    next: usize,
    nv12_pool: Vec<Vec<u8>>,
}

// SAFETY: the context owns the queue and command pool, accessed only via &mut self.
unsafe impl Send for VulkanGrader {}

impl Drop for VulkanGrader {
    fn drop(&mut self) {
        // SAFETY: owned context, each submission completes before run returns.
        unsafe { gp_vk_free(self.ctx.as_ptr()) }
    }
}

impl VulkanGrader {
    pub(crate) fn new(node: BorrowedFd<'_>, src: Nv12<'_>) -> Option<Self> {
        Self::init(node.as_raw_fd(), src)
    }

    fn init(fd: RawFd, src: Nv12<'_>) -> Option<Self> {
        if !src.valid() {
            return None;
        }
        // Vulkan requires four-byte alignment for SPIR-V.
        let code: Vec<u32> = SPIRV
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        // SAFETY: the shim consumes the aligned shader words during creation.
        let ctx = NonNull::new(unsafe {
            gp_vk_new(fd, src.width, src.height, code.as_ptr(), code.len() * 4)
        })?;
        let mut grader = Self {
            ctx,
            size: (src.width, src.height),
            slots: Vec::with_capacity(SLOTS),
            next: 0,
            nv12_pool: Vec::with_capacity(SLOTS),
        };
        if fd >= 0 {
            for i in 0..SLOTS {
                // SAFETY: valid slot, successful export transfers a fresh descriptor.
                let fd = unsafe { gp_vk_export(ctx.as_ptr(), i as u32) };
                if fd < 0 {
                    return None;
                }
                grader
                    .slots
                    .push(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }));
            }
        }
        Some(grader)
    }

    pub(crate) fn matches(&self, src: Nv12<'_>) -> bool {
        self.size == (src.width, src.height)
    }

    pub(crate) fn recycle_nv12(&mut self, buffer: Vec<u8>) {
        let (w, h) = self.size;
        if self.nv12_pool.len() < SLOTS && buffer.len() == w as usize * h as usize * 3 / 2 {
            self.nv12_pool.push(buffer);
        }
    }

    fn dispatch(
        &mut self,
        src: Nv12<'_>,
        p: &Params,
        slot: usize,
        readback: Option<&mut [u8]>,
    ) -> Option<Vec<u8>> {
        let n = src.width as usize * src.height as usize;
        if !self.matches(src) || !src.valid() || readback.as_ref().is_some_and(|b| b.len() != n * 4)
        {
            return None;
        }
        let mut nv12 = self
            .nv12_pool
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(src.data.len()));
        // SAFETY: source and destinations match the configured dimensions. No
        // pointers are retained. Params is the fixed-size push constant block.
        let ok = unsafe {
            gp_vk_run(
                self.ctx.as_ptr(),
                slot as u32,
                p,
                src.data.as_ptr(),
                nv12.as_mut_ptr(),
                readback.map_or(std::ptr::null_mut(), |b| b.as_mut_ptr()),
            )
        };
        if ok == 0 {
            return None;
        }
        // SAFETY: a successful dispatch copies the complete NV12 plane pair
        // into the matching recycled buffer or newly reserved capacity.
        unsafe { nv12.set_len(src.data.len()) };
        Some(nv12)
    }

    /// Pool exhaustion is transient. A dispatch error disables this context.
    pub(crate) fn grade(
        &mut self,
        src: Nv12<'_>,
        p: &Params,
    ) -> Result<Option<(Vec<u8>, DmaBuf)>, ()> {
        let Some(slot) = (0..SLOTS)
            .map(|i| (self.next + i) % SLOTS)
            .find(|&i| Arc::strong_count(&self.slots[i]) == 1)
        else {
            return Ok(None);
        };
        let nv12 = self.dispatch(src, p, slot, None).ok_or(())?;
        self.next = (slot + 1) % SLOTS;
        Ok(Some((
            nv12,
            DmaBuf {
                fd: self.slots[slot].clone(),
                width: src.width,
                height: src.height,
            },
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CpuGrader;
    use frameline_frame::{Colorimetry, GradeParams};

    #[test]
    fn reset_gpu_pool_retires_slots_without_closing_outstanding_leases() {
        let src = Nv12 {
            width: 8,
            height: 8,
            color: Colorimetry::bt709_full(),
            data: &[128; 96],
        };
        let Some(mut gpu) = VulkanGrader::init(-1, src) else {
            eprintln!("Vulkan 1.2 compute unavailable, pool retirement skipped");
            return;
        };
        // Host readback creates no export FDs. Stand in for a leased slot.
        let lease = Arc::new(OwnedFd::from(std::fs::File::open("Cargo.toml").unwrap()));
        gpu.slots.push(lease.clone());
        let mut pipeline = crate::MediaPipeline::cpu();
        pipeline.vulkan = Some(gpu);
        pipeline.reset_gpu_pool();
        assert!(pipeline.vulkan.is_none());
        assert_eq!(Arc::strong_count(&lease), 1);
        assert!(lease.try_clone().is_ok());
    }

    #[test]
    fn vulkan_cpu_parity() {
        // Host-visible test output exercises the same pipeline on software ICDs.
        let data: Vec<_> = (0..18 * 12 * 3 / 2)
            .map(|i| (i * 53 + i / 13) as u8)
            .collect();
        let mut src = Nv12 {
            width: 18,
            height: 12,
            color: Colorimetry::bt709_full(),
            data: &data,
        };
        let Some(mut gpu) = VulkanGrader::init(-1, src) else {
            eprintln!("Vulkan 1.2 compute unavailable, parity skipped");
            return;
        };
        let mut cpu = CpuGrader::default();
        let mut recycled = None;
        for (slot, (rotation, color)) in [
            (0, Colorimetry::bt709_full()),
            (90, Colorimetry::jpeg_bt601_full()),
            (180, Colorimetry::bt709_limited()),
            (270, Colorimetry::bt709_full()),
        ]
        .into_iter()
        .enumerate()
        {
            src.color = color;
            let params = GradeParams {
                rotate_deg: rotation,
                cas: rotation as f32 / 270.,
                mirror: rotation != 0,
                zoom: 1.3,
                pan_x: 0.4,
                pan_y: -0.6,
                exposure_ev: 0.25,
                contrast: 0.85,
                saturation: 1.2,
                preserve_full_range_yuv: rotation == 270,
                ..Default::default()
            };
            let p = Params::new(src, &params).unwrap();
            let reference = cpu.grade(src, &params).unwrap();
            let mut bgrx = vec![0; reference.bgrx.len()];
            let nv12 = gpu.dispatch(src, &p, slot, Some(&mut bgrx)).unwrap();
            if let Some(ptr) = recycled {
                assert_eq!(nv12.as_ptr(), ptr);
            }
            for (a, b) in [(&bgrx, reference.bgrx), (&nv12, reference.nv12)] {
                for (i, (a, b)) in a.iter().zip(b).enumerate() {
                    assert!(
                        a.abs_diff(b) <= 1,
                        "rotation {rotation}, byte {i}: {a} vs {b}"
                    );
                }
            }
            recycled = Some(nv12.as_ptr());
            gpu.recycle_nv12(nv12);
        }
    }
}
