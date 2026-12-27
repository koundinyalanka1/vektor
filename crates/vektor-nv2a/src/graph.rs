//! A bounded NV097 front end for screen-space vertices.
//! Method offsets and packed formats follow the public NV2A register list.
use super::{
    Method,
    array::{Arrays, Attributes},
    clip::{self, Position, Submitted},
    dma::{Dma, Region},
    fragment::Fragment,
    raster::Target,
    texture::TextureState,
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
    pub stq: [f64; 3],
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
    pub tests: super::pixel::Tests,
    pub blend: bool,
    pub src: u32,
    pub dst: u32,
    pub equation: u32,
    pub regions: [Option<Region>; 2],
    pub texture: TextureState,
    extra_textures: super::texture::AdditionalStages,
    pub decoded: super::texture::TextureCache,
    pub combiners: super::fragment::Registers,
    pub factors: [u32; 2],
    pub final_words: Option<[u32; 2]>,
    arrays: Arrays,
    point_size: Option<u32>,
    pub cull: bool,
    pub face: u32,
    pub winding: u32,
    texcoord: Option<[f32; 4]>,
    pub primitive: u32,
    position: [f32; 4],
    diffuse: [u8; 4],
    vertices: Vec<Submitted>,
    pub triangles: u64,
    pub transform: super::vertex::Transform,
    pub shaders: super::cache::Shaders,
}
vektor_common::state_fields!(
    Plane {
        region,
        offset,
        pitch
    },
    |p| p.pitch <= 65535
);
vektor_common::state_fields!(
    Vertex {
        x,
        y,
        z,
        stq,
        color
    },
    |v| (-131072..=131072).contains(&v.x)
        && (-131072..=131072).contains(&v.y)
        && (0..=0xffffff).contains(&v.z)
        && v.stq.iter().all(|n| n.is_finite())
        && v.stq[2] > 0.
);
vektor_common::state_fields!(
    Kelvin {
        color,
        depth,
        format,
        clip,
        clear,
        clear_color,
        clear_depth,
        color_mask,
        depth_test,
        depth_write,
        depth_func,
        tests,
        blend,
        src,
        dst,
        equation,
        regions,
        texture,
        extra_textures,
        decoded,
        combiners,
        factors,
        final_words,
        arrays,
        point_size,
        cull,
        face,
        winding,
        texcoord,
        primitive,
        position,
        diffuse,
        vertices,
        triangles,
        transform,
        shaders
    },
    |s| matches!(s.primitive, 0 | 1 | 5..=10)
        && s.point_size.is_none_or(|n| n <= 511)
        && (s.primitive != 0 || s.vertices.is_empty() && !s.arrays.partial())
);

fn pack_color(value: [f32; 4]) -> [u8; 4] {
    let [r, g, b, a] = value.map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
    [b, g, r, a]
}

impl Kelvin {
    pub fn vertex_count(&self) -> usize {
        self.vertices.len()
    }
    pub fn method(
        &mut self,
        method: Method,
        dma: &Dma,
        mem: &mut XboxMemory,
        pixels: &mut usize,
    ) -> GuestResult<()> {
        let value = method.data;
        let offset = method.offset;
        if self.primitive != 0
            && !matches!(offset, 0x100 | 0x1500..=0x156c | 0x1590..=0x15ac | 0x17fc | 0x1800 | 0x1808 | 0x1810 | 0x1818)
        {
            return Err(Fault::InvalidPacket(offset.into()));
        }
        if self.arrays.partial() && offset != 0x1818 && offset != 0x100 {
            return Err(Fault::InvalidPacket(offset.into()));
        }
        match offset {
            0x100 | 0x110 => (),
            0x184 | 0x188 => {
                self.regions[((offset - 0x184) / 4) as usize] = Some(dma.context(mem, value)?)
            }
            0x194 => self.color.region = Some(dma.context(mem, value)?),
            0x198 => self.depth.region = Some(dma.context(mem, value)?),
            0x19c | 0x1a0 => {
                self.arrays.regions[((offset - 0x19c) / 4) as usize] =
                    Some(dma.context(mem, value)?)
            }
            0x200 => self.clip[0] = value,
            0x204 => self.clip[1] = value,
            0x208 => self.format = value,
            0x20c => {
                self.color.pitch = value & 65535;
                self.depth.pitch = value >> 16;
            }
            0x210 => self.color.offset = value,
            0x214 => self.depth.offset = value,
            0x260..=0x27c | 0xa60..=0xadc | 0x1e40..=0x1e60 => self.combiners.set(offset, value)?,
            0x288 | 0x28c => {
                self.final_words.get_or_insert([0; 2])[((offset - 0x288) / 4) as usize] = value
            }
            0x290 | 0x300 | 0x32c | 0x33c | 0x340 | 0x34c | 0x360..=0x378 | 0x17bc | 0x17c0 => {
                self.tests.set(offset, value)?
            }
            0x298
            | 0x314
            | 0x3a4..=0x3bc
            | 0x440..=0x4bc
            | 0x580..=0x5ac
            | 0x680..=0x6bc
            | 0xa10..=0xa18
            | 0xa20..=0xa2c
            | 0xaf0..=0xafc
            | 0x1000..=0x13fc => self.transform.fixed_method(offset, value)?,
            0x304 => self.blend = value != 0,
            0x308 => self.cull = value != 0,
            0x30c => self.depth_test = value != 0,
            0x344 => self.src = value,
            0x348 => self.dst = value,
            0x350 => self.equation = value,
            0x354 => self.depth_func = value,
            0x358 => self.color_mask = Some((value & 0x0101_0101) * 255),
            0x35c => self.depth_write = value != 0,
            0x39c => self.face = value,
            0x3a0 => self.winding = value,
            0x43c if value <= 0x1ff => self.point_size = Some(value),
            0xb00..=0xbfc | 0x1e94..=0x1ea4 => self.transform.method(offset, value)?,
            0x1500..=0x1508 | 0x1518..=0x1524 => {
                let four = offset >= 0x1518;
                let base = if four { 0x1518 } else { 0x1500 };
                let index = ((offset - base) / 4) as usize;
                self.position[index] = f32::from_bits(value);
                if index == if four { 3 } else { 2 } {
                    if !four {
                        self.position[3] = 1.;
                    }
                    self.vertex(pixels)?;
                }
            }
            0x1530..=0x1538 => {
                self.transform.inputs()[2][usize::from(offset - 0x1530) / 4] = f32::from_bits(value)
            }
            0x1540 | 0x1544 => {
                let normal = self.transform.inputs();
                let convert = |n: i16| (f32::from(n) / 32767.).max(-1.);
                if offset == 0x1540 {
                    normal[2][0] = convert(value as i16);
                    normal[2][1] = convert((value >> 16) as i16);
                } else {
                    normal[2][2] = convert(value as i16);
                }
            }
            0x1550..=0x1568 => {
                let index = usize::from((offset - 0x1550) % 16 / 4);
                let channel = [2, 1, 0, 3][index];
                self.diffuse[channel] = (f32::from_bits(value).clamp(0., 1.) * 255.).round() as u8;
                self.transform.inputs()[3][index] = f32::from_bits(value);
                if offset >= 0x1560 {
                    self.transform.inputs()[3][3] = 1.;
                    self.diffuse[3] = 255;
                }
            }
            0x156c => {
                let [r, g, b, a] = value.to_le_bytes();
                self.diffuse = [b, g, r, a];
                self.transform.inputs()[3] = [r, g, b, a].map(|n| f32::from(n) / 255.);
            }
            0x1590..=0x1594 | 0x15a0..=0x15ac => {
                let st = self.texcoord.get_or_insert([0., 0., 0., 1.]);
                if offset == 0x1590 {
                    st[2] = 0.;
                    st[3] = 1.;
                }
                st[((offset & 15) / 4) as usize] = f32::from_bits(value);
            }
            0x1598 => {
                self.texcoord = Some([value as i16 as f32, (value >> 16) as i16 as f32, 0., 1.])
            }
            0x1720..=0x175c => self.arrays.offsets[((offset - 0x1720) / 4) as usize] = value,
            0x1760..=0x179c => self.arrays.formats[((offset - 0x1760) / 4) as usize] = value,
            0x17fc if value == 0 => self.finish(mem, pixels)?,
            0x17fc if matches!(value, 1 | 5..=10) && self.primitive == 0 => {
                self.shaders.raw.clear();
                self.primitive = value;
                self.vertices.clear();
            }
            0x1800 | 0x1808 | 0x1810 if self.primitive != 0 => {
                let count = match offset {
                    0x1800 => 2,
                    0x1810 => (value >> 24) + 1,
                    _ => 1,
                };
                // A single DRAW_ARRAYS word can expand to 256 vertex fetches.
                *pixels = pixels
                    .checked_sub(count as usize * 16)
                    .ok_or(Fault::Unsupported("vertex work limit"))?;
                for n in 0..count {
                    let index = match offset {
                        0x1800 => (value >> (16 * n)) & 0xffff,
                        0x1810 => (value & 0xffffff) + n,
                        _ => value,
                    };
                    self.array_vertex(self.arrays.fetch(index, mem)?, pixels)?;
                }
            }
            0x1818 if self.primitive != 0 => {
                if let Some(attrs) = self.arrays.append(value)? {
                    self.array_vertex(attrs, pixels)?;
                }
            }
            0x1b00..=0x1be0 => {
                let stage = ((offset - 0x1b00) >> 6) as usize;
                let state = if stage == 0 {
                    &mut self.texture
                } else {
                    &mut self.extra_textures.0[stage - 1]
                };
                match offset & 63 {
                    0 => state.offset = value,
                    4 => state.format = value,
                    8 => state.address = value,
                    12 => state.control = value,
                    16 => state.pitch = value,
                    20 => state.filter = value,
                    28 => state.rect = value,
                    32 => state.palette = value,
                    _ => return Err(Fault::InvalidPacket(offset.into())),
                }
            }
            0x1e20 | 0x1e24 => self.factors[((offset - 0x1e20) / 4) as usize] = value,
            0x1e70 => self.texture.program = value,
            0x1d8c => self.clear_depth = value,
            0x1d90 => self.clear_color = value,
            0x1d94 => {
                let target = Target::new(self, mem, value & 3 != 0)?;
                let color_only = if self.shaders.replay && value == 0xf0 {
                    self.shaders.capture.take().and_then(|mut c| {
                        c.color_clear(self, &target, mem)?;
                        Some(c)
                    })
                } else {
                    None
                };
                target.clear(self, mem, value, pixels)?;
                if let Some(mut c) = color_only {
                    c.snapshot(mem);
                    self.shaders.capture = Some(c);
                } else if self.shaders.replay {
                    self.shaders.capture = super::replay::Capture::clear(self, &target, mem, value);
                }
            }
            0x1d98 => self.clear[0] = value,
            0x1d9c => self.clear[1] = value,
            _ => return Err(Fault::InvalidPacket(offset.into())),
        }
        Ok(())
    }
    fn array_vertex(&mut self, attributes: Attributes, budget: &mut usize) -> GuestResult<()> {
        for (n, attr) in attributes.data.into_iter().enumerate() {
            let Some(value) = attr else {
                continue;
            };
            self.transform.inputs()[n] = value;
            match n {
                0 => self.position = value,
                3 => self.diffuse = pack_color(value),
                9 => self.texcoord = Some(value),
                2 => (),
                _ if self.transform.programmable() => (),
                _ => return Err(Fault::Unsupported("unhandled fixed vertex array attribute")),
            }
        }
        self.vertex(budget)
    }
    fn vertex(&mut self, budget: &mut usize) -> GuestResult<()> {
        let tex = self.texcoord.unwrap_or([0., 0., 0., 1.]);
        let mut homogeneous = None;
        let (position, color, tex) = if self.transform.enabled() {
            self.transform.inputs()[0] = self.position;
            self.transform.inputs()[9] = tex;
            let color = self.transform.color();
            if self.shaders.capture.is_some() {
                let input = self.transform.inputs();
                let mut vertex = [0.; 16];
                vertex[..4].copy_from_slice(&input[0]);
                vertex[4..8].copy_from_slice(&color);
                vertex[8..12].copy_from_slice(&input[9]);
                vertex[12..].copy_from_slice(&input[2]);
                self.shaders.raw.push(vertex);
            }
            let out = self.transform.run(budget, color)?;
            let [x, y, z, w] = out[0];
            let [s, t, _, q] = out[9];
            let stq = if self.texture.program == 0 {
                [0., 0., 1.]
            } else {
                [s, t, q]
            };
            if !out[0].iter().chain(&stq).all(|n| n.is_finite()) || stq[2] <= 0. {
                return Err(Fault::Unsupported(
                    "nonfinite vertex or invalid texture divisor",
                ));
            }
            // Vertex programs write post-divide window coordinates. Keep W
            // for interpolation and reconstruct homogeneous clip inputs.
            // The fixed transform produces homogeneous coordinates directly.
            let xyzw = if self.transform.programmable() {
                [x * w, y * w, z * w, w]
            } else {
                out[0]
            };
            if !xyzw.iter().all(|n| n.is_finite()) {
                return Err(Fault::Unsupported("vertex projection overflow"));
            }
            let p = Position { xyzw, stq };
            homogeneous = Some(p);
            let projected = if p.outside() {
                [0., 0., 0., 1.]
            } else if self.transform.programmable() {
                out[0]
            } else {
                [xyzw[0] / w, xyzw[1] / w, xyzw[2] / w, w]
            };
            (projected, pack_color(out[3]), out[9])
        } else {
            (self.position, self.diffuse, tex)
        };
        let [x, y, z, w] = position;
        let [s, t, _, q] = tex;
        if self.texture.program != 0
            && (!w.is_finite()
                || w <= 0.
                || !s.is_finite()
                || !t.is_finite()
                || !q.is_finite()
                || q <= 0.)
        {
            return Err(Fault::Unsupported("Kelvin projective coordinates"));
        }
        if self.primitive == 0
            || self.vertices.len() >= 4096
            || !z.is_finite()
            || !(-8192.0..=8192.0).contains(&x)
            || !(-8192.0..=8192.0).contains(&y)
        {
            return Err(Fault::Unsupported("invalid or oversized Kelvin primitive"));
        }
        self.vertices.push(Submitted {
            homogeneous,
            raster: Vertex {
                x: (x * 16.).round() as i64,
                y: (y * 16.).round() as i64,
                z: z.clamp(0., 16777215.).round() as i64,
                color,
                stq: if self.texture.program == 0 {
                    [0., 0., 1.]
                } else {
                    [s, t, q].map(|n| f64::from(n) / f64::from(w))
                },
            },
        });
        Ok(())
    }
    fn finish(&mut self, mem: &mut XboxMemory, pixels: &mut usize) -> GuestResult<()> {
        let count = self.vertices.len();
        let triangles = match self.primitive {
            1 => count * 2,
            9 if count % 2 == 0 => count.saturating_sub(2),
            10 => count.saturating_sub(2),
            5 if count % 3 == 0 => count / 3,
            6 | 7 => count.saturating_sub(2),
            8 if count % 4 == 0 => count / 2,
            _ => return Err(Fault::Unsupported("incomplete Kelvin primitive")),
        };
        self.tests.validate(self)?;
        let mut target = Target::new(self, mem, self.depth_test || self.tests.stencil)?;
        target.fragment = Fragment::compile(self, mem, pixels)?;
        let vertices = &self.vertices;
        if self.cull
            && (!matches!(self.face, 0x404 | 0x405 | 0x408)
                || !matches!(self.winding, 0x900 | 0x901))
        {
            return Err(Fault::Unsupported("invalid face culling mode"));
        }
        let mut capture = self.shaders.capture.take();
        if triangles != 0 {
            let modules = self.shaders.prepare(
                &self.transform,
                target.fragment.as_ref().map(|f| &f.program),
            );
            if let Some(frame) = &mut capture {
                if frame
                    .begin(self, &target, mem, triangles, modules)
                    .is_none()
                {
                    capture = None;
                }
            }
        }
        for n in 0..triangles {
            if self.primitive == 1 {
                let submitted = vertices[n / 2];
                if submitted.outside() {
                    continue;
                }
                let point = submitted.raster;
                // Fixed point size in eighths of a pixel. Half a side in
                // sixteenths is the same integer. Preserve the supplied UV.
                let radius = i64::from(self.point_size.unwrap_or(8));
                let corners = if n % 2 == 0 {
                    [(-1, -1), (1, -1), (1, 1)]
                } else {
                    [(-1, -1), (1, 1), (-1, 1)]
                };
                let tri = corners.map(|(dx, dy)| Vertex {
                    x: point.x + dx * radius,
                    y: point.y + dy * radius,
                    ..point
                });
                if let Some(frame) = &mut capture {
                    frame.emit(tri, None);
                }
                target.triangle(self, mem, tri, pixels)?;
                self.triangles = self.triangles.wrapping_add(1);
                continue;
            }
            let indices = match self.primitive {
                5 => [3 * n, 3 * n + 1, 3 * n + 2],
                6 if n % 2 == 0 => [n, n + 1, n + 2],
                6 => [n + 1, n, n + 2],
                9 if n % 2 == 0 => [n, n + 1, n + 3],
                9 => [n - 1, n + 2, n + 1],
                7 | 10 => [0, n + 1, n + 2],
                _ => {
                    let a = (n / 2) * 4;
                    if n % 2 == 0 {
                        [a, a + 1, a + 2]
                    } else {
                        [a, a + 2, a + 3]
                    }
                }
            };
            let input = indices.map(|i| vertices[i]);
            let tri = input.map(|v| v.raster);
            if let Some(frame) = &mut capture {
                frame.emit(
                    tri,
                    self.transform
                        .enabled()
                        .then(|| indices.map(|i| self.shaders.raw[i])),
                );
            }
            if input.iter().any(|v| v.outside()) {
                clip::triangles(input, self.clip, |part| {
                    target.triangle(self, mem, part, pixels)
                })?;
            } else {
                target.triangle(self, mem, tri, pixels)?;
            }
            self.triangles = self.triangles.wrapping_add(1);
        }
        if let Some(frame) = &mut capture {
            frame.snapshot(mem);
        }
        self.shaders.capture = capture;
        self.shaders.raw.clear();
        self.primitive = 0;
        self.vertices.clear();
        Ok(())
    }
}
