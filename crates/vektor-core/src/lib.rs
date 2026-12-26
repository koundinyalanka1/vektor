//! Single-owner machine shared by RetroArch and the headless runner.
#![forbid(unsafe_code)]
mod monitor;
pub mod probe;
use std::{io, path::Path};
use vektor_apu::Mixer;
use vektor_common::*;
use vektor_cpu::{BlockCache, Exit, X86Cpu};
use vektor_kernel::{Effect, KernelState};
use vektor_loader::Xbe;
use vektor_mem::{CpuBus, Device, Mmio, PAGE, RW, XboxMemory};
use vektor_nv2a::Nv2aState;

const SLICE: u32 = 4096;
const OP_CYCLES: u64 = 4;
const HLE_CYCLES: u64 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Monitor,
    Running,
    Halted,
    Faulted(Fault),
}

#[derive(Default)]
struct Devices {
    gpu: Nv2aState,
    mixer: Mixer,
    xid: [[u8; 20]; 4],
}
impl Mmio for Devices {
    fn read(&mut self, d: Device, va: u32) -> GuestResult<u32> {
        match d {
            Device::Nv2a => self.gpu.read(va),
            _ => Err(Fault::Mmio(va)),
        }
    }
    fn write(&mut self, d: Device, va: u32, value: u32) -> GuestResult<()> {
        match d {
            Device::Nv2a => self.gpu.write(va, value),
            _ => Err(Fault::Mmio(va)),
        }
    }
}

pub struct XboxCore {
    memory: XboxMemory,
    devices: Devices,
    cache: BlockCache,
    kernel: KernelState,
    cpu_clock: Clock,
    gpu_clock: Clock,
    state: State,
    video: Vec<u32>,
    audio: [i16; AUDIO_FRAMES * 2],
    frame: u64,
    last_eip: u32,
}
impl XboxCore {
    pub fn load(path: Option<&Path>, size: RamSize) -> io::Result<Self> {
        let data = path.map(vektor_loader::open).transpose()?;
        Self::boot(data.as_deref(), size)
    }
    pub fn boot(data: Option<&[u8]>, size: RamSize) -> io::Result<Self> {
        let mut memory = XboxMemory::new(size);
        let limit = size.bytes() as u32;
        let (state, cpu, slots, free, ceiling) = if let Some(bytes) = data {
            let image = Xbe::parse(bytes)?;
            let stack_bytes = image
                .stack
                .max(64 * 1024)
                .checked_next_multiple_of(PAGE as u32)
                .ok_or(io::Error::other("stack overflow"))?;
            let bottom = limit
                .checked_sub(stack_bytes)
                .ok_or(io::Error::other("stack exceeds RAM"))?;
            let end = image.base + image.size;
            if end + PAGE as u32 > bottom {
                return Err(io::Error::other("XBE overlaps stack"));
            }
            image.install(&mut memory).map_err(io::Error::other)?;
            let slots = image.imports(&memory).map_err(io::Error::other)?;
            vektor_kernel::link(&mut memory, &slots).map_err(io::Error::other)?;
            memory
                .map_image(bottom, stack_bytes, RW)
                .map_err(io::Error::other)?;
            (
                State::Running,
                X86Cpu::new(image.entry, limit - 16),
                slots,
                end,
                bottom - PAGE as u32,
            )
        } else {
            (State::Monitor, X86Cpu::default(), vec![], 0, limit)
        };
        Ok(Self {
            state,
            memory,
            devices: Devices::default(),
            cache: BlockCache::new(slots),
            last_eip: cpu.eip,
            kernel: KernelState::boot(cpu, free, ceiling),
            cpu_clock: Clock::default(),
            gpu_clock: Clock::default(),
            video: vec![0; WIDTH * HEIGHT],
            audio: [0; AUDIO_FRAMES * 2],
            frame: 0,
        })
    }
    pub fn reset(&mut self, mut replacement: Self) -> io::Result<()> {
        if self.memory.ram().len() != replacement.memory.ram().len() {
            return Err(io::Error::other("RAM size changed"));
        }
        std::mem::swap(&mut self.memory, &mut replacement.memory);
        // Reuse the original RAM address. The replacement has a fresh block cache.
        let old = std::mem::replace(self, replacement);
        self.memory.reset_from(old.memory);
        Ok(())
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn frames(&self) -> u64 {
        self.frame
    }
    pub fn cycles(&self) -> u64 {
        self.kernel.cycles
    }
    pub fn eip(&self) -> u32 {
        self.last_eip
    }
    pub fn decodes(&self) -> u64 {
        self.cache.decodes
    }
    pub fn video(&self) -> &[u32] {
        &self.video
    }
    pub fn audio(&self) -> &[i16] {
        &self.audio
    }
    pub fn ram(&self) -> &[u8] {
        self.memory.ram()
    }
    pub fn ram_ptr(&mut self) -> *mut u8 {
        self.memory.ram_ptr()
    }
    pub fn controller(&self, port: usize) -> Option<&[u8; 20]> {
        self.devices.xid.get(port)
    }
    pub fn run_frame(&mut self, pads: [Pad; 4]) -> GuestResult<()> {
        if let State::Faulted(e) = self.state {
            return Err(e);
        }
        let result = self.step(pads);
        if let Err(e) = result {
            self.state = State::Faulted(e);
            self.audio.fill(0);
            monitor::fault(&mut self.video, self.last_eip, e);
        }
        result
    }
    fn step(&mut self, pads: [Pad; 4]) -> GuestResult<()> {
        self.devices.xid = pads.map(Pad::xid);
        let end = self.kernel.cycles + self.cpu_clock.frame(CPU_HZ);
        if self.state == State::Running {
            self.execute_until(end)?
        }
        self.kernel
            .advance(&mut self.memory, end - self.kernel.cycles)?;
        self.devices.gpu.vblank(self.gpu_clock.frame(GPU_HZ));
        self.devices.mixer.frame(&mut self.audio);
        if self.state == State::Monitor {
            monitor::render(
                &mut self.video,
                pads[0],
                self.frame,
                self.memory.ram().len() >> 20,
            );
        } else {
            self.devices.gpu.scanout(&self.memory, &mut self.video)?;
        }
        self.frame += 1;
        Ok(())
    }
    fn execute_until(&mut self, end: u64) -> GuestResult<()> {
        while self.kernel.cycles < end {
            let now = self.kernel.cycles;
            let next = self.kernel.scheduler.deadline(now).unwrap_or(end).min(end);
            let budget = ((next - now) / OP_CYCLES).min(SLICE as u64) as u32;
            if budget == 0 {
                self.kernel.advance(&mut self.memory, next - now)?;
                continue;
            }
            let Some(mut t) = self.kernel.scheduler.next(now) else {
                self.kernel.advance(&mut self.memory, next - now)?;
                continue;
            };
            let mut bus = CpuBus {
                memory: &mut self.memory,
                devices: &mut self.devices,
            };
            let result = t.cpu.run(&mut bus, &mut self.cache, budget);
            self.last_eip = t.cpu.eip;
            let (used, exit) = result?;
            self.kernel
                .advance(&mut self.memory, used as u64 * OP_CYCLES)?;
            if let Exit::Kernel(n) = exit {
                // Also charge aliases reached via jump/ret so a loop of traps is bounded.
                self.kernel
                    .advance(&mut self.memory, HLE_CYCLES.min(end - self.kernel.cycles))?;
                match self.kernel.dispatch(n, &mut t, &self.memory)? {
                    Effect::Continue | Effect::Yield => (),
                    Effect::SleepUntil(deadline) => t.wake = deadline,
                    Effect::Display {
                        format,
                        pitch,
                        physical,
                    } => self.devices.gpu.configure(format, pitch, physical)?,
                    Effect::Halt => {
                        self.state = State::Halted;
                        break;
                    }
                }
            }
            self.kernel.scheduler.enqueue(t);
        }
        Ok(())
    }
}
