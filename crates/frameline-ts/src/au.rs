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
    last_pts_33: Option<u64>,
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
