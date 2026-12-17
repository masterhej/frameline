use frameline_frame::{monotonic_ns, AccessUnit, MAX_ACCESS_UNIT_BYTES};

use crate::annexb::scan_annex_b_au;
use crate::pts::unwrap_pts_33;
use crate::sps::{parse_sps, SpsInfo};

#[derive(Debug)]
pub(crate) struct AuAssembler {
    pub generation: u64,
    seq: u64,
    pub cached_sps: Option<Vec<u8>>,
    pub cached_pps: Option<Vec<u8>>,
    pub sps_info: Option<SpsInfo>,
    pub(crate) last_pts_33: Option<u64>,
}

impl AuAssembler {
    pub(crate) fn new() -> Self {
        Self {
            generation: 0,
            seq: 0,
            cached_sps: None,
            cached_pps: None,
            sps_info: None,
            last_pts_33: None,
        }
    }

    pub(crate) fn build(
        &mut self,
        mut data: Vec<u8>,
        pts: Option<u64>,
        pts_is_33: bool,
        mut corrupt: bool,
    ) -> AccessUnit {
        if data.len() > MAX_ACCESS_UNIT_BYTES {
            data.truncate(MAX_ACCESS_UNIT_BYTES);
            corrupt = true;
        }
        let scan = scan_annex_b_au(&data);
        let mut scanned_vui = None;
        if !corrupt {
            for nal in &scan.nals {
                let bytes = &data[nal.header..nal.end];
                match nal.nal_type {
                    7 => {
                        self.cached_sps = Some(bytes.to_vec());
                        if let Ok(info) = parse_sps(bytes) {
                            scanned_vui = Some(info.color());
                            self.sps_info = Some(info);
                        }
                    }
                    8 => self.cached_pps = Some(bytes.to_vec()),
                    _ => {}
                }
            }
        }
        let pts_90k = pts.map(|raw| {
            if pts_is_33 {
                let unwrapped = unwrap_pts_33(self.last_pts_33, raw);
                self.last_pts_33 = Some(unwrapped);
                unwrapped
            } else {
                raw
            }
        });
        let vui = scanned_vui.or_else(|| self.sps_info.as_ref().map(SpsInfo::color));
        let seq = self.seq;
        self.seq = self.seq.saturating_add(1);
        AccessUnit {
            generation: self.generation,
            seq,
            pts_90k,
            rx_ns: monotonic_ns(),
            is_idr: scan.is_idr,
            has_sps: scan.has_sps,
            has_pps: scan.has_pps,
            has_b_slice: scan.has_b_slice,
            corrupt,
            vui,
            data,
        }
    }
}

impl Default for AuAssembler {
    fn default() -> Self {
        Self::new()
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::sps::HERO13_SPS;

    fn annex_b(nals: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
        out
    }

    #[test]
    fn corrupt_access_unit_does_not_replace_cached_parameter_sets() {
        let mut assembler = AuAssembler::new();
        let good_pps = [0x68, 0xEE, 0x3C, 0x80];
        let good = annex_b(&[HERO13_SPS, &good_pps]);
        let au = assembler.build(good, None, false, false);
        assert!(au.has_sps && au.has_pps);
        assert_eq!(assembler.cached_sps.as_deref(), Some(HERO13_SPS));
        assert_eq!(assembler.cached_pps.as_deref(), Some(&good_pps[..]));
        assert_eq!(assembler.sps_info.as_ref().unwrap().width, 1920);

        let replacement_sps = [0x67, 0x42, 0x00, 0x1E, 0xFB, 0xC8];
        let replacement_pps = [0x68, 0xCE, 0x06, 0xE2];
        let corrupt = assembler.build(
            annex_b(&[&replacement_sps, &replacement_pps]),
            None,
            false,
            true,
        );
        assert!(corrupt.has_sps && corrupt.has_pps);
        assert_eq!(assembler.cached_sps.as_deref(), Some(HERO13_SPS));
        assert_eq!(assembler.cached_pps.as_deref(), Some(&good_pps[..]));
        let info = assembler.sps_info.as_ref().unwrap();
        assert_eq!((info.width, info.height), (1920, 1080));
        assert!(corrupt.vui.unwrap().video_full_range_flag);
    }

    #[test]
    fn corrupt_access_unit_does_not_initialize_parameter_set_state() {
        let mut assembler = AuAssembler::new();
        let pps = [0x68, 0xEE, 0x3C, 0x80];
        let au = assembler.build(annex_b(&[HERO13_SPS, &pps]), None, false, true);
        assert!(au.has_sps && au.has_pps);
        assert!(assembler.cached_sps.is_none());
        assert!(assembler.cached_pps.is_none());
        assert!(assembler.sps_info.is_none());
        assert!(au.vui.is_none());
    }
}
