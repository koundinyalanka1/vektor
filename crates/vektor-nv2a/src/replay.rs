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
    pub write: bool,
    pub blend: bool,
}
pub struct Batch {
    pub pipeline: Pipeline,
    pub first: u32,
    pub count: u32,
}
pub struct RenderPass {
    pub clear: [f32; 4],
    pub depth: f32,
    pub vertices: Vec<[f32; 12]>,
    pub batches: Vec<Batch>,
    pub modules: Modules,
}
impl RenderPass {
    pub fn valid_modules(&self) -> bool {
        use super::{FinalCombiner, vertex::VertexProgram};
        *self.modules.0 == VertexProgram::screen().spirv()
            && *self.modules.1 == FinalCombiner::decode([4, 0x1400]).unwrap().spirv()
    }
}
pub(super) struct Capture {
    targets: [u32; 2],
    stamps: [Vec<u64>; 2],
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
        if flags & 0xf3 != 0xf3
            || g.clear != [((WIDTH - 1) as u32) << 16, ((HEIGHT - 1) as u32) << 16]
        {
            return None;
        }
        let (color, depth) = target.full_frame()?;
        let depth = depth?;
        if (color.abs_diff(depth) as usize) < BYTES {
            return None;
        }
        let mut capture = Self {
            targets: [color, depth],
            clear: g.clear_color,
            depth: g.clear_depth,
            stamps: Default::default(),
            pass: None,
        };
        capture.snapshot(mem);
        Some(capture)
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
            || g.cull
            || g.transform.enabled()
            || g.texture.program != 0
            || !matches!(g.final_words, None | Some([4, 0x1400]))
            || g.color_mask.is_some_and(|mask| mask != u32::MAX)
            || g.depth_test && g.depth_func != 0x201
            || g.blend && (g.src != 0x302 || g.dst != 0x303)
        {
            return None;
        }
        let pass = self.pass.get_or_insert(RenderPass {
            clear: rgba(self.clear.to_le_bytes()),
            depth: (self.depth >> 8) as f32 / 16777215.,
            vertices: Vec::new(),
            batches: Vec::new(),
            modules: modules?,
        });
        if pass.vertices.len() + 3 * n > 65536 || pass.batches.len() >= 1024 {
            return None;
        }
        let pipeline = Pipeline {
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
    pub fn emit(&mut self, tri: [Vertex; 3]) {
        let Some(pass) = &mut self.pass else {
            return;
        };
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
                0.,
                0.,
                0.,
                1.,
            ]);
        }
    }
    pub fn finish(&self, start: u32, pitch: u32, mem: &XboxMemory) -> Option<&RenderPass> {
        if self.targets[0] != start || pitch != WIDTH as u32 * 4 || !self.unchanged(mem) {
            return None;
        }
        self.pass.as_ref()
    }
}
