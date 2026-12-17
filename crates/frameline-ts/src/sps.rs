use frameline_frame::VuiColorInfo;

use crate::bits::{remove_emulation_prevention, BitReader};
use crate::error::Error;

/// Parsed H.264 sequence parameter set (ISO/IEC 14496-10 7.3.2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpsInfo {
    pub profile_idc: u8,
    pub constraint_flags: u8,
    pub level_idc: u8,
    pub chroma_format_idc: u8,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
    pub width: u32,
    pub height: u32,
    pub video_full_range_flag: bool,
    pub colour_primaries: Option<u8>,
    pub transfer_characteristics: Option<u8>,
    pub matrix_coefficients: Option<u8>,
    pub num_units_in_tick: Option<u32>,
    pub time_scale: Option<u32>,
    pub fixed_frame_rate_flag: bool,
    pub max_num_reorder_frames: Option<u32>,
}

impl SpsInfo {
    /// `High@L4.2` style label. Level is `level_idc / 10` . `level_idc % 10`.
    pub fn profile_level(&self) -> String {
        let name = match self.profile_idc {
            66 => "Baseline",
            77 => "Main",
            88 => "Extended",
            100 => "High",
            110 => "High10",
            122 => "High422",
            244 => "High444",
            other => return format!("Profile{other}@L{}.{}", self.level_idc / 10, self.level_idc % 10),
        };
        format!("{name}@L{}.{}", self.level_idc / 10, self.level_idc % 10)
    }

    pub fn color(&self) -> VuiColorInfo {
        VuiColorInfo {
            video_full_range_flag: self.video_full_range_flag,
            colour_primaries: self.colour_primaries,
            transfer_characteristics: self.transfer_characteristics,
            matrix_coefficients: self.matrix_coefficients,
        }
    }
}

fn strip_start_code(data: &[u8]) -> &[u8] {
    if data.len() >= 4 && data[0] == 0 && data[1] == 0 && data[2] == 0 && data[3] == 1 {
        &data[4..]
    } else if data.len() >= 3 && data[0] == 0 && data[1] == 0 && data[2] == 1 {
        &data[3..]
    } else {
        data
    }
}

fn profile_has_chroma_format(profile_idc: u8) -> bool {
    matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    )
}

fn scaling_list(reader: &mut BitReader<'_>, size: usize) -> Result<(), Error> {
    let mut last_scale = 8i64;
    let mut next_scale = 8i64;
    for _ in 0..size {
        if next_scale != 0 {
            let delta = i64::from(reader.se()?);
            if !(-128..=127).contains(&delta) {
                return Err(Error::BadSps("scaling list delta"));
            }
            next_scale = (last_scale + delta).rem_euclid(256);
        }
        last_scale = if next_scale == 0 { last_scale } else { next_scale };
    }
    Ok(())
}

/// Parse an SPS NAL (optional Annex-B start code, header byte included).
pub fn parse_sps(nal: &[u8]) -> Result<SpsInfo, Error> {
    let nal = strip_start_code(nal);
    if nal.is_empty() || nal[0] & 0x1F != 7 {
        return Err(Error::BadSps("not an SPS NAL"));
    }
    let rbsp = remove_emulation_prevention(&nal[1..]);
    if rbsp.len() < 4 {
        return Err(Error::BadSps("short SPS"));
    }
    let profile_idc = rbsp[0];
    let constraint_flags = rbsp[1];
    let level_idc = rbsp[2];
    let mut reader = BitReader::new(&rbsp[3..]);

    let _sps_id = reader.ue()?;
    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = false;
    let mut bit_depth_luma = 8u8;
    let mut bit_depth_chroma = 8u8;
    if profile_has_chroma_format(profile_idc) {
        chroma_format_idc = reader.ue()?;
        if chroma_format_idc > 3 {
            return Err(Error::BadSps("chroma_format"));
        }
        if chroma_format_idc == 3 {
            separate_colour_plane = reader.read_bit()? == 1;
        }
        bit_depth_luma = bit_depth_from_minus8(reader.ue()?)?;
        bit_depth_chroma = bit_depth_from_minus8(reader.ue()?)?;
        let _qpprime = reader.read_bit()?;
        if reader.read_bit()? == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if reader.read_bit()? == 1 {
                    if i < 6 {
                        scaling_list(&mut reader, 16)?;
                    } else {
                        scaling_list(&mut reader, 64)?;
                    }
                }
            }
        }
    }

    let _log2_max_frame_num_minus4 = reader.ue()?;
    let pic_order_cnt_type = reader.ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_pic_order_cnt_lsb_minus4 = reader.ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero = reader.read_bit()?;
        let _offset_non_ref = reader.se()?;
        let _offset_top_bottom = reader.se()?;
        let cycle = reader.ue()?;
        for _ in 0..cycle {
            let _offset = reader.se()?;
        }
    } else if pic_order_cnt_type != 2 {
        return Err(Error::BadSps("pic_order_cnt_type"));
    }

    let _max_num_ref_frames = reader.ue()?;
    let _gaps = reader.read_bit()?;
    let pic_width_in_mbs_minus1 = reader.ue()?;
    let pic_height_in_map_units_minus1 = reader.ue()?;
    let frame_mbs_only = reader.read_bit()?;
    if frame_mbs_only == 0 {
        let _mb_adaptive = reader.read_bit()?;
    }
    let _direct_8x8 = reader.read_bit()?;

    let chroma_array_type = if separate_colour_plane {
        0
    } else {
        chroma_format_idc
    };
    let (sub_w, sub_h) = match chroma_array_type {
        1 => (2u32, 2u32),
        2 => (2, 1),
        3 => (1, 1),
        _ => (1, 1),
    };
    let crop_unit_x = sub_w;
    let crop_unit_y = if chroma_array_type == 0 {
        2 - u32::from(frame_mbs_only)
    } else {
        sub_h * (2 - u32::from(frame_mbs_only))
    };

    let mut width = pic_width_in_mbs_minus1
        .saturating_add(1)
        .saturating_mul(16);
    let mut height = pic_height_in_map_units_minus1
        .saturating_add(1)
        .saturating_mul(2 - u32::from(frame_mbs_only))
        .saturating_mul(16);

    if reader.read_bit()? == 1 {
        let left = reader.ue()?;
        let right = reader.ue()?;
        let top = reader.ue()?;
        let bottom = reader.ue()?;
        let crop_x = left.saturating_add(right).saturating_mul(crop_unit_x);
        let crop_y = top.saturating_add(bottom).saturating_mul(crop_unit_y);
        if crop_x >= width || crop_y >= height {
            return Err(Error::BadSps("crop exceeds frame"));
        }
        width -= crop_x;
        height -= crop_y;
    }

    let mut info = SpsInfo {
        profile_idc,
        constraint_flags,
        level_idc,
        chroma_format_idc: u8::try_from(chroma_format_idc).map_err(|_| Error::BadSps("chroma_format"))?,
        bit_depth_luma,
        bit_depth_chroma,
        width,
        height,
        video_full_range_flag: false,
        colour_primaries: None,
        transfer_characteristics: None,
        matrix_coefficients: None,
        num_units_in_tick: None,
        time_scale: None,
        fixed_frame_rate_flag: false,
        max_num_reorder_frames: None,
    };

    if reader.read_bit()? == 1 {
        parse_vui_signal(&mut reader, &mut info)?;
        if parse_vui_rest(&mut reader, &mut info).is_err() {
            // Dimensions and VUI colour are already committed. Trailing HRD
            // bits are not required to describe the picture.
        }
    }
    Ok(info)
}

/// `bit_depth_*_minus8` is `0..=6` (ISO/IEC 14496-10), so the depth is `8..=14`.
fn bit_depth_from_minus8(minus8: u32) -> Result<u8, Error> {
    let depth = 8u32.checked_add(minus8).ok_or(Error::BadSps("bit_depth"))?;
    if !(8..=14).contains(&depth) {
        return Err(Error::BadSps("bit_depth"));
    }
    u8::try_from(depth).map_err(|_| Error::BadSps("bit_depth"))
}

fn parse_vui_signal(reader: &mut BitReader<'_>, info: &mut SpsInfo) -> Result<(), Error> {
    if reader.read_bit()? == 1 {
        let aspect = reader.read_bits(8)?;
        if aspect == 255 {
            let _sar_w = reader.read_bits(16)?;
            let _sar_h = reader.read_bits(16)?;
        }
    }
    if reader.read_bit()? == 1 {
        let _overscan = reader.read_bit()?;
    }
    if reader.read_bit()? == 1 {
        let _video_format = reader.read_bits(3)?;
        info.video_full_range_flag = reader.read_bit()? == 1;
        if reader.read_bit()? == 1 {
            info.colour_primaries = Some(reader.read_bits(8)? as u8);
            info.transfer_characteristics = Some(reader.read_bits(8)? as u8);
            info.matrix_coefficients = Some(reader.read_bits(8)? as u8);
        }
    }
    Ok(())
}

fn hrd_parameters(reader: &mut BitReader<'_>) -> Result<(), Error> {
    let cpb_cnt_minus1 = reader.ue()?;
    if cpb_cnt_minus1 > 31 {
        return Err(Error::BadSps("cpb_cnt"));
    }
    let _bit_rate_scale = reader.read_bits(4)?;
    let _cpb_size_scale = reader.read_bits(4)?;
    for _ in 0..=cpb_cnt_minus1 {
        let _bit_rate_value_minus1 = reader.ue()?;
        let _cpb_size_value_minus1 = reader.ue()?;
        let _cbr_flag = reader.read_bit()?;
    }
    let _initial = reader.read_bits(5)?;
    let _cpb_removal = reader.read_bits(5)?;
    let _dpb_output = reader.read_bits(5)?;
    let _time_offset = reader.read_bits(5)?;
    Ok(())
}

fn parse_vui_rest(reader: &mut BitReader<'_>, info: &mut SpsInfo) -> Result<(), Error> {
    if reader.read_bit()? == 1 {
        let _top = reader.ue()?;
        let _bottom = reader.ue()?;
    }
    if reader.read_bit()? == 1 {
        info.num_units_in_tick = Some(reader.read_bits(32)?);
        info.time_scale = Some(reader.read_bits(32)?);
        info.fixed_frame_rate_flag = reader.read_bit()? == 1;
    }
    let nal_hrd = reader.read_bit()? == 1;
    if nal_hrd {
        hrd_parameters(reader)?;
    }
    let vcl_hrd = reader.read_bit()? == 1;
    if vcl_hrd {
        hrd_parameters(reader)?;
    }
    if nal_hrd || vcl_hrd {
        let _low_delay = reader.read_bit()?;
    }
    let _pic_struct = reader.read_bit()?;
    if reader.read_bit()? == 1 {
        let _mv_over_pic = reader.read_bit()?;
        let _max_bytes = reader.ue()?;
        let _max_bits = reader.ue()?;
        let _mv_h = reader.ue()?;
        let _mv_v = reader.ue()?;
        info.max_num_reorder_frames = Some(reader.ue()?);
        let _max_dec_buffering = reader.ue()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) const HERO13_SPS: &[u8] = &[
    0x67, 0x64, 0x00, 0x2a, 0xac, 0xd2, 0x01, 0xe0, 0x08, 0x9f, 0x97, 0x01, 0x6e, 0x02, 0x02,
    0x02, 0x80, 0x00, 0x01, 0xf4, 0x00, 0x00, 0x75, 0x12, 0x30, 0x30, 0x00, 0x13, 0x12, 0xc0,
    0x00, 0x4c, 0x4b, 0x3e, 0xf7, 0x06, 0x06, 0x00, 0x02, 0x62, 0x58, 0x00, 0x09, 0x89, 0x67,
    0xde, 0xe0, 0x36, 0x82, 0x01, 0x0a, 0x80,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hero13_sps_is_1080p_high_42_full_range_bt709() {
        assert_eq!(HERO13_SPS.len(), 52);
        let sps = parse_sps(HERO13_SPS).expect("hero13 sps");
        assert_eq!(sps.width, 1920);
        assert_eq!(sps.height, 1080);
        assert_eq!(sps.profile_idc, 100);
        assert_eq!(sps.level_idc, 42);
        assert_eq!(sps.profile_level(), "High@L4.2");
        assert_eq!(sps.chroma_format_idc, 1);
        assert_eq!(sps.bit_depth_luma, 8);
        assert!(sps.video_full_range_flag);
        assert_eq!(sps.colour_primaries, Some(1));
        assert_eq!(sps.transfer_characteristics, Some(1));
        assert_eq!(sps.matrix_coefficients, Some(1));
        assert!(sps.color().video_full_range_flag);

        let mut with_start = vec![0, 0, 0, 1];
        with_start.extend_from_slice(HERO13_SPS);
        assert_eq!(parse_sps(&with_start).unwrap().width, 1920);
    }

    #[test]
    fn baseline_sps_without_vui() {
        // 16x16 Baseline@L3.0, no VUI. See bit layout in the SPS parser tests.
        let nal = [0x67, 0x42, 0x00, 0x1E, 0xFB, 0xC8];
        let sps = parse_sps(&nal).expect("baseline");
        assert_eq!(sps.profile_level(), "Baseline@L3.0");
        assert_eq!((sps.width, sps.height), (16, 16));
        assert!(!sps.video_full_range_flag);
        assert_eq!(sps.colour_primaries, None);
        assert_eq!(sps.transfer_characteristics, None);
        assert_eq!(sps.matrix_coefficients, None);
    }

    fn push_ue(bits: &mut Vec<bool>, code: u32) {
        let value = code + 1;
        let width = 32 - value.leading_zeros();
        for _ in 1..width {
            bits.push(false);
        }
        for shift in (0..width).rev() {
            bits.push(((value >> shift) & 1) != 0);
        }
    }

    fn push_se(bits: &mut Vec<bool>, value: i32) {
        let code = if value > 0 {
            (2 * value - 1) as u32
        } else {
            (-2i64 * i64::from(value)) as u32
        };
        push_ue(bits, code);
    }

    fn pack_bits(bits: &[bool]) -> Vec<u8> {
        let mut out = vec![0u8; bits.len().div_ceil(8)];
        for (i, bit) in bits.iter().enumerate() {
            if *bit {
                out[i / 8] |= 1 << (7 - (i % 8));
            }
        }
        out
    }

    fn scaling_list_bytes(first_delta: i32) -> Vec<u8> {
        let mut bits = Vec::new();
        push_se(&mut bits, first_delta);
        for _ in 1..16 {
            push_se(&mut bits, 0);
        }
        pack_bits(&bits)
    }

    #[test]
    fn scaling_list_accepts_signed_byte_bounds_with_wrapping() {
        for delta in [-128, 127] {
            let bytes = scaling_list_bytes(delta);
            let mut reader = BitReader::new(&bytes);
            scaling_list(&mut reader, 16).unwrap_or_else(|err| panic!("delta {delta}: {err}"));
        }
    }

    #[test]
    fn scaling_list_rejects_delta_outside_signed_byte_range() {
        for delta in [-129, 128, 4096] {
            let bytes = scaling_list_bytes(delta);
            let mut reader = BitReader::new(&bytes);
            assert!(
                matches!(scaling_list(&mut reader, 16), Err(Error::BadSps("scaling list delta"))),
                "delta {delta} must be rejected"
            );
        }
    }

}
