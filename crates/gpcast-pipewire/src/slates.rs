use super::{SlateKind, VIDEO};

const WIDTH: usize = VIDEO.width as usize;
const HEIGHT: usize = VIDEO.height as usize;
const Y_SIZE: usize = WIDTH * HEIGHT;
const SCALE: usize = 6;
const CELL: usize = 8 * SCALE;
const TOP: usize = HEIGHT / 2 - CELL / 2;
const BAR: usize = TOP + CELL + 24;

/// Immutable packed NV12 frames, also usable by other output sinks.
pub struct Slates {
    disconnected: Box<[u8]>,
    waking: Box<[u8]>,
    privacy: Box<[u8]>,
    thermal: Box<[u8]>,
    fault: Box<[u8]>,
}

impl Default for Slates {
    fn default() -> Self {
        Self {
            disconnected: render(SlateKind::Disconnected),
            waking: render(SlateKind::Waking),
            privacy: render(SlateKind::Privacy),
            thermal: render(SlateKind::Thermal),
            fault: render(SlateKind::Fault),
        }
    }
}

impl Slates {
    pub fn get(&self, kind: SlateKind) -> &[u8] {
        match kind {
            SlateKind::Disconnected => &self.disconnected,
            SlateKind::Waking => &self.waking,
            SlateKind::Privacy => &self.privacy,
            SlateKind::Thermal => &self.thermal,
            SlateKind::Fault => &self.fault,
        }
    }
}

fn render(kind: SlateKind) -> Box<[u8]> {
    let mut pixels = vec![128; VIDEO.frame_bytes()].into_boxed_slice();
    let (y, uv) = pixels.split_at_mut(Y_SIZE);
    y.fill(28);
    let text = kind.headline();
    let left = (WIDTH - text.len() * CELL) / 2;
    for (i, ch) in text.bytes().enumerate() {
        for (row, bits) in glyph(ch).into_iter().enumerate() {
            for col in 0..8 {
                if bits & (0x80 >> col) != 0 {
                    let x = left + i * CELL + col * SCALE;
                    let start = (TOP + row * SCALE) * WIDTH + x;
                    for line in 0..SCALE {
                        let offset = start + line * WIDTH;
                        y[offset..offset + SCALE].fill(235);
                    }
                }
            }
        }
    }

    // Studio-range BT.709 Y, Cb, Cr. Align both edges to 2x2 chroma samples.
    let (luma, cb, cr) = match kind {
        SlateKind::Disconnected => (139, 139, 119),
        SlateKind::Waking => (155, 166, 54),
        SlateKind::Privacy => (148, 160, 155),
        SlateKind::Thermal => (165, 53, 175),
        SlateKind::Fault => (105, 111, 209),
    };
    for row in BAR..BAR + 12 {
        y[row * WIDTH + left..(row + 1) * WIDTH - left].fill(luma);
    }
    for row in BAR / 2..BAR / 2 + 6 {
        let stripe = &mut uv[row * WIDTH + left..(row + 1) * WIDTH - left];
        stripe.as_chunks_mut::<2>().0.fill([cb, cr]);
    }
    pixels
}

// One byte per row, MSB at the left edge of the cell.
fn glyph(ch: u8) -> [u8; 8] {
    match ch {
        b' ' => [0; 8],
        b'-' => [0, 0, 0, 0x7e, 0, 0, 0, 0],
        b'1' => [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7e, 0],
        b'3' => [0x3c, 0x66, 0x06, 0x1c, 0x06, 0x66, 0x3c, 0],
        b'A' => [0x18, 0x3c, 0x66, 0x66, 0x7e, 0x66, 0x66, 0],
        b'B' => [0x7c, 0x66, 0x66, 0x7c, 0x66, 0x66, 0x7c, 0],
        b'C' => [0x3c, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3c, 0],
        b'D' => [0x78, 0x6c, 0x66, 0x66, 0x66, 0x6c, 0x78, 0],
        b'E' => [0x7e, 0x60, 0x60, 0x7c, 0x60, 0x60, 0x7e, 0],
        b'G' => [0x3c, 0x66, 0x60, 0x6e, 0x66, 0x66, 0x3e, 0],
        b'H' => [0x66, 0x66, 0x66, 0x7e, 0x66, 0x66, 0x66, 0],
        b'I' => [0x7e, 0x18, 0x18, 0x18, 0x18, 0x18, 0x7e, 0],
        b'K' => [0x66, 0x6c, 0x78, 0x70, 0x78, 0x6c, 0x66, 0],
        b'L' => [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7e, 0],
        b'M' => [0xc6, 0xee, 0xfe, 0xd6, 0xc6, 0xc6, 0xc6, 0],
        b'N' => [0x66, 0x76, 0x76, 0x7e, 0x6e, 0x6e, 0x66, 0],
        b'O' => [0x3c, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0],
        b'P' => [0x7c, 0x66, 0x66, 0x7c, 0x60, 0x60, 0x60, 0],
        b'R' => [0x7c, 0x66, 0x66, 0x7c, 0x78, 0x6c, 0x66, 0],
        b'S' => [0x3e, 0x60, 0x60, 0x3c, 0x06, 0x06, 0x7c, 0],
        b'T' => [0x7e, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0],
        b'V' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x18, 0],
        b'W' => [0xc6, 0xc6, 0xc6, 0xd6, 0xfe, 0xee, 0xc6, 0],
        b'Y' => [0x66, 0x66, 0x66, 0x3c, 0x18, 0x18, 0x18, 0],
        _ => panic!("missing banner glyph for {}", char::from(ch)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banners_are_preallocated_crisp_and_in_studio_range() {
        let slates = Slates::default();
        let mut accents = Vec::new();
        for kind in [
            SlateKind::Disconnected,
            SlateKind::Waking,
            SlateKind::Privacy,
            SlateKind::Thermal,
            SlateKind::Fault,
        ] {
            let frame = slates.get(kind);
            assert_eq!(frame.len(), 3_110_400);
            assert_eq!(frame.as_ptr(), slates.get(kind).as_ptr());
            let (y, uv) = frame.split_at(Y_SIZE);
            assert!(y.iter().all(|v| (16..=235).contains(v)));
            assert!(uv.iter().all(|v| (16..=240).contains(v)));
            let left = (WIDTH - kind.headline().len() * CELL) / 2;
            for (i, ch) in kind.headline().bytes().enumerate() {
                let x = left + i * CELL;
                let lit = (TOP..TOP + CELL)
                    .any(|r| y[r * WIDTH + x..r * WIDTH + x + CELL].contains(&235));
                assert_eq!(lit, ch != b' ');
            }
            let start = TOP * WIDTH + left;
            assert_eq!(&y[start..start + 2 * SCALE], &[28; 2 * SCALE]);
            assert_eq!(&y[start + 2 * SCALE..start + 6 * SCALE], &[235; 4 * SCALE]);
            let bar = BAR / 2 * WIDTH + left;
            let accent = &uv[bar..bar + 2];
            assert_ne!(accent, [128, 128]);
            assert!(!accents.contains(&accent));
            accents.push(accent);
        }
    }
}
