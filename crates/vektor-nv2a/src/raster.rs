//! Scalar reference rasterizer. Four subpixel bits, top-left edge ownership,
//! integer barycentrics, linear 32-bit color and Z24S8 surfaces in unified RAM.
use super::fragment::Fragment;
use super::graph::{Kelvin, Plane, Vertex};
use super::pixel::blend_alpha;
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

#[derive(Clone, Copy)]
struct Surface {
    base: u32,
    pitch: u32,
}
impl Surface {
    fn checked(plane: Plane, width: u32, height: u32, ram: usize) -> GuestResult<Self> {
        if plane.pitch < width * 4 || (plane.offset | plane.pitch) & 3 != 0 {
            return Err(Fault::Display);
        }
        let len = (height - 1) * plane.pitch + width * 4;
        let base = plane
            .region
            .ok_or(Fault::Display)?
            .address(plane.offset, len as usize, ram)?;
        if base & 3 != 0 {
            return Err(Fault::Display);
        }
        Ok(Self {
            base,
            pitch: plane.pitch,
        })
    }
    fn at(self, x: u32, y: u32) -> u32 {
        self.base + y * self.pitch + 4 * x
    }
}
fn get(mem: &XboxMemory, pa: u32) -> u32 {
    let at = pa as usize;
    u32::from_le_bytes(mem.ram()[at..at + 4].try_into().unwrap())
}
fn store(mem: &mut XboxMemory, pa: u32, value: u32, mask: u32) -> GuestResult<()> {
    let word = if mask == u32::MAX {
        value
    } else {
        (get(mem, pa) & !mask) | (value & mask)
    };
    mem.write_phys_u32(pa, word)
}
/// A full replacement needs no destination fetch. For masked, blended
/// or logical writes the same old pixel feeds both operations.
#[inline]
fn output_color(state: &Kelvin, src: [u8; 4], mask: u32, read: impl FnOnce() -> u32) -> u32 {
    if mask == u32::MAX && !state.blend && !state.tests.logic {
        return u32::from_le_bytes(src);
    }
    let old = read();
    (state.combine(src, old) & mask) | (old & !mask)
}
fn charge(budget: &mut usize, width: u32, height: u32) -> GuestResult<()> {
    *budget = budget
        .checked_sub((width * height) as usize)
        .ok_or(Fault::Unsupported("raster work limit"))?;
    Ok(())
}
fn edge(a: Vertex, b: Vertex, x: i64, y: i64) -> i64 {
    (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x)
}
fn inclusive(a: Vertex, b: Vertex) -> bool {
    b.y < a.y || (b.y == a.y && b.x > a.x)
}
/// Intersect the three half-planes with a horizontal row of pixel centers.
/// Each edge test is affine in x. An exclusive edge needs a value of at least 1.
struct Edges {
    origin: [i64; 3],
    dx: [i64; 3],
    dy: [i64; 3],
    threshold: [i64; 3],
}
impl Edges {
    fn new([a, b, c]: [Vertex; 3], x: u32, y: u32) -> Self {
        let pairs = [(b, c), (c, a), (a, b)];
        Self {
            origin: pairs.map(|(p, q)| edge(p, q, i64::from(x) * 16 + 8, i64::from(y) * 16 + 8)),
            dx: pairs.map(|(p, q)| (p.y - q.y) * 16),
            dy: pairs.map(|(p, q)| (q.x - p.x) * 16),
            threshold: pairs.map(|(p, q)| i64::from(!inclusive(p, q))),
        }
    }
    fn span(&self, row: u32, width: u32) -> Option<(std::ops::Range<u32>, [i64; 3])> {
        let base: [i64; 3] = std::array::from_fn(|i| self.origin[i] + i64::from(row) * self.dy[i]);
        let (mut left, mut right) = (0, i64::from(width));
        for (i, value) in base.iter().enumerate() {
            let distance = value - self.threshold[i];
            match self.dx[i] {
                0 if distance < 0 => return None,
                0 => (),
                dx if dx > 0 => left = left.max(-distance.div_euclid(dx)),
                dx => right = right.min(distance.div_euclid(-dx) + 1),
            }
        }
        if right <= left {
            return None;
        }
        Some((
            left as u32..right as u32,
            std::array::from_fn(|i| base[i] + left * self.dx[i]),
        ))
    }
}

/// A pixel numerator is bounded by area * (2^24 - 1) + area/2.
/// Quantized x and y are limited to +/- 2^17, so this fits in i64.
struct Gradient {
    color: [i64; 4],
    remainder: [i64; 4],
    z: i64,
}
impl Gradient {
    /// Divide once at span setup. With Euclidean remainders, adding a
    /// potentially negative gradient produces only zero or one carry.
    fn new([a, b, c]: [Vertex; 3], [u, v, w]: [i64; 3], bias: i64, area: i64) -> Self {
        let numerators: [i64; 4] = std::array::from_fn(|i| {
            u * i64::from(a.color[i]) + v * i64::from(b.color[i]) + w * i64::from(c.color[i]) + bias
        });
        Self {
            color: numerators.map(|n| n.div_euclid(area)),
            remainder: numerators.map(|n| n.rem_euclid(area)),
            z: u * a.z + v * b.z + w * c.z + bias,
        }
    }
    fn advance(&mut self, step: &Self, area: i64) {
        for i in 0..4 {
            let sum = self.remainder[i] + step.remainder[i];
            let carry = sum >= area;
            self.remainder[i] = if carry { sum - area } else { sum };
            self.color[i] += step.color[i] + i64::from(carry);
        }
        self.z += step.z;
    }
    /// When two remainders fit in u32, all four channels can advance
    /// in one 128-bit vector. Only the low byte of the quotient is used.
    fn opaque_span(&self, step: &Self, area: u32, bytes: &mut [u8]) {
        let mut color = self.color.map(|v| v as u32);
        let mut rem = self.remainder.map(|v| v as u32);
        let dc = step.color.map(|v| v as u32);
        let dr = step.remainder.map(|v| v as u32);
        for pixel in bytes.chunks_exact_mut(4) {
            pixel.copy_from_slice(&color.map(|v| v as u8));
            for i in 0..4 {
                let sum = rem[i] + dr[i];
                let carry = sum >= area;
                rem[i] = if carry { sum - area } else { sum };
                color[i] = color[i].wrapping_add(dc[i]).wrapping_add(u32::from(carry));
            }
        }
    }
    /// Constant RGB with varying alpha needs just one of the four
    /// interpolation recurrences. No depth, masks or other tests here.
    fn alpha_span(&self, step: &Self, area: i64, bytes: &mut [u8]) {
        let rgb = u32::from_le_bytes(self.color.map(|n| n as u8)) & 0x00ff_ffff;
        let mut alpha = self.color[3];
        let mut rem = self.remainder[3];
        for pixel in bytes.chunks_exact_mut(4) {
            let src = rgb | ((alpha as u32) << 24);
            let old = u32::from_le_bytes((&*pixel).try_into().unwrap());
            pixel.copy_from_slice(&blend_alpha(src, old).to_le_bytes());
            rem += step.remainder[3];
            let carry = rem >= area;
            if carry {
                rem -= area;
            }
            alpha += step.color[3] + i64::from(carry);
        }
    }
    #[inline]
    fn shade(&self, source: Option<&Fragment>, stq: [f64; 3]) -> [u8; 4] {
        let diffuse = self.color.map(|n| n as u8);
        source.map_or(diffuse, |shader| shader.apply(diffuse, stq))
    }
}

pub(super) struct Target {
    pub fragment: Option<Fragment>,
    color: Surface,
    depth: Option<Surface>,
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}
impl Target {
    pub fn full_frame(&self) -> Option<(u32, Option<u32>)> {
        use vektor_common::{HEIGHT, WIDTH};
        let pitch = WIDTH as u32 * 4;
        if (self.left, self.top, self.right, self.bottom) != (0, 0, WIDTH as u32, HEIGHT as u32)
            || self.color.pitch != pitch
            || self.depth.is_some_and(|z| z.pitch != pitch)
        {
            return None;
        }
        Some((self.color.base, self.depth.map(|z| z.base)))
    }
    pub fn new(state: &Kelvin, mem: &XboxMemory, z: bool) -> GuestResult<Self> {
        if (state.format >> 8) & 0xf != 1
            || !matches!(state.format & 15, 4 | 5 | 8)
            || (state.format >> 12) & 15 != 0
            || (z && state.format & 0xf0 != 0x20)
        {
            return Err(Fault::Unsupported("Kelvin surface format"));
        }
        let bounds = |v: u32| {
            let start = v & 65535;
            let end = start + (v >> 16);
            if end == start || end > 4096 {
                return Err(Fault::Display);
            }
            Ok((start, end))
        };
        let (left, right) = bounds(state.clip[0])?;
        let (top, bottom) = bounds(state.clip[1])?;
        let color = Surface::checked(state.color, right, bottom, mem.ram().len())?;
        let depth = if z {
            Some(Surface::checked(
                state.depth,
                right,
                bottom,
                mem.ram().len(),
            )?)
        } else {
            None
        };
        Ok(Self {
            fragment: None,
            color,
            depth,
            left,
            top,
            right,
            bottom,
        })
    }
    pub fn clear(
        &self,
        state: &Kelvin,
        mem: &mut XboxMemory,
        bits: u32,
        budget: &mut usize,
    ) -> GuestResult<()> {
        let x0 = self.left.max(state.clear[0] & 0xfff);
        let y0 = self.top.max(state.clear[1] & 0xfff);
        let x1 = self.right.min(((state.clear[0] >> 16) & 0xfff) + 1);
        let y1 = self.bottom.min(((state.clear[1] >> 16) & 0xfff) + 1);
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        charge(budget, x1 - x0, y1 - y0)?;
        let color = u32::from_le_bytes(
            [0x40, 0x20, 0x10, 0x80].map(|bit| if bits & bit == 0 { 0 } else { 255 }),
        );
        let depth = match bits & 3 {
            1 => 0xffff_ff00,
            2 => 0xff,
            3 => u32::MAX,
            _ => 0,
        };
        for (surface, mask, value) in [
            (Some(self.color), color, state.clear_color),
            (self.depth, depth, state.clear_depth),
        ] {
            if mask == 0 {
                continue;
            }
            let surface = surface.ok_or(Fault::Display)?;
            if mask == u32::MAX {
                let line = value.to_le_bytes().repeat((x1 - x0) as usize);
                for y in y0..y1 {
                    mem.write_phys(surface.at(x0, y), &line)?;
                }
            } else {
                for y in y0..y1 {
                    for x in x0..x1 {
                        store(mem, surface.at(x, y), value, mask)?;
                    }
                }
            }
        }
        Ok(())
    }
    pub fn triangle(
        &self,
        state: &Kelvin,
        mem: &mut XboxMemory,
        vertices: [Vertex; 3],
        budget: &mut usize,
    ) -> GuestResult<()> {
        if self.fragment.as_ref().is_some_and(|p| !p.diffuse_only()) {
            self.draw::<true>(state, mem, vertices, budget)
        } else {
            self.draw::<false>(state, mem, vertices, budget)
        }
    }
    fn draw<const SHADE: bool>(
        &self,
        state: &Kelvin,
        mem: &mut XboxMemory,
        [a, mut b, mut c]: [Vertex; 3],
        budget: &mut usize,
    ) -> GuestResult<()> {
        let mut area = edge(a, b, c.x, c.y);
        if area == 0 {
            return Ok(());
        }
        if state.cull && state.primitive != 1 {
            // Y grows down the screen, so positive area is clockwise.
            let front = (area > 0) == (state.winding == 0x900);
            if state.face == 0x408 || front == (state.face == 0x404) {
                return Ok(());
            }
        }
        if area < 0 {
            std::mem::swap(&mut b, &mut c);
            area = -area;
        }
        let bounds = |a: i64, b: i64, c: i64, start: u32, end: u32| {
            let min = (a.min(b).min(c) >> 4).max(0) as u32;
            let max = ((a.max(b).max(c) >> 4) + 1).max(0) as u32;
            (min.max(start), max.min(end))
        };
        let (x0, x1) = bounds(a.x, b.x, c.x, self.left, self.right);
        let (y0, y1) = bounds(a.y, b.y, c.y, self.top, self.bottom);
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }
        charge(budget, x1 - x0, y1 - y0)?;
        let vertices = [a, b, c];
        let edges = Edges::new(vertices, x0, y0);
        let step = Gradient::new(vertices, edges.dx, 0, area);
        let program = if SHADE { self.fragment.as_ref() } else { None };
        let uv = |w: [i64; 3]| -> [f64; 3] {
            if !SHADE {
                return [0.; 3];
            }
            std::array::from_fn(|i| {
                w[0] as f64 * a.stq[i] + w[1] as f64 * b.stq[i] + w[2] as f64 * c.stq[i]
            })
        };
        let delta = uv(edges.dx);
        let mask = state.color_mask.unwrap_or(u32::MAX);
        let diffuse = !SHADE && mask == u32::MAX && !state.tests.alpha;
        let opaque = diffuse && !state.tests.logic && !state.blend && area <= i64::from(i32::MAX);
        let alpha_only = diffuse
            && state.uses_source_alpha()
            && a.color[..3] == b.color[..3]
            && a.color[..3] == c.color[..3];
        for y in y0..y1 {
            let Some((span, weights)) = edges.span(y - y0, x1 - x0) else {
                continue;
            };
            let mut coord = uv(weights);
            let mut sample = Gradient::new(vertices, weights, area / 2, area);
            let range = x0 + span.start..x0 + span.end;
            if self.depth.is_none() {
                let bytes =
                    mem.physical_bytes_mut(self.color.at(range.start, y), range.len() * 4)?;
                if opaque {
                    sample.opaque_span(&step, area as u32, bytes);
                    continue;
                }
                if alpha_only {
                    sample.alpha_span(&step, area, bytes);
                    continue;
                }
                for pixel in bytes.chunks_exact_mut(4) {
                    let src = sample.shade(program, coord);
                    if state.tests.alpha_passes(src[3]) {
                        let color = output_color(state, src, mask, || {
                            u32::from_le_bytes((&*pixel).try_into().unwrap())
                        });
                        pixel.copy_from_slice(&color.to_le_bytes());
                    }
                    sample.advance(&step, area);
                    if SHADE {
                        for i in 0..3 {
                            coord[i] += delta[i];
                        }
                    }
                }
            } else if let Some(depth) = self.depth {
                for x in range {
                    // Delay shading for occluded fragments unless the alpha test
                    // must run before stencil and depth side effects.
                    let shaded = state.tests.alpha.then(|| sample.shade(program, coord));
                    if shaded.is_none_or(|src| state.tests.alpha_passes(src[3])) {
                        let index = depth.at(x, y);
                        let old = get(mem, index);
                        let (visible, zeta) = state.test_zeta((sample.z / area) as u32, old);
                        if zeta != old {
                            mem.write_phys_u32(index, zeta)?;
                        }
                        if visible && mask != 0 {
                            let index = self.color.at(x, y);
                            let src = shaded.unwrap_or_else(|| sample.shade(program, coord));
                            let color = output_color(state, src, mask, || get(mem, index));
                            mem.write_phys_u32(index, color)?;
                        }
                    }
                    sample.advance(&step, area);
                    if SHADE {
                        for i in 0..3 {
                            coord[i] += delta[i];
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_skips_the_destination_but_mask_and_logic_use_it() {
        let mut g = Kelvin::default();
        let src = [0x11, 0x22, 0x33, 0x44];
        let old = 0xaabb_ccdd;
        let color = output_color(&g, src, u32::MAX, || panic!("unneeded fetch"));
        assert_eq!(color, 0x4433_2211);
        let masked = output_color(&g, src, 0xff00_ff00, || old);
        assert_eq!(masked, 0x44bb_22dd);
        g.tests.set(0x17bc, 1).unwrap();
        g.tests.set(0x17c0, 0x1506).unwrap();
        assert_eq!(output_color(&g, src, u32::MAX, || old), color ^ old);
    }
    #[test]
    fn opaque_span_matches_wide_recurrence_for_both_slope_signs() {
        let vertices =
            [[255, 0, 11, 255], [0, 234, 16, 210], [194, 129, 28, 0]].map(|color| Vertex {
                color,
                ..Default::default()
            });
        for area in [1024, 8191, i64::from(i32::MAX)] {
            let mut sample = Gradient::new(vertices, [area, 0, 0], area / 2, area);
            let step = Gradient::new(vertices, [-7, 3, 4], 0, area);
            let mut bytes = [0; 128 * 4];
            sample.opaque_span(&step, area as u32, &mut bytes);
            for pixel in bytes.chunks_exact(4) {
                assert_eq!(pixel, sample.shade(None, [0.; 3]));
                sample.advance(&step, area);
            }
        }
    }
    #[test]
    fn constant_rgb_spans_follow_the_full_signed_gradient() {
        let area = 7013;
        let vertices = [9, 255, 121].map(|alpha| Vertex {
            color: [240, 128, 3, alpha],
            ..Default::default()
        });
        for direction in [-1, 1] {
            let step = Gradient::new(vertices, [-7 * direction, 7 * direction, 0], 0, area);
            let mut sample = Gradient::new(vertices, [3000, 3000, 1013], area / 2, area);
            let mut bytes = vec![0xa5; 400 * 4];
            sample.alpha_span(&step, area, &mut bytes);
            for pixel in bytes.chunks_exact(4) {
                let src = u32::from_le_bytes(sample.shade(None, [0.; 3]));
                assert_eq!(pixel, blend_alpha(src, 0xa5a5_a5a5).to_le_bytes());
                sample.advance(&step, area);
            }
        }
    }
    #[test]
    fn gradients_match_signed_integer_interpolation() {
        let vertices =
            [[255, 0, 255, 16], [255, 255, 0, 255], [255, 0, 0, 16]].map(|color| Vertex {
                color,
                ..Default::default()
            });
        for area in [12345, 65536, 1 << 36] {
            let mut sample = Gradient::new(vertices, [area, 0, 0], area / 2, area);
            let step = Gradient::new(vertices, [-9, 5, 4], 0, area);
            for t in 0..1300 {
                for i in 0..4 {
                    let [a, b, c] = vertices.map(|p| i64::from(p.color[i]));
                    assert_eq!(
                        sample.color[i],
                        ((area - 9 * t) * a + 5 * t * b + 4 * t * c + area / 2) / area
                    );
                }
                sample.advance(&step, area);
            }
        }
    }
    #[test]
    fn spans_match_pixel_center_reference() {
        let mut seed = 57u32;
        let mut coordinate = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            i64::from(seed >> 22) - 256
        };
        for _ in 0..1000 {
            let [a, mut b, mut c] = std::array::from_fn(|_| Vertex {
                x: coordinate(),
                y: coordinate(),
                ..Vertex::default()
            });
            if edge(a, b, c.x, c.y) < 0 {
                std::mem::swap(&mut b, &mut c);
            }
            if edge(a, b, c.x, c.y) == 0 {
                continue;
            }
            let edges = Edges::new([a, b, c], 3, 5);
            for row in 0..23 {
                let span = edges.span(row, 29);
                for col in 0..29 {
                    let x = i64::from(col + 3) * 16 + 8;
                    let y = i64::from(row + 5) * 16 + 8;
                    let reference = [(b, c), (c, a), (a, b)].map(|(p, q)| edge(p, q, x, y));
                    let inside = (0..3).all(|i| reference[i] >= edges.threshold[i]);
                    let actual = span.as_ref().and_then(|(range, start)| {
                        range.contains(&col).then(|| {
                            std::array::from_fn(|i| {
                                start[i] + edges.dx[i] * i64::from(col - range.start)
                            })
                        })
                    });
                    assert_eq!(actual, inside.then_some(reference));
                }
            }
        }
    }
}
