use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorRange {
    Limited,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMatrix {
    Bt709,
    Bt601,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorPrimaries {
    Bt709,
    Bt601,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorTransfer {
    Bt709,
    Srgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Colorimetry {
    pub range: ColorRange,
    pub matrix: ColorMatrix,
    pub primaries: ColorPrimaries,
    pub transfer: ColorTransfer,
}

impl Colorimetry {
    pub const fn bt709_limited() -> Self {
        Self {
            range: ColorRange::Limited,
            matrix: ColorMatrix::Bt709,
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
        }
    }

    pub const fn bt709_full() -> Self {
        Self {
            range: ColorRange::Full,
            matrix: ColorMatrix::Bt709,
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
        }
    }

    pub const fn jpeg_bt601_full() -> Self {
        Self {
            range: ColorRange::Full,
            matrix: ColorMatrix::Bt601,
            primaries: ColorPrimaries::Bt601,
            transfer: ColorTransfer::Bt709,
        }
    }

    /// Resolve concrete input colorimetry from parsed H.264 SPS VUI metadata.
    ///
    /// - Explicit BT.709 matrix (`matrix_coefficients == 1`) with `video_full_range_flag == true`
    ///   (live-verified HERO13 Black default) resolves to `bt709_full()`.
    /// - Full-range with unspecified matrix (`2` or `None`, i.e. legacy `yuvj420p`) resolves to
    ///   `jpeg_bt601_full()`.
    /// - Explicit BT.601 matrices (`5` or `6`) resolve to BT.601 with the declared range.
    /// - Everything else defaults safely to BT.709 with the declared range.
    pub const fn from_vui(vui: VuiColorInfo) -> Self {
        let range = if vui.video_full_range_flag {
            ColorRange::Full
        } else {
            ColorRange::Limited
        };

        let (matrix, primaries) = match vui.matrix_coefficients {
            Some(1) => (ColorMatrix::Bt709, ColorPrimaries::Bt709),
            Some(5) | Some(6) => (ColorMatrix::Bt601, ColorPrimaries::Bt601),
            None | Some(2) if vui.video_full_range_flag => {
                (ColorMatrix::Bt601, ColorPrimaries::Bt601)
            }
            _ => (ColorMatrix::Bt709, ColorPrimaries::Bt709),
        };

        let transfer = match vui.transfer_characteristics {
            Some(13) => ColorTransfer::Srgb,
            _ => ColorTransfer::Bt709,
        };

        Self {
            range,
            matrix,
            primaries,
            transfer,
        }
    }
}

/// Raw H.264 SPS VUI color signaling fields (ISO/IEC 14496-10 Annex E).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VuiColorInfo {
    pub video_full_range_flag: bool,
    pub colour_primaries: Option<u8>,
    pub transfer_characteristics: Option<u8>,
    pub matrix_coefficients: Option<u8>,
}

impl Default for VuiColorInfo {
    fn default() -> Self {
        Self {
            video_full_range_flag: true,
            colour_primaries: Some(1),
            transfer_characteristics: Some(1),
            matrix_coefficients: Some(1),
        }
    }
}
