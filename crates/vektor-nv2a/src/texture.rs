//! NV097 stage zero. Decode a bounded snapshot of the DMA image at BEGIN/END
//! submission. All prior CPU stores and render-target writes are visible.
use super::dma::Region;
use std::sync::Arc;
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

type Pixel = [u8; 4]; // BGRA
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct TextureState {
    pub offset: u32,
    pub format: u32,
    pub address: u32,
    pub control: u32,
    pub pitch: u32,
    pub filter: u32,
    pub rect: u32,
    pub palette: u32,
    pub program: u32,
}
/// Preserve setup writes to all four samplers, including stages disabled
/// by the texture shader program. Active sampling currently requires TEX0.
#[derive(Default)]
pub(super) struct AdditionalStages(pub [TextureState; 3]);
impl vektor_common::snapshot::Snapshot for AdditionalStages {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
    }
    fn decode(
        d: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        if d.version() < 34 {
            return Ok(Self::default());
        }
        Ok(Self(d.read()?))
    }
}
pub(super) struct Texture {
    pub width: usize,
    pub height: usize,
    pub normalized: bool,
    pub wrap: [u32; 2],
    pub linear: bool,
    pub pixels: Vec<Pixel>,
}

// Interleave only the coordinate bits that exist. For 8x2 the address
// is x0,y0,x1,x2 from low to high, with no hole for y1.
fn morton(x: usize, y: usize, width: usize, height: usize) -> usize {
    fn spread(mut v: usize) -> usize {
        v = (v | (v << 8)) & 0x00ff00ff;
        v = (v | (v << 4)) & 0x0f0f0f0f;
        v = (v | (v << 2)) & 0x33333333;
        (v | (v << 1)) & 0x55555555
    }
    let m = width.min(height);
    let lo = m - 1;
    spread(x & lo) | (spread(y & lo) << 1) | (((x | y) & !lo) * m)
}
fn rgb565(c: u16) -> Pixel {
    let expand = |v: u8| (v << 3) | (v >> 2);
    let g = ((c >> 5) & 63) as u8;
    [
        expand((c & 31) as u8),
        (g << 2) | (g >> 4),
        expand((c >> 11) as u8),
        255,
    ]
}
fn sixteen(c: u16, format: u32) -> Pixel {
    match format {
        0x05 | 0x11 => rgb565(c),
        0x04 | 0x1d => std::array::from_fn(|i| ((c >> (i * 4)) & 15) as u8 * 17),
        _ => {
            let mut out = std::array::from_fn(|i| {
                let v = ((c >> (i * 5)) & 31) as u8;
                (v << 3) | (v >> 2)
            });
            out[3] = if matches!(format, 0x03 | 0x1c) || c & 0x8000 != 0 {
                255
            } else {
                0
            };
            out
        }
    }
}
fn mix(a: u8, b: u8, n: u16, d: u16) -> u8 {
    ((u16::from(a) * (d - n) + u16::from(b) * n) / d) as u8
}
fn dxt(data: &[u8], format: u32) -> [Pixel; 16] {
    let colors = &data[data.len() - 8..];
    let a = u16::from_le_bytes([colors[0], colors[1]]);
    let b = u16::from_le_bytes([colors[2], colors[3]]);
    let (c, d) = (rgb565(a), rgb565(b));
    let interpolate = |n, den| std::array::from_fn(|i| mix(c[i], d[i], n, den));
    let table = if a > b || format != 0x0c {
        [c, d, interpolate(1, 3), interpolate(2, 3)]
    } else {
        [c, d, interpolate(1, 2), [0; 4]]
    };
    let bits = u64::from_le_bytes(data[..8].try_into().unwrap());
    std::array::from_fn(|i| {
        let index = (colors[4 + i / 4] >> (2 * (i % 4))) & 3;
        let mut color = table[index as usize];
        color[3] = match format {
            0x0e => ((bits >> (4 * i)) & 15) as u8 * 17,
            0x0f => {
                let (a, b) = (data[0], data[1]);
                match ((bits >> (16 + 3 * i)) & 7) as u16 {
                    0 => a,
                    1 => b,
                    n if a > b => mix(a, b, n - 1, 7),
                    6 => 0,
                    7 => 255,
                    n => mix(a, b, n - 1, 5),
                }
            }
            _ => color[3],
        };
        color
    })
}
fn yuv(y: u8, u: u8, v: u8) -> Pixel {
    // ITU-R BT.601 limited-range conversion.
    let y = 298 * (i32::from(y) - 16);
    let u = i32::from(u) - 128;
    let v = i32::from(v) - 128;
    let channel = |k: i32| ((y + k + 128) >> 8).clamp(0, 255) as u8;
    [
        channel(516 * u),
        channel(-100 * u - 208 * v),
        channel(409 * v),
        255,
    ]
}

vektor_common::state_fields!(TextureState {
    offset,
    format,
    address,
    control,
    pitch,
    filter,
    rect,
    palette,
    program
});

struct Span {
    base: u32,
    len: usize,
    stamps: Vec<u64>,
}
struct Decoded {
    registers: TextureState,
    regions: [Option<Region>; 2],
    reads: Vec<Span>,
    cost: usize,
    image: Arc<Texture>,
}
/// One decoded image per Kelvin context, bounded to 4 MiB plus page
/// generations. No host-derived data is part of a checkpoint.
#[derive(Default)]
pub(super) struct TextureCache(Option<Decoded>);
impl vektor_common::snapshot::Snapshot for TextureCache {
    fn encode(&self, _: &mut Vec<u8>) {}
    fn decode(
        _: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        Ok(Self::default())
    }
}
impl TextureCache {
    pub fn lookup(
        &mut self,
        registers: TextureState,
        regions: [Option<Region>; 2],
        mem: &XboxMemory,
        budget: &mut usize,
    ) -> GuestResult<Option<Arc<Texture>>> {
        if registers.program == 0 {
            return Ok(None);
        }
        if let Some(item) = &self.0 {
            if item.registers == registers
                && item.regions == regions
                && item
                    .reads
                    .iter()
                    .all(|s| mem.physical_versions(s.base, s.len) == Some(s.stamps.as_slice()))
            {
                // The guest's work allowance must be identical after restore.
                if *budget >= item.cost {
                    *budget -= item.cost;
                    return Ok(Some(item.image.clone()));
                }
            }
        }
        let start = *budget;
        let mut reads = vec![];
        let image = Arc::new(registers.snapshot(regions, mem, budget, &mut reads)?);
        if image.pixels.len() <= 1024 * 1024 {
            self.0 = Some(Decoded {
                registers,
                regions,
                reads,
                cost: start - *budget,
                image: image.clone(),
            });
        }
        Ok(Some(image))
    }
}
impl TextureState {
    fn snapshot(
        &self,
        regions: [Option<Region>; 2],
        mem: &XboxMemory,
        budget: &mut usize,
        reads: &mut Vec<Span>,
    ) -> GuestResult<Texture> {
        if self.program != 1
            || self.control & (1 << 30) == 0
            || self.control & 7 != 0
            || self.format & 0xf4 != 0x20
            || (self.format >> 16) & 15 > 1
        {
            return Err(Fault::Unsupported("Kelvin stage zero 2D texture"));
        }
        let wrap = [self.address & 15, (self.address >> 8) & 15];
        if wrap.iter().any(|m| !matches!(m, 1..=3)) {
            return Err(Fault::Unsupported("Kelvin texture addressing"));
        }
        let linear = match (self.filter >> 16) & 0xfff {
            0x101 => false,
            0x202 => true,
            0x407 if self.filter & 0xe000 == 0x4000 => true,
            _ => return Err(Fault::Unsupported("Kelvin texture filter")),
        };
        let format = (self.format >> 8) & 255;
        let normalized = matches!(format, 0..=0x0f | 0x19 | 0x1a);
        let (width, height) = if normalized {
            (
                1usize << ((self.format >> 20) & 15),
                1usize << ((self.format >> 24) & 15),
            )
        } else {
            ((self.rect >> 16) as usize, (self.rect & 65535) as usize)
        };
        if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
            return Err(Fault::Display);
        }
        let mut read = |index: usize, offset: u32, len: usize| -> GuestResult<&[u8]> {
            let base = regions
                .get(index)
                .copied()
                .flatten()
                .ok_or(Fault::Display)?
                .address(offset, len, mem.ram().len())? as usize;
            let stamps = mem
                .physical_versions(base as u32, len)
                .ok_or(Fault::Display)?
                .to_vec();
            reads.push(Span {
                base: base as u32,
                len,
                stamps,
            });
            Ok(&mem.ram()[base..base + len])
        };
        let mut image = |len| {
            read(
                ((self.format & 3).wrapping_sub(1)) as usize,
                self.offset,
                len,
            )
        };
        *budget = budget
            .checked_sub(width * height)
            .ok_or(Fault::Unsupported("texture work limit"))?;
        let mut pixels = Vec::new();
        if matches!(format, 0x0c | 0x0e | 0x0f) {
            let bytes = if format == 0x0c { 8 } else { 16 };
            let cols = width.div_ceil(4);
            let blocks = image(cols * height.div_ceil(4) * bytes)?;
            pixels.resize(width * height, [0; 4]);
            for (n, block) in blocks.chunks_exact(bytes).enumerate() {
                let (x, y) = (n % cols * 4, n / cols * 4);
                for (i, color) in dxt(block, format).into_iter().enumerate() {
                    if x + i % 4 < width && y + i / 4 < height {
                        pixels[(y + i / 4) * width + x + i % 4] = color;
                    }
                }
            }
        } else {
            let bpp = match format {
                0x00 | 0x0b | 0x13 | 0x19 | 0x1f => 1,
                0x02..=0x05 | 0x10 | 0x11 | 0x1a | 0x1c | 0x1d | 0x20 => 2,
                0x24 | 0x25 if width % 2 == 0 => 2,
                0x06 | 0x07 | 0x12 | 0x1e => 4,
                _ => return Err(Fault::Unsupported("Kelvin texture format")),
            };
            let pitch = if normalized {
                width * bpp
            } else {
                (self.pitch >> 16) as usize
            };
            if pitch < width * bpp {
                return Err(Fault::Display);
            }
            let data = image(pitch * (height - 1) + width * bpp)?;
            let palette = if format == 0x0b {
                read(
                    (self.palette & 1) as usize,
                    self.palette & !63,
                    1024 >> ((self.palette >> 2) & 3),
                )?
            } else {
                &[]
            };
            pixels.reserve_exact(width * height);
            for y in 0..height {
                for x in 0..width {
                    let at = if normalized {
                        morton(x, y, width, height) * bpp
                    } else {
                        pitch * y + x * bpp
                    };
                    let p = &data[at..];
                    let color = match format {
                        0x00 | 0x13 => [p[0], p[0], p[0], 255],
                        0x19 | 0x1f => [255, 255, 255, p[0]],
                        0x1a | 0x20 => [p[0], p[0], p[0], p[1]],
                        0x06 | 0x12 => [p[0], p[1], p[2], p[3]],
                        0x07 | 0x1e => [p[0], p[1], p[2], 255],
                        0x0b => {
                            let index = usize::from(p[0]) * 4;
                            palette
                                .get(index..index + 4)
                                .ok_or(Fault::Display)?
                                .try_into()
                                .unwrap()
                        }
                        0x24 | 0x25 => {
                            let pair = &data[at - (x & 1) * 2..];
                            if format == 0x24 {
                                yuv(p[0], pair[1], pair[3])
                            } else {
                                yuv(p[1], pair[0], pair[2])
                            }
                        }
                        _ => sixteen(u16::from_le_bytes([p[0], p[1]]), format),
                    };
                    pixels.push(color);
                }
            }
        }
        if self.filter >> 16 & 0xfff == 0x407 {
            *budget = budget
                .checked_sub(8 * width * height)
                .ok_or(Fault::Unsupported("texture convolution limit"))?;
            pixels = gaussian(&pixels, width, height, wrap);
        }
        Ok(Texture {
            width,
            height,
            normalized,
            wrap,
            linear,
            pixels,
        })
    }
}
// Approximate the Gaussian convolution mode on the decoded image. Each
// channel accumulates the outer product of [1,2,1] in its own 16-bit lane.
// Wrapping must be applied to each tap, even on a one-texel dimension.
fn gaussian(src: &[Pixel], width: usize, height: usize, wrap: [u32; 2]) -> Vec<Pixel> {
    let mut dst = Vec::with_capacity(src.len());
    for y in 0..height {
        let top = address(y as i64 - 1, height, wrap[1]) * width;
        let bottom = address(y as i64 + 1, height, wrap[1]) * width;
        for x in 0..width {
            let left = address(x as i64 - 1, width, wrap[0]);
            let right = address(x as i64 + 1, width, wrap[0]);
            let row = |base: usize| {
                spread(src[base + left]) + 2 * spread(src[base + x]) + spread(src[base + right])
            };
            let sum = row(top) + 2 * row(y * width) + row(bottom);
            let v = ((sum + 0x0008_0008_0008_0008) >> 4) & LANES;
            dst.push(((v | (v >> 24)) as u32).to_le_bytes());
        }
    }
    dst
}
// B and R occupy the lower half, G and A the upper. Each weighted
// sum is <= 255 * 256, so the four 16-bit lanes never carry into one
// another. Truncate after *each* axis, like the scalar interpolator.
const LANES: u64 = 0x00ff00ff00ff00ff;
#[inline]
fn spread(pixel: Pixel) -> u64 {
    let v = u64::from(u32::from_le_bytes(pixel));
    (v | (v << 24)) & LANES
}
#[inline]
fn interpolate(a: u64, b: u64, f: u16) -> u64 {
    let f = u64::from(f);
    ((a * (256 - f) + b * f) >> 8) & LANES
}
#[inline]
fn address(n: i64, size: usize, mode: u32) -> usize {
    if (n as u64) < size as u64 {
        return n as usize;
    }
    let s = size as i64;
    match mode {
        1 if size.is_power_of_two() => n as usize & (size - 1),
        1 => n.rem_euclid(s) as usize,
        2 => {
            let v = n.rem_euclid(2 * s);
            v.min(2 * s - 1 - v) as usize
        }
        _ => {
            if n < 0 {
                0
            } else {
                size - 1
            }
        }
    }
}
#[inline]
fn neighbors(n: i64, size: usize, mode: u32) -> [usize; 2] {
    if (n as u64) < (size - 1) as u64 {
        return [n as usize, n as usize + 1];
    }
    [
        address(n, size, mode),
        address(n.saturating_add(1), size, mode),
    ]
}
impl Texture {
    #[inline]
    pub fn sample(&self, [mut u, mut v]: [f64; 2]) -> Pixel {
        if self.normalized {
            u *= self.width as f64;
            v *= self.height as f64;
        }
        if !self.linear {
            let x = address(u.floor() as i64, self.width, self.wrap[0]);
            let y = address(v.floor() as i64, self.height, self.wrap[1]);
            return self.pixels[y * self.width + x];
        }
        let coord = |c: f64| {
            let c = c - 0.5;
            (c.floor() as i64, ((c - c.floor()) * 256.).round() as u16)
        };
        let (x, fu) = coord(u);
        let (y, fv) = coord(v);
        let [x0, x1] = neighbors(x, self.width, self.wrap[0]);
        let [y0, y1] = neighbors(y, self.height, self.wrap[1]);
        let row = |y: usize| {
            let start = y * self.width;
            interpolate(
                spread(self.pixels[start + x0]),
                spread(self.pixels[start + x1]),
                fu,
            )
        };
        let result = interpolate(row(y0), row(y1), fv);
        ((result | (result >> 24)) as u32).to_le_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;

    #[test]
    fn bilinear_lanes_match_the_two_scalar_rounding_steps() {
        let mut seed = 729u32;
        let mut pixel = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed.to_le_bytes()
        };
        for u in 0..=256 {
            for v in 0..=256 {
                let [a, b, c, d] = [pixel(), pixel(), pixel(), pixel()];
                let row = |x, y| interpolate(spread(x), spread(y), u);
                let r = interpolate(row(a, b), row(c, d), v);
                let got = ((r | (r >> 24)) as u32).to_le_bytes();
                let want = std::array::from_fn(|i| {
                    mix(mix(a[i], b[i], u, 256), mix(c[i], d[i], u, 256), v, 256)
                });
                assert_eq!(got, want);
            }
        }
    }
    #[test]
    fn addressing_covers_edges_non_power_of_two_and_saturated_coordinates() {
        for s in [1i64, 2, 3, 9, 64, 256, 511] {
            for n in (-3 * s..=3 * s).chain([i64::MIN, i64::MAX]) {
                for mode in 1..=3 {
                    let expected = [n, n.saturating_add(1)].map(|i| match mode {
                        1 => i.rem_euclid(s),
                        2 => {
                            let v = i.rem_euclid(2 * s);
                            v.min(2 * s - 1 - v)
                        }
                        _ => i.clamp(0, s - 1),
                    } as usize);
                    assert_eq!(neighbors(n, s as usize, mode), expected);
                }
            }
        }
    }
    #[test]
    fn rectangular_swizzle_is_contiguous() {
        for w in [1, 2, 4, 8, 16, 64] {
            for h in [1, 2, 4, 8, 16, 64] {
                let mut used = vec![false; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let index = morton(x, y, w, h);
                        assert!(!used[index]);
                        used[index] = true;
                    }
                }
                assert!(used.iter().all(|v| *v));
            }
        }
        assert_eq!(morton(6, 1, 8, 2), 14);
        assert_eq!(morton(1, 6, 2, 8), 13);
    }
    #[test]
    fn block_decoding_handles_both_dxt1_modes_and_alpha_tables() {
        let mut data = [0u8; 16];
        data[8..13].copy_from_slice(&[0, 0xf8, 0x1f, 0, 0xe4]);
        let block = dxt(&data[8..], 0xc);
        assert_eq!(
            block[..4],
            [
                [0, 0, 255, 255],
                [255, 0, 0, 255],
                [85, 0, 170, 255],
                [170, 0, 85, 255]
            ]
        );
        data[8..12].copy_from_slice(&[0, 0, 255, 255]);
        let block = dxt(&data[8..], 0xc);
        assert_eq!(block[2], [127, 127, 127, 255]);
        assert_eq!(block[3], [0; 4]);
        data[0] = 0xf3;
        data[1] = 0xb2;
        assert_eq!(dxt(&data, 0xe)[0][3], 51);
        assert_eq!(dxt(&data, 0xe)[3], [170, 170, 170, 187]);
        data[..4].copy_from_slice(&[1, 251, 0b11_110_010, 1]);
        let block = dxt(&data, 0xf);
        assert_eq!([block[0][3], block[1][3], block[2][3]], [51, 0, 255]);
        data[..2].copy_from_slice(&[210, 0]);
        let block = dxt(&data, 0xf);
        assert_eq!([block[0][3], block[1][3], block[2][3]], [180, 60, 30]);
    }
    fn state() -> TextureState {
        TextureState {
            program: 1,
            control: 1 << 30,
            format: 0x0121_0b21,
            address: 0x303,
            filter: 0x0101_0000,
            ..Default::default()
        }
    }
    fn decode(mem: &XboxMemory, t: TextureState) -> GuestResult<Texture> {
        t.snapshot(
            [Some(Region {
                base: 0,
                limit: 4095,
            }); 2],
            mem,
            &mut 1024,
            &mut Vec::new(),
        )
    }
    #[test]
    fn cache_checks_separate_image_and_palette_pages_and_charges_work() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut t = state();
        t.palette = 4096;
        let regions = [Some(Region {
            base: 0,
            limit: 16383,
        }); 2];
        mem.write_phys(4096, &[2, 4, 6, 8, 1, 2, 3, 4]).unwrap();
        let mut cache = TextureCache::default();
        let mut budget = 48;
        let mut sample =
            |mem: &XboxMemory, t| cache.lookup(t, regions, mem, &mut budget).unwrap().unwrap();
        let a = sample(&mem, t);
        mem.write_phys(8192, &[1]).unwrap();
        let b = sample(&mem, t);
        assert!(Arc::ptr_eq(&a, &b));
        mem.write_phys(4096, &[9]).unwrap();
        let c = sample(&mem, t);
        assert_eq!(a.pixels[0], [2, 4, 6, 8]);
        assert_eq!(c.pixels[0], [9, 4, 6, 8]);
        mem.write_phys(0, &[1]).unwrap();
        let d = sample(&mem, t);
        assert_eq!(d.pixels[0], [1, 2, 3, 4]);
        t.filter = 0x0202_0000;
        let f = sample(&mem, t);
        assert!(f.linear && !d.linear);
        assert!(Arc::ptr_eq(&sample(&mem, t), &f));
        assert_eq!(budget, 0);
        assert!(cache.lookup(t, regions, &mem, &mut budget).is_err());
    }

    #[test]
    fn gaussian_weights_and_wrap_apply_to_all_channels() {
        let mut src = [[0; 4]; 9];
        src[4] = [16, 32, 64, 128];
        let mut dst = gaussian(&src, 3, 3, [3; 2]);
        assert_eq!(dst[0], [1, 2, 4, 8]);
        assert_eq!(dst[1], [2, 4, 8, 16]);
        assert_eq!(dst[4], [4, 8, 16, 32]);
        dst = gaussian(&[[255; 4], [0; 4], [0; 4]], 3, 1, [1, 3]);
        assert_eq!(dst, [[128; 4], [64; 4], [64; 4]]);
    }

    #[test]
    fn palette_swizzle_and_filtering() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        mem.write_phys(0, &[0, 1, 4, 5, 2, 3, 6, 7]).unwrap();
        for i in 0..8 {
            mem.write_phys(64 + i * 4, &[i as u8 * 20, 7, 8, 255])
                .unwrap();
        }
        let mut t = TextureState {
            palette: 64 | 12,
            ..state()
        };
        let tex = decode(&mem, t).unwrap();
        assert_eq!(tex.sample([0.625, 0.25]), [40, 7, 8, 255]);
        assert_eq!(tex.sample([1.5, 1.5])[0], 140);
        t.address = 0x201;
        assert_eq!(decode(&mem, t).unwrap().sample([-0.1, 1.25])[0], 140);
        t.filter = 0x0202_0000;
        assert_eq!(decode(&mem, t).unwrap().sample([0.25, 0.5])[0], 50);
        mem.write_phys(0, &[32]).unwrap();
        assert!(decode(&mem, t).is_err());
    }
    #[test]
    fn yuy2_and_uyvy_keep_luma_order_and_skip_padding() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        for (format, bytes) in [(0x24, [16, 128, 235, 128]), (0x25, [128, 16, 128, 235])] {
            mem.write_phys(8, &bytes).unwrap();
            let t = TextureState {
                format: format << 8 | 0x10021,
                rect: 0x20002,
                pitch: 8 << 16,
                ..state()
            };
            let tex = decode(&mem, t).unwrap();
            assert_eq!(tex.sample([0., 1.]), [0, 0, 0, 255]);
            assert_eq!(tex.sample([1., 1.]), [255; 4]);
            assert!(
                decode(
                    &mem,
                    TextureState {
                        pitch: 3 << 16,
                        ..t
                    }
                )
                .is_err()
            );
        }
    }
    #[test]
    fn tiny_dxt_level_still_uses_a_whole_block() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        mem.write_phys(4088, &[0, 0xf8, 0, 0, 0, 0, 0, 0]).unwrap();
        let t = TextureState {
            offset: 4088,
            format: 0x10c21,
            ..state()
        };
        assert_eq!(decode(&mem, t).unwrap().pixels, [[0, 0, 255, 255]]);
        assert!(decode(&mem, TextureState { offset: 4089, ..t }).is_err());
    }
}
