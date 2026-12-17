use frameline_frame::{ColorMatrix, ColorRange, Colorimetry, GradeParams};

/// Tightly packed NV12 with even dimensions, as returned by the decoder.
#[derive(Clone, Copy)]
pub struct Nv12<'a> {
    pub width: u32,
    pub height: u32,
    pub color: Colorimetry,
    pub data: &'a [u8],
}

impl Nv12<'_> {
    pub(crate) fn valid(self) -> bool {
        let n = u64::from(self.width) * u64::from(self.height);
        n > 0
            && n <= 4096 * 4096
            && (self.width | self.height) & 1 == 0
            && self.data.len() == (n * 3 / 2) as usize
    }
}

pub struct CpuOutput {
    pub bgrx: Vec<u8>,
    pub nv12: Vec<u8>,
}

// Keep the scalar/vec2 offsets in sync with grade.comp. Computing the inverse
// transform once here gives both backends the same subpixel sample locations.
#[repr(C)]
pub(crate) struct Params {
    size: [i32; 2],
    margin: [i32; 2],
    origin: [f32; 2],
    dx: [f32; 2],
    dy: [f32; 2],
    full_input: i32,
    bt601: i32,
    full_output: i32,
    deband: f32,
    peak: f32,
    gain: f32,
    contrast: f32,
    saturation: f32,
}
const _: () = assert!(size_of::<Params>() == 72);

impl Params {
    pub(crate) fn new(src: Nv12<'_>, params: &GradeParams) -> Option<Self> {
        if !src.valid() {
            return None;
        }
        let p = params.validated().ok()?;
        let (w, h) = (src.width as f32, src.height as f32);
        let (cx, cy) = ((w - 1.) * 0.5, (h - 1.) * 0.5);
        let mirror = if p.mirror { -1. } else { 1. };
        // Fit quarter turns in the unchanged output canvas, with centered bars.
        let fit = if p.rotate_deg % 180 == 0 {
            1.
        } else {
            (w / h).max(h / w)
        };
        let s = fit / p.zoom;
        let (dx, dy) = match p.rotate_deg {
            90 => ([0., -mirror * s], [s, 0.]),
            180 => ([-mirror * s, 0.], [0., -s]),
            270 => ([0., mirror * s], [-s, 0.]),
            _ => ([mirror * s, 0.], [0., s]),
        };
        let margin = if p.rotate_deg % 180 == 0 {
            [0, 0]
        } else {
            [
                ((w - h / fit) * 0.5).round() as i32,
                ((h - w / fit) * 0.5).round() as i32,
            ]
        };
        let shift = 0.5 * (1. - 1. / p.zoom);
        Some(Self {
            size: [w as i32, h as i32],
            margin,
            origin: [
                cx + p.pan_x * w * shift - cx * dx[0] - cy * dy[0],
                cy + p.pan_y * h * shift - cx * dx[1] - cy * dy[1],
            ],
            dx,
            dy,
            full_input: (src.color.range == ColorRange::Full) as i32,
            bt601: (src.color.matrix == ColorMatrix::Bt601) as i32,
            full_output: p.preserve_full_range_yuv as i32,
            deband: p.deband,
            peak: if p.cas == 0. {
                0.
            } else {
                -1. / (8. - 3. * p.cas)
            },
            gain: p.exposure_ev.exp2(),
            contrast: p.contrast,
            saturation: p.saturation,
        })
    }

    fn decode(&self, src: Nv12<'_>, x: usize, y: usize) -> Rgb {
        let (w, h) = (src.width as usize, src.height as usize);
        if x.min(w - 1 - x) < self.margin[0] as usize || y.min(h - 1 - y) < self.margin[1] as usize
        {
            return [0.; 3];
        }
        let pos = |k: usize| {
            (self.origin[k] + self.dx[k] * x as f32 + self.dy[k] * y as f32)
                .clamp(0., (self.size[k] - 1) as f32)
        };
        let (u, v) = (pos(0), pos(1));
        let (x0, y0) = (u as usize, v as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let sample = |x: usize, y: usize| {
            let i = w * h + (y / 2) * w + (x & !1);
            [
                src.data[y * w + x] as f32,
                src.data[i] as f32,
                src.data[i + 1] as f32,
            ]
        };
        let mix =
            |a: Rgb, b: Rgb, t: f32| -> Rgb { std::array::from_fn(|k| a[k] * (1. - t) + b[k] * t) };
        let a = sample(x0, y0);
        let [l, cb, cr] = if u.fract() == 0. && v.fract() == 0. {
            a
        } else {
            mix(
                mix(a, sample(x1, y0), u.fract()),
                mix(sample(x0, y1), sample(x1, y1), u.fract()),
                v.fract(),
            )
        };
        let (l, range) = if self.full_input != 0 {
            (l / 255., 255.)
        } else {
            ((l - 16.) / 219., 224.)
        };
        let (cb, cr) = ((cb - 128.) / range, (cr - 128.) / range);
        let rgb = if self.bt601 != 0 {
            [
                l + 1.402 * cr,
                l - 0.344136 * cb - 0.714136 * cr,
                l + 1.772 * cb,
            ]
        } else {
            [
                l + 1.5748 * cr,
                l - 0.187324 * cb - 0.468124 * cr,
                l + 1.8556 * cb,
            ]
        };
        rgb.map(unit)
    }

    // FidelityFX CAS cross kernel (MIT, see LICENSE-CAS).
    fn sharpen(&self, [c, a, b, d, e]: [Rgb; 5]) -> Rgb {
        let rgb: Rgb = std::array::from_fn(|k| {
            let (c, a, b, d, e) = (c[k], a[k], b[k], d[k], e[k]);
            let lo = c.min(a).min(b).min(d).min(e);
            let hi = c.max(a).max(b).max(d).max(e);
            let weight = self.peak * unit(lo.min(1. - hi) / hi.max(1e-6)).sqrt();
            let value = unit((c + weight * (a + b + d + e)) / (1. + 4. * weight));
            (value * self.gain - 0.5) * self.contrast + 0.5
        });
        let y = luma(rgb);
        rgb.map(|c| unit(y + (c - y) * self.saturation))
    }
}

type Rgb = [f32; 3];
fn unit(x: f32) -> f32 {
    x.clamp(0., 1.)
}
fn luma([r, g, b]: Rgb) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}
fn byte(v: f32) -> u8 {
    (v + 0.5) as u8
}

fn cross(data: &[Rgb], w: usize, x: usize, y: usize) -> [Rgb; 5] {
    let i = y * w + x;
    [
        data[i],
        data[i - (x > 0) as usize],
        data[i + (x + 1 < w) as usize],
        data[i.saturating_sub(w).max(x)],
        data[if i + w < data.len() { i + w } else { i }],
    ]
}

/// CPU reference grader. Scratch storage is reused across frames.
#[derive(Default)]
pub struct CpuGrader {
    decoded: Vec<Rgb>,
    filtered: Vec<Rgb>,
}

impl CpuGrader {
    pub fn grade(&mut self, src: Nv12<'_>, params: &GradeParams) -> Option<CpuOutput> {
        let p = Params::new(src, params)?;
        Some(self.run(src, &p))
    }

    pub(crate) fn run(&mut self, src: Nv12<'_>, p: &Params) -> CpuOutput {
        const BAYER: [f32; 16] = [
            0., 8., 2., 10., 12., 4., 14., 6., 3., 11., 1., 9., 15., 7., 13., 5.,
        ];
        let (w, h) = (src.width as usize, src.height as usize);
        let n = w * h;
        self.decoded.resize(n, [0.; 3]);
        self.filtered.resize(n, [0.; 3]);
        for y in 0..h {
            for x in 0..w {
                self.decoded[y * w + x] = p.decode(src, x, y);
            }
        }
        for y in 0..h {
            for x in 0..w {
                let [c, a, b, d, e] = cross(&self.decoded, w, x, y);
                let noise = (BAYER[(y & 3) * 4 + (x & 3)] - 7.5) / (16. * 255.);
                self.filtered[y * w + x] = std::array::from_fn(|k| {
                    let mean = (a[k] + b[k] + d[k] + e[k]) * 0.25;
                    let delta = (mean - c[k]).clamp(-2. / 255., 2. / 255.);
                    unit(c[k] + p.deband * (delta + noise))
                });
            }
        }
        let mut bgrx = vec![255; n * 4];
        let mut nv12 = vec![0; n * 3 / 2];
        let (black, yr, cr) = if p.full_output != 0 {
            (0., 255., 255.)
        } else {
            (16., 219., 224.)
        };
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let (mut u, mut v) = (0., 0.);
                for (xx, yy) in [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)] {
                    let i = yy * w + xx;
                    let rgb = p.sharpen(cross(&self.filtered, w, xx, yy));
                    let l = luma(rgb);
                    let [r, g, b] = rgb;
                    bgrx[i * 4..i * 4 + 3].copy_from_slice(&[
                        byte(b * 255.),
                        byte(g * 255.),
                        byte(r * 255.),
                    ]);
                    nv12[i] = byte(black + l * yr);
                    u += (b - l) / 1.8556;
                    v += (r - l) / 1.5748;
                }
                let i = n + (y / 2) * w + x;
                nv12[i] = byte(128. + u * 0.25 * cr);
                nv12[i + 1] = byte(128. + v * 0.25 * cr);
            }
        }
        CpuOutput { bgrx, nv12 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neutral() -> GradeParams {
        GradeParams {
            cas: 0.,
            deband: 0.,
            ..Default::default()
        }
    }

    #[test]
    fn exact_full_to_limited_ramp_and_limited_idempotence() {
        let mut data: Vec<_> = (0..=255u8).cycle().take(512).collect();
        data.resize(768, 128);
        let mut cpu = CpuGrader::default();
        let src = Nv12 {
            width: 256,
            height: 2,
            color: Colorimetry::bt709_full(),
            data: &data,
        };
        let out = cpu.grade(src, &neutral()).unwrap();
        for i in 0..256 {
            let y = out.nv12[i];
            assert!((16..=235).contains(&y));
            assert_eq!(y, (16 + (i * 219 + 127) / 255) as u8);
            assert_eq!(
                &out.bgrx[4 * i..4 * i + 4],
                &[i as u8, i as u8, i as u8, 255]
            );
        }
        assert_eq!(&out.nv12[512..], &[128; 256]);
        let limited = Nv12 {
            color: Colorimetry::bt709_limited(),
            data: &out.nv12,
            ..src
        };
        assert_eq!(cpu.grade(limited, &neutral()).unwrap().nv12, out.nv12);
        let full = GradeParams {
            preserve_full_range_yuv: true,
            ..neutral()
        };
        assert_eq!(cpu.grade(src, &full).unwrap().nv12, data);
    }

    #[test]
    fn bt601_red_is_encoded_as_bt709() {
        let src = Nv12 {
            width: 2,
            height: 2,
            color: Colorimetry::jpeg_bt601_full(),
            data: &[76, 76, 76, 76, 85, 255],
        };
        let out = CpuGrader::default().grade(src, &neutral()).unwrap();
        assert_eq!(&out.bgrx[..4], &[0, 0, 254, 255]);
        assert_eq!(out.nv12, [62, 62, 62, 62, 102, 240]);
    }

    #[test]
    fn rotation_and_mirror() {
        let src = Nv12 {
            width: 2,
            height: 2,
            color: Colorimetry::bt709_full(),
            data: &[10, 20, 30, 40, 128, 128],
        };
        let params = GradeParams {
            rotate_deg: 90,
            mirror: true,
            preserve_full_range_yuv: true,
            ..neutral()
        };
        assert_eq!(
            CpuGrader::default().grade(src, &params).unwrap().nv12,
            [10, 30, 20, 40, 128, 128]
        );
    }
}
