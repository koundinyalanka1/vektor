//! A bounded NV097 front end for screen-space immediate-mode vertices.
//! Method offsets and packed formats follow the public NV2A register list.
use super::{
    Method,
    dma::{Dma, Region},
    raster::Target,
};
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

#[derive(Default, Clone, Copy)]
pub(super) struct Plane {
    pub region: Option<Region>,
    pub offset: u32,
    pub pitch: u32,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Vertex {
    pub x: i64,
    pub y: i64,
    pub z: i64,
    pub color: [u8; 4], // BGRA, same byte order as the render target
}
#[derive(Default)]
pub(super) struct Kelvin {
    pub color: Plane,
    pub depth: Plane,
    pub format: u32,
    pub clip: [u32; 2],
    pub clear: [u32; 2],
    pub clear_color: u32,
    pub clear_depth: u32,
    pub color_mask: Option<u32>,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_func: u32,
    pub blend: bool,
    pub src: u32,
    pub dst: u32,
    pub equation: u32,
    primitive: u32,
    position: [f32; 4],
    diffuse: [u8; 4],
    vertices: Vec<Vertex>,
    pub triangles: u64,
}
impl Kelvin {
    pub fn method(
        &mut self,
        method: Method,
        dma: &Dma,
        mem: &mut XboxMemory,
        pixels: &mut usize,
    ) -> GuestResult<()> {
        let value = method.data;
        let offset = method.offset;
        if self.primitive != 0 && !matches!(offset, 0x100 | 0x1500..=0x156c | 0x17fc) {
            return Err(Fault::InvalidPacket(offset.into()));
        }
        match offset {
            0x100 | 0x110 => (),
            0x194 => self.color.region = Some(dma.context(value)?),
            0x198 => self.depth.region = Some(dma.context(value)?),
            0x200 => self.clip[0] = value,
            0x204 => self.clip[1] = value,
            0x208 => self.format = value,
            0x20c => {
                self.color.pitch = value & 65535;
                self.depth.pitch = value >> 16;
            }
            0x210 => self.color.offset = value,
            0x214 => self.depth.offset = value,
            0x304 => self.blend = value != 0,
            0x30c => self.depth_test = value != 0,
            0x344 => self.src = value,
            0x348 => self.dst = value,
            0x350 => self.equation = value,
            0x354 => self.depth_func = value,
            0x358 => self.color_mask = Some((value & 0x0101_0101) * 255),
            0x35c => self.depth_write = value != 0,
            0x1500..=0x1508 | 0x1518..=0x1524 => {
                let four = offset >= 0x1518;
                let base = if four { 0x1518 } else { 0x1500 };
                let index = ((offset - base) / 4) as usize;
                self.position[index] = f32::from_bits(value);
                if index == if four { 3 } else { 2 } {
                    self.vertex()?;
                }
            }
            0x1550..=0x1568 => {
                let index = usize::from((offset - 0x1550) % 16 / 4);
                let channel = [2, 1, 0, 3][index];
                self.diffuse[channel] = (f32::from_bits(value).clamp(0., 1.) * 255.).round() as u8;
                if offset >= 0x1560 {
                    self.diffuse[3] = 255;
                }
            }
            0x156c => {
                let [r, g, b, a] = value.to_le_bytes();
                self.diffuse = [b, g, r, a];
            }
            0x17fc if value == 0 => self.finish(mem, pixels)?,
            0x17fc if (5..=8).contains(&value) && self.primitive == 0 => {
                self.primitive = value;
                self.vertices.clear();
            }
            0x1d8c => self.clear_depth = value,
            0x1d90 => self.clear_color = value,
            0x1d94 => Target::new(self, mem, value & 3 != 0)?.clear(self, mem, value, pixels)?,
            0x1d98 => self.clear[0] = value,
            0x1d9c => self.clear[1] = value,
            _ => return Err(Fault::InvalidPacket(offset.into())),
        }
        Ok(())
    }
    fn vertex(&mut self) -> GuestResult<()> {
        let [x, y, z, _] = self.position;
        if self.primitive == 0
            || self.vertices.len() >= 4096
            || !z.is_finite()
            || !(-8192.0..=8192.0).contains(&x)
            || !(-8192.0..=8192.0).contains(&y)
        {
            return Err(Fault::Unsupported("invalid or oversized Kelvin primitive"));
        }
        self.vertices.push(Vertex {
            x: (x * 16.).round() as i64,
            y: (y * 16.).round() as i64,
            z: z.clamp(0., 16777215.).round() as i64,
            color: self.diffuse,
        });
        Ok(())
    }
    fn finish(&mut self, mem: &mut XboxMemory, pixels: &mut usize) -> GuestResult<()> {
        let vertices = &self.vertices;
        let count = vertices.len();
        let triangles = match self.primitive {
            5 if count % 3 == 0 => count / 3,
            6 | 7 => count.saturating_sub(2),
            8 if count % 4 == 0 => count / 2,
            _ => return Err(Fault::Unsupported("incomplete Kelvin primitive")),
        };
        let target = Target::new(self, mem, self.depth_test)?;
        if self.depth_test && !(0x200..=0x207).contains(&self.depth_func) {
            return Err(Fault::Unsupported("Kelvin depth function"));
        }
        if self.blend
            && (self.equation != 0x8006
                || ![self.src, self.dst]
                    .iter()
                    .all(|v| matches!(v, 0 | 1 | 0x300..=0x307)))
        {
            return Err(Fault::Unsupported("Kelvin blend state"));
        }
        for n in 0..triangles {
            let indices = match self.primitive {
                5 => [3 * n, 3 * n + 1, 3 * n + 2],
                6 if n % 2 == 0 => [n, n + 1, n + 2],
                6 => [n + 1, n, n + 2],
                7 => [0, n + 1, n + 2],
                _ => {
                    let a = (n / 2) * 4;
                    if n % 2 == 0 {
                        [a, a + 1, a + 2]
                    } else {
                        [a, a + 2, a + 3]
                    }
                }
            };
            target.triangle(self, mem, indices.map(|i| vertices[i]), pixels)?;
            self.triangles = self.triangles.wrapping_add(1);
        }
        self.primitive = 0;
        self.vertices.clear();
        Ok(())
    }
}
