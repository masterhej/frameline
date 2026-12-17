use crate::bits::{remove_emulation_prevention, BitReader};

/// One NAL inside an Annex-B access unit. `header` indexes the NAL header byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NalSpan {
    pub nal_type: u8,
    pub header: usize,
    pub end: usize,
    pub start_code_len: usize,
}

/// Flags derived from one Annex-B access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnexBScan {
    pub is_idr: bool,
    pub has_sps: bool,
    pub has_pps: bool,
    pub has_b_slice: bool,
    pub nals: Vec<NalSpan>,
}

/// Scan Annex-B start codes (`00 00 01` and `00 00 00 01`).
///
/// IDR is NAL type 5. A B slice is `slice_type` 1 or 6 in a coded slice NAL
/// (types 1 and 5).
pub fn scan_annex_b_au(data: &[u8]) -> AnnexBScan {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, 3));
            i += 3;
            continue;
        }
        if i + 4 <= data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1
        {
            starts.push((i, 4));
            i += 4;
            continue;
        }
        i += 1;
    }

    let mut nals = Vec::with_capacity(starts.len());
    let mut is_idr = false;
    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_b_slice = false;
    for (idx, &(pos, sc_len)) in starts.iter().enumerate() {
        let header = pos + sc_len;
        if header >= data.len() {
            continue;
        }
        let end = starts.get(idx + 1).map(|(p, _)| *p).unwrap_or(data.len());
        if end < header {
            continue;
        }
        let nal_type = data[header] & 0x1F;
        if nal_type == 5 {
            is_idr = true;
        } else if nal_type == 7 {
            has_sps = true;
        } else if nal_type == 8 {
            has_pps = true;
        }
        if (nal_type == 1 || nal_type == 5) && slice_is_b(&data[header..end]) {
            has_b_slice = true;
        }
        nals.push(NalSpan {
            nal_type,
            header,
            end,
            start_code_len: sc_len,
        });
    }

    AnnexBScan {
        is_idr,
        has_sps,
        has_pps,
        has_b_slice,
        nals,
    }
}

fn slice_is_b(nal: &[u8]) -> bool {
    if nal.len() < 2 {
        return false;
    }
    // `first_mb_in_slice` and `slice_type` sit at the front of the slice header.
    // Strip emulation prevention only on that prefix so a large slice is not copied.
    let prefix = nal.len().saturating_sub(1).min(32);
    let rbsp = remove_emulation_prevention(&nal[1..1 + prefix]);
    let mut reader = BitReader::new(&rbsp);
    let Ok(_) = reader.ue() else {
        return false;
    };
    let Ok(slice_type) = reader.ue() else {
        return false;
    };
    slice_type == 1 || slice_type == 6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_idr_sps_pps_and_b_slice() {
        // B slice: first_mb_in_slice = 0 (`1`), slice_type = 1 (`010`) → 0xA0.
        let mut data = vec![0, 0, 0, 1, 0x67, 0x42];
        data.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE]);
        data.extend_from_slice(&[0, 0, 1, 0x41, 0xA0]);
        let scan = scan_annex_b_au(&data);
        assert!(scan.has_sps && scan.has_pps);
        assert!(!scan.is_idr);
        assert!(scan.has_b_slice);
        assert_eq!(scan.nals.len(), 3);
        assert!(scan.nals.iter().all(|n| n.nal_type != 0));

        let idr = [0u8, 0, 0, 1, 0x65, 0xB8, 0x00];
        let scan = scan_annex_b_au(&idr);
        assert!(scan.is_idr);
        assert!(!scan.has_b_slice);
    }
}
