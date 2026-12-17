use std::{
    ffi::{c_int, c_void},
    fs::File,
    os::fd::AsRawFd,
    ptr::NonNull,
};

use frameline_frame::{AccessUnit, Colorimetry, MAX_ACCESS_UNIT_BYTES, VuiColorInfo};

use crate::Nv12;

unsafe extern "C" {
    fn gp_decoder_new(fd: c_int) -> *mut c_void;
    fn gp_decoder_free(ctx: *mut c_void);
    fn gp_decode(
        ctx: *mut c_void,
        input: *const u8,
        len: c_int,
        width: *mut c_int,
        height: *mut c_int,
        full: *mut c_int,
        matrix: *mut c_int,
        hardware: *mut c_int,
    ) -> *const u8;
}

pub(crate) struct Decoder {
    ctx: NonNull<c_void>,
    // The underlying VA display borrows this file until gp_decoder_free.
    _node: Option<File>,
    vui: Option<VuiColorInfo>,
}

// SAFETY: one owner, no concurrent access to the AVCodecContext.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: ctx was created by gp_decoder_new and is uniquely owned.
        unsafe { gp_decoder_free(self.ctx.as_ptr()) }
    }
}

impl Decoder {
    pub(crate) fn new(node: Option<&File>) -> Option<Self> {
        let node = node.and_then(|file| file.try_clone().ok());
        let fd = node.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        // SAFETY: node outlives the native decoder, -1 selects software.
        let ctx = NonNull::new(unsafe { gp_decoder_new(fd) })?;
        Some(Self {
            ctx,
            _node: node,
            vui: None,
        })
    }

    pub(crate) fn decode(&mut self, au: &AccessUnit) -> Option<(Nv12<'_>, bool)> {
        if au.corrupt || au.data.is_empty() || au.data.len() > MAX_ACCESS_UNIT_BYTES {
            return None;
        }
        if au.has_sps || au.vui.is_some() {
            self.vui = au.vui;
        }
        let (mut w, mut h, mut full, mut matrix, mut hw) = (0, 0, 0, 0, 0);
        // SAFETY: the shim copies the bounded input and fills all out-parameters.
        let pixels = unsafe {
            gp_decode(
                self.ctx.as_ptr(),
                au.data.as_ptr(),
                au.data.len() as c_int,
                &mut w,
                &mut h,
                &mut full,
                &mut matrix,
                &mut hw,
            )
        };
        if pixels.is_null() {
            return None;
        }
        let color = Colorimetry::from_vui(self.vui.unwrap_or(VuiColorInfo {
            video_full_range_flag: full != 0,
            matrix_coefficients: matrix.try_into().ok(),
            colour_primaries: None,
            transfer_characteristics: None,
        }));
        // SAFETY: gp_decode packs exactly w*h*3/2 bytes in decoder-owned storage.
        // The mutable borrow prevents reentry and destruction while this is live.
        let data = unsafe { std::slice::from_raw_parts(pixels, (w * h * 3 / 2) as usize) };
        Some((
            Nv12 {
                width: w as u32,
                height: h as u32,
                color,
                data,
            },
            hw != 0,
        ))
    }
}
