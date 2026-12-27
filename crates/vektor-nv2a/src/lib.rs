//! Software scanout, PCRTC, PFIFO DMA and a scalar NV097 reference renderer.
#![forbid(unsafe_code)]
mod array;
mod blit;
mod cache;
mod clip;
pub use cache::ShaderStats;
mod dac;
mod dma;
mod fragment;
pub use fragment::FinalCombiner;
mod graph;
mod master;
#[cfg(test)]
#[path = "tests.rs"]
mod pipeline_tests;
mod pixel;
mod raster;
pub mod replay;
mod setup;
mod spirv;
mod texture;
pub mod vertex;
use vektor_common::{Fault, GuestResult, HEIGHT, WIDTH};
use vektor_mem::XboxMemory;

const START: u32 = 0xfd60_0800;
const INTR: u32 = 0xfd60_0100;
const ENABLE: u32 = 0xfd60_0140;
pub const LIN_X8R8G8B8: u32 = 0x1e;
pub const LIN_A8R8G8B8: u32 = 0x12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Method {
    pub subchannel: u8,
    pub offset: u16,
    pub data: u32,
}
#[derive(Default)]
pub struct PfifoCommandProcessor {
    pending: u16,
    channel: u8,
    offset: u16,
    increment: bool,
}
impl PfifoCommandProcessor {
    /// Incrementing and non-incrementing packets may straddle successive DMA submissions.
    /// Branch/call/return headers require the DMA walker, and are rejected here.
    pub fn word(&mut self, value: u32) -> GuestResult<Option<Method>> {
        if self.pending == 0 {
            let count = ((value >> 18) & 0x7ff) as u16;
            let start = (value & 0x1ffc) as u16;
            let increase = value & (1 << 30) == 0;
            if value & 0xa003_0003 != 0 || (increase && start + count * 4 > 0x2000) {
                return Err(Fault::InvalidPacket(value));
            }
            self.pending = count;
            self.channel = ((value >> 13) & 7) as u8;
            self.offset = start;
            self.increment = increase;
            Ok(None)
        } else {
            let method = Method {
                subchannel: self.channel,
                offset: self.offset,
                data: value,
            };
            if self.increment {
                self.offset += 4
            }
            self.pending -= 1;
            Ok(Some(method))
        }
    }
}
/// Backend-neutral triangles. Pipelines and texture bindings are resolved by PGRAPH.
pub struct Draw<'a> {
    pub pipeline_key: u64,
    pub indices: &'a [u32],
    pub vertex_bytes: &'a [u8],
}
pub trait RendererBackend {
    fn submit(&mut self, draw: Draw<'_>) -> GuestResult<()>;
    fn flush(&mut self, memory: &mut XboxMemory) -> GuestResult<()>;
    fn context_lost(&mut self);
}
pub fn expand_quads(input: &[u32]) -> GuestResult<Vec<u32>> {
    let quads = input.chunks_exact(4);
    if !quads.remainder().is_empty() {
        return Err(Fault::Unsupported("incomplete quad"));
    }
    let mut out = Vec::with_capacity(quads.len() * 6);
    for q in quads {
        out.extend_from_slice(&[q[0], q[1], q[2], q[0], q[2], q[3]])
    }
    Ok(out)
}

#[derive(Default)]
pub struct Nv2aState {
    pub fifo: PfifoCommandProcessor,
    dma: dma::Dma,
    copies: blit::Engines,
    graph: graph::Kelvin,
    pub cycles: u64,
    start: u32,
    pitch: u32,
    intr: u32,
    enable: u32,
    ramp: dac::Ramp,
    master: master::Master,
    setup: setup::Setup,
}
vektor_common::state_fields!(
    PfifoCommandProcessor {
        pending,
        channel,
        offset,
        increment
    },
    |s| s.pending <= 2047
        && s.channel < 8
        && s.offset % 4 == 0
        && s.offset <= 0x2000
        && (s.pending == 0
            || s.offset < 0x2000 && (!s.increment || s.offset + s.pending * 4 <= 0x2000))
);
vektor_common::state_fields!(Nv2aState {
    fifo,
    dma,
    copies,
    graph,
    cycles,
    start,
    pitch,
    intr,
    enable,
    ramp,
    master,
    setup
});

impl Nv2aState {
    pub fn set_shader_cache(&mut self, directory: Option<&std::path::Path>) -> std::io::Result<()> {
        self.graph.shaders = directory
            .map(cache::Shaders::open)
            .transpose()?
            .unwrap_or_default();
        Ok(())
    }
    pub fn begin_host_frame(&mut self) {
        self.graph.decoded = Default::default();
        // The display controller can present the preceding buffer while
        // PGRAPH renders a new one. Bound retention to one completed frame.
        self.graph.shaders.previous = self.graph.shaders.capture.take();
    }
    pub fn enable_replay(&mut self, enabled: bool) {
        self.graph.shaders.replay = enabled;
        self.graph.shaders.capture = None;
        self.begin_host_frame();
    }
    pub fn render_pass(&self, mem: &XboxMemory) -> Option<&replay::RenderPass> {
        // Custom DAC curves require the corrected scanout image.
        if !self.ramp.identity() {
            return None;
        }
        let shaders = &self.graph.shaders;
        shaders
            .capture
            .as_ref()
            .and_then(|c| c.finish(self.start, self.pitch, mem, false))
            .or_else(|| {
                shaders
                    .previous
                    .as_ref()?
                    .finish(self.start, self.pitch, mem, true)
            })
    }
    pub fn shader_stats(&self) -> ShaderStats {
        self.graph.shaders.stats
    }
    pub fn inherit_host_resources(&mut self, previous: &mut Self) {
        self.graph.shaders = std::mem::take(&mut previous.graph.shaders);
        self.graph.shaders.vblank();
        self.graph.shaders.capture = None;
        self.begin_host_frame();
    }
    pub fn triangles(&self) -> u64 {
        self.graph.triangles
    }
    pub fn configure(&mut self, format: u32, pitch: u32, physical: u32) -> GuestResult<()> {
        if !matches!(format, LIN_X8R8G8B8 | LIN_A8R8G8B8)
            || pitch < WIDTH as u32 * 4
            || pitch % 4 != 0
        {
            return Err(Fault::Display);
        }
        self.start = physical;
        self.pitch = pitch;
        Ok(())
    }
    pub fn read(&self, va: u32) -> GuestResult<u32> {
        let m = &self.master;
        let t = &m.timer;
        match va {
            0xfd00_0100 => Ok(self.interrupt_sources()),
            0xfd00_1218 => Ok(0), // No expansion ROM
            0xfd00_0140 => Ok(m.irq_mode),
            0xfd00_0200 => Ok(m.engines),
            0xfd00_8100 => Ok(m.video_intr),
            0xfd00_8140 => Ok(m.video_enable),
            0xfd00_9100 => Ok(t.pending.into()),
            0xfd00_9140 => Ok(t.enabled.into()),
            0xfd00_9200 => Ok(t.num.into()),
            0xfd00_9210 => Ok(t.den.into()),
            0xfd00_9400 => Ok((t.time << 5) as u32),
            0xfd00_9410 => Ok((t.time >> 27) as u32),
            0xfd00_9420 => Ok(t.alarm),
            0xfd10_0200 => Ok(m.framebuffer[0]),
            0xfd10_0204 => Ok(m.framebuffer[1]),
            0xfd40_0100 => Ok(m.graph_intr),
            0xfd40_0140 => Ok(m.graph_enable),
            0xfd40_0700 => Ok(u32::from(self.pending())),
            0xfd68_0500 => Ok(0x0e01),
            START => Ok(self.start),
            INTR => Ok(self.intr),
            ENABLE => Ok(self.enable),
            _ if setup::Setup::handles(va) => Ok(self.setup.read(va)),
            _ => self.dma.read(va, &self.fifo),
        }
    }
    pub fn write(&mut self, va: u32, v: u32) -> GuestResult<()> {
        let m = &mut self.master;
        let t = &mut m.timer;
        match va {
            0xfd00_0140 => m.irq_mode = v & 3,
            0xfd00_0200 => m.engines = v,
            0xfd00_8100 => m.video_intr &= !v,
            0xfd00_8140 => m.video_enable = v,
            0xfd00_9100 => t.pending &= v & 1 == 0,
            0xfd00_9140 => t.enabled = v & 1 != 0,
            0xfd00_9200 => t.ratio(v as u16, t.den),
            0xfd00_9210 => t.ratio(t.num, v as u16),
            0xfd00_9400 => t.time = (t.time & !0x7ffffff) | u64::from(v >> 5),
            0xfd00_9410 => t.time = (t.time & 0x7ffffff) | (u64::from(v & 0x1fffffff) << 27),
            0xfd00_9420 => {
                t.alarm = v & !31;
                t.armed = true;
            }
            0xfd10_0200 => m.framebuffer[0] = v,
            0xfd10_0204 => m.framebuffer[1] = v,
            0xfd40_0100 => {
                m.graph_intr &= !v;
                if v & 0x10_0000 != 0 {
                    self.setup.write(0xfd40_0108, 0)?;
                }
            }
            0xfd40_0140 => m.graph_enable = v,
            START => {
                self.start = v;
                if self.pitch == 0 {
                    self.pitch = WIDTH as u32 * 4
                }
            }
            INTR => self.intr &= !v,
            ENABLE => self.enable = v & 1,
            _ if setup::Setup::handles(va) => return self.setup.write(va, v),
            _ => return self.dma.write(va, v, &mut self.fifo),
        }
        Ok(())
    }
    pub fn irq(&self) -> bool {
        self.master.irq_mode & 1 != 0 && self.interrupt_sources() != 0
    }
    pub fn vblank(&mut self, elapsed: u64) -> bool {
        self.dma.vblank();
        self.graph.shaders.vblank();
        self.cycles += elapsed;
        self.intr |= 1;
        self.irq()
    }
    pub fn scanout(&self, mem: &XboxMemory, pixels: &mut [u32]) -> GuestResult<()> {
        if self.pitch == 0 {
            return Ok(());
        }
        let end =
            u64::from(self.start) + (HEIGHT as u64 - 1) * u64::from(self.pitch) + WIDTH as u64 * 4;
        if end > mem.ram().len() as u64 || pixels.len() != WIDTH * HEIGHT {
            return Err(Fault::Display);
        }
        for (y, row) in pixels.chunks_exact_mut(WIDTH).enumerate() {
            let offset = self.start as usize + y * self.pitch as usize;
            for (pixel, bytes) in row.iter_mut().zip(mem.ram()[offset..].chunks_exact(4)) {
                *pixel = u32::from_le_bytes(bytes.try_into().unwrap()) & 0x00ff_ffff;
            }
        }
        self.ramp.apply(pixels);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packet_boundaries() {
        let mut fifo = PfifoCommandProcessor::default();
        for repeat in [false, true] {
            let header = ((repeat as u32) << 30) | (2 << 18) | (5 << 13) | 0x100;
            assert_eq!(fifo.word(header), Ok(None));
            assert_eq!(
                fifo.word(0xdeadbeef),
                Ok(Some(Method {
                    subchannel: 5,
                    offset: 0x100,
                    data: 0xdeadbeef
                }))
            );
            assert_eq!(
                fifo.word(2).unwrap().unwrap().offset,
                if repeat { 0x100 } else { 0x104 }
            );
        }
        for bad in [1, 2, 0x20000000, 0x80000000, 0x20000, (2 << 18) | 0x1ffc] {
            assert!(fifo.word(bad).is_err())
        }
        assert_eq!(expand_quads(&[0, 1, 2, 3]).unwrap(), [0, 1, 2, 0, 2, 3]);
    }
    #[test]
    fn vblank_acknowledgement() {
        let mut gpu = Nv2aState::default();
        gpu.write(ENABLE, 1).unwrap();
        assert!(gpu.vblank(1));
        assert_eq!(gpu.read(INTR), Ok(1));
        gpu.write(INTR, 1).unwrap();
        assert_eq!(gpu.read(INTR), Ok(0));
    }
}
