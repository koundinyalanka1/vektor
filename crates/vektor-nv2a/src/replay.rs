//! Capture whole, self-contained frames for a host render pass. The scalar
//! renderer remains authoritative for all guest reads and state serialization.
use super::graph::{Kelvin, Vertex};
use super::raster::Target;
use std::sync::Arc;
use vektor_common::{HEIGHT, WIDTH};
use vektor_mem::XboxMemory;

const BYTES: usize = WIDTH * HEIGHT * 4;
pub type Modules = (Arc<[u32]>, Arc<[u32]>);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pipeline {
    pub depth: bool,
    /// Ordinal within the eight NV097 comparison operations.
    pub compare: u8,
    pub cull_front: bool,
    pub cull_back: bool,
    pub clockwise: bool,
    pub write: bool,
    pub blend: bool,
    pub material: usize,
}
pub struct Batch {
    pub pipeline: Pipeline,
    pub first: u32,
    pub count: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sampler {
    pub width: u32,
    pub height: u32,
    pub linear: bool,
    pub normalized: bool,
    pub wrap: [u32; 2],
}
pub struct Image {
    pub sampler: Sampler,
    pub pixels: Vec<[u8; 4]>,
}
pub struct Material {
    program: Vec<[u32; 4]>,
    fixed: bool,
    combiner: super::FinalCombiner,
    pub modules: Modules,
}
pub const FACTOR_BYTES: usize = std::mem::size_of::<[[f32; 4]; super::fragment::FACTORS]>();
/// A color clear after the last draw. Coordinates are native guest pixels.
pub struct ColorRect {
    pub area: [u32; 4],
    pub color: [f32; 4],
}
pub struct RenderPass {
    pub trailing_clears: Vec<ColorRect>,
    pub initial_color: Option<Vec<u8>>,
    pub clear: [f32; 4],
    pub depth: f32,
    pub vertices: Vec<[f32; 16]>,
    pub batches: Vec<Batch>,
    pub materials: Vec<Material>,
    pub image: Option<Image>,
    pub constants: Option<Box<super::vertex::Constants>>,
    pub factors: [[f32; 4]; super::fragment::FACTORS],
}
impl RenderPass {
    pub fn valid_modules(&self) -> bool {
        use super::vertex::VertexProgram;
        self.materials.iter().all(|m| {
            let program = if m.fixed {
                VertexProgram::fixed_matrix()
            } else if m.program.is_empty() {
                VertexProgram::screen()
            } else {
                let Ok(p) = VertexProgram::decode(&m.program) else {
                    return false;
                };
                if !p.replayable() {
                    return false;
                }
                p
            };
            *m.modules.0 == program.spirv() && *m.modules.1 == m.combiner.spirv()
        })
    }
    pub fn sampler(&self) -> Option<Sampler> {
        self.image.as_ref().map(|t| t.sampler)
    }
}
pub(super) struct Capture {
    targets: [u32; 2],
    stamps: [Vec<u64>; 2],
    initial_color: Option<Vec<u8>>,
    clear: u32,
    depth: u32,
    pass: Option<RenderPass>,
}

fn rgba(bytes: [u8; 4]) -> [f32; 4] {
    let [b, g, r, a] = bytes;
    [r, g, b, a].map(|v| f32::from(v) / 255.)
}
impl Capture {
    pub fn clear(g: &Kelvin, target: &Target, mem: &XboxMemory, flags: u32) -> Option<Self> {
        if flags & 3 != 3 || g.clear != [((WIDTH - 1) as u32) << 16, ((HEIGHT - 1) as u32) << 16] {
            return None;
        }
        let (color, depth) = target.full_frame()?;
        let depth = depth?;
        if (color.abs_diff(depth) as usize) < BYTES {
            return None;
        }
        // Depth-only clears preserve the prior target, including CPU stores.
        let initial_color = if flags & 0xf0 != 0xf0 {
            let mut bytes = mem
                .ram()
                .get(color as usize..color as usize + BYTES)?
                .to_vec();
            for a in bytes.iter_mut().skip(3).step_by(4) {
                *a = 255;
            }
            Some(bytes)
        } else {
            None
        };
        let mut capture = Self {
            initial_color,
            targets: [color, depth],
            clear: g.clear_color,
            depth: g.clear_depth,
            stamps: Default::default(),
            pass: None,
        };
        capture.snapshot(mem);
        Some(capture)
    }
    /// Accept split depth/color setup and trailing bitmap text. Check both
    /// surfaces before the scalar clear so it cannot conceal earlier writes.
    pub fn color_clear(&mut self, g: &Kelvin, t: &Target, mem: &XboxMemory) -> Option<()> {
        if t.full_frame()?.0 != self.targets[0] || !self.unchanged(mem) {
            return None;
        }
        let start = g.clear.map(|p| p & 0xfff);
        let end = g.clear.map(|p| ((p >> 16) & 0xfff) + 1);
        let [x, y] = start;
        let [right, bottom] = [end[0].min(WIDTH as u32), end[1].min(HEIGHT as u32)];
        if x >= right || y >= bottom {
            return Some(());
        }
        if let Some(pass) = &mut self.pass {
            if pass.trailing_clears.len() >= 4096 {
                return None;
            }
            let mut color = rgba(g.clear_color.to_le_bytes());
            color[3] = 1.;
            pass.trailing_clears.push(ColorRect {
                area: [x, y, right - x, bottom - y],
                color,
            });
        } else if [x, y, right, bottom] == [0, 0, WIDTH as u32, HEIGHT as u32] {
            self.clear = g.clear_color;
            self.initial_color = None;
        } else {
            return None;
        }
        Some(())
    }

    pub fn snapshot(&mut self, mem: &XboxMemory) {
        for (&base, versions) in self.targets.iter().zip(&mut self.stamps) {
            versions.clear();
            if let Some(data) = mem.physical_versions(base, BYTES) {
                versions.extend_from_slice(data);
            }
        }
    }
    fn unchanged(&self, mem: &XboxMemory) -> bool {
        self.targets
            .iter()
            .zip(&self.stamps)
            .all(|(&pa, s)| mem.physical_versions(pa, BYTES) == Some(s.as_slice()))
    }
    pub fn begin(
        &mut self,
        g: &Kelvin,
        t: &Target,
        mem: &XboxMemory,
        n: usize,
        modules: Option<Modules>,
    ) -> Option<()> {
        let (base, z) = t.full_frame()?;
        if base != self.targets[0]
            || z.is_some_and(|p| p != self.targets[1])
            || !self.unchanged(mem)
            || (g.transform.enabled() && g.primitive == 1)
            || g.color_mask.is_some_and(|mask| mask != u32::MAX)
            || g.depth_test && !(0x200..=0x207).contains(&g.depth_func)
            || g.tests.alpha
            || !g.tests.stencil_unconditional()
            || g.tests.logic
            || g.blend && (g.src != 0x302 || g.dst != 0x303 || g.equation != 0x8006)
        {
            return None;
        }
        let factors = g.combiners.uniforms(g.factors);
        let pass = self.pass.get_or_insert_with(|| RenderPass {
            trailing_clears: Vec::new(),
            initial_color: self.initial_color.take(),
            clear: rgba(self.clear.to_le_bytes()),
            depth: (self.depth >> 8) as f32 / 16777215.,
            vertices: Vec::new(),
            batches: Vec::new(),
            materials: vec![],
            image: None,
            constants: None,
            factors,
        });
        if !pass.trailing_clears.is_empty()
            || pass.vertices.len() + 3 * n > 65536
            || pass.batches.len() >= 1024
        {
            return None;
        }
        if pass.factors != factors {
            return None;
        }
        let code = if g.transform.enabled() {
            let (words, program) = g.transform.current_program()?;
            if !program.replayable() || g.shaders.raw.len() != g.vertex_count() {
                return None;
            }
            let constants = g.transform.constants();
            if let Some(earlier) = &pass.constants {
                if **earlier != *constants {
                    return None;
                }
            } else {
                pass.constants = Some(Box::new(*constants));
            }
            words
        } else {
            &[]
        };
        if let Some(texture) = t.fragment.as_ref().and_then(|f| f.image.as_ref()) {
            if texture.width > 512 || texture.height > 512 {
                return None;
            }
            let sampler = Sampler {
                width: texture.width as u32,
                height: texture.height as u32,
                linear: texture.linear,
                normalized: texture.normalized,
                wrap: texture.wrap,
            };
            if let Some(image) = &pass.image {
                if image.sampler != sampler || image.pixels != texture.pixels {
                    return None;
                }
            } else {
                pass.image = Some(Image {
                    sampler,
                    pixels: texture.pixels.clone(),
                });
            }
        }
        let combiner = g.combiners.program(g.final_words).ok()?;
        let fixed = g.transform.enabled() && !g.transform.programmable();
        let material = if let Some(i) = pass
            .materials
            .iter()
            .position(|m| m.fixed == fixed && m.program == code && m.combiner == combiner)
        {
            i
        } else {
            let next = pass.materials.len();
            if next >= 16 {
                return None;
            }
            pass.materials.push(Material {
                program: code.to_vec(),
                fixed,
                combiner,
                modules: modules?,
            });
            next
        };
        let cull = g.cull && g.primitive != 1;
        let pipeline = Pipeline {
            material,
            compare: if g.depth_test {
                (g.depth_func - 0x200) as u8
            } else {
                1
            },
            cull_front: cull && g.face != 0x405,
            cull_back: cull && g.face != 0x404,
            clockwise: cull && g.winding == 0x900,
            depth: g.depth_test,
            write: g.depth_test && g.depth_write,
            blend: g.blend,
        };
        let count = (3 * n) as u32;
        if let Some(prev) = pass.batches.last_mut().filter(|b| b.pipeline == pipeline) {
            prev.count += count;
        } else {
            pass.batches.push(Batch {
                pipeline,
                first: pass.vertices.len() as u32,
                count,
            });
        }
        Some(())
    }
    pub fn emit(&mut self, tri: [Vertex; 3], raw: Option<[[f32; 16]; 3]>) {
        let Some(pass) = &mut self.pass else {
            return;
        };
        if let Some(raw) = raw {
            pass.vertices.extend(raw);
            return;
        }
        for v in tri {
            let [r, g, b, a] = rgba(v.color);
            pass.vertices.push([
                v.x as f32 / 16.,
                v.y as f32 / 16.,
                v.z as f32,
                1.,
                r,
                g,
                b,
                a,
                v.stq[0] as f32,
                v.stq[1] as f32,
                0.,
                v.stq[2] as f32,
                0.,
                0.,
                0.,
                1.,
            ]);
        }
    }
    pub fn finish(
        &self,
        start: u32,
        pitch: u32,
        mem: &XboxMemory,
        prior: bool,
    ) -> Option<&RenderPass> {
        // The next back buffer may have reused the same depth surface.
        // Replay reconstructs depth from the original clear and every draw.
        // Only the selected color buffer must still match the guest image.
        if self.targets[0] != start
            || pitch != WIDTH as u32 * 4
            || (!prior
                && mem.physical_versions(self.targets[1], BYTES) != Some(self.stamps[1].as_slice()))
            || mem.physical_versions(start, BYTES) != Some(self.stamps[0].as_slice())
        {
            return None;
        }
        let pass = self.pass.as_ref()?;
        (pass
            .batches
            .last()
            .is_some_and(|b| b.first as usize + b.count as usize == pass.vertices.len()))
        .then_some(pass)
    }
}
