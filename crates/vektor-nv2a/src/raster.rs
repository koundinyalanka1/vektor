//! Scalar reference rasterizer. Four subpixel bits, top-left edge ownership,
//! integer barycentrics, linear 32-bit color and Z24S8 surfaces in unified RAM.
use super::graph::{Kelvin, Plane, Vertex};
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
    mem.write_phys(pa, &word.to_le_bytes())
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
fn compare(function: u32, source: u32, stored: u32) -> bool {
    match function {
        0x201 => source < stored,
        0x202 => source == stored,
        0x203 => source <= stored,
        0x204 => source > stored,
        0x205 => source != stored,
        0x206 => source >= stored,
        0x207 => true,
        _ => false,
    }
}
fn blend(state: &Kelvin, src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    std::array::from_fn(|i| {
        let factor = |mode: u32| -> u32 {
            match mode {
                0 => 0,
                1 => 255,
                0x300 => src[i] as u32,
                0x301 => 255 - src[i] as u32,
                0x302 => src[3] as u32,
                0x303 => 255 - src[3] as u32,
                0x304 => dst[3] as u32,
                0x305 => 255 - dst[3] as u32,
                0x306 => dst[i] as u32,
                _ => 255 - dst[i] as u32,
            }
        };
        let combined = src[i] as u32 * factor(state.src) + dst[i] as u32 * factor(state.dst);
        ((combined + 127) / 255).min(255) as u8
    })
}

pub(super) struct Target {
    color: Surface,
    depth: Option<Surface>,
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}
impl Target {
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
        [a, mut b, mut c]: [Vertex; 3],
        budget: &mut usize,
    ) -> GuestResult<()> {
        let mut area = edge(a, b, c.x, c.y);
        if area == 0 {
            return Ok(());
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
        let owners = [inclusive(b, c), inclusive(c, a), inclusive(a, b)];
        for y in y0..y1 {
            for x in x0..x1 {
                let px = i64::from(x) * 16 + 8;
                let py = i64::from(y) * 16 + 8;
                let w = [edge(b, c, px, py), edge(c, a, px, py), edge(a, b, px, py)];
                if (0..3).any(|i| w[i] < 0 || (w[i] == 0 && !owners[i])) {
                    continue;
                }
                let interpolate =
                    |x: i64, y: i64, z: i64| (w[0] * x + w[1] * y + w[2] * z + area / 2) / area;
                if let Some(depth) = self.depth {
                    let index = depth.at(x, y);
                    let value = interpolate(a.z, b.z, c.z) as u32;
                    if !compare(state.depth_func, value, get(mem, index) >> 8) {
                        continue;
                    }
                    if state.depth_write {
                        store(mem, index, value << 8, 0xffff_ff00)?;
                    }
                }
                let index = self.color.at(x, y);
                let mut pixel = std::array::from_fn(|i| {
                    interpolate(a.color[i] as i64, b.color[i] as i64, c.color[i] as i64) as u8
                });
                if state.blend {
                    pixel = blend(state, pixel, get(mem, index).to_le_bytes());
                }
                store(
                    mem,
                    index,
                    u32::from_le_bytes(pixel),
                    state.color_mask.unwrap_or(u32::MAX),
                )?;
            }
        }
        Ok(())
    }
}
