//! Single-owner machine shared by RetroArch and the headless runner.
#![forbid(unsafe_code)]
mod checkpoint;
pub mod inspect;
mod monitor;
mod ohci;
mod ports;
pub mod prism;
pub mod probe;
use std::{
    collections::VecDeque,
    io,
    path::Path,
    time::{Duration, Instant},
};
use vektor_apu::{Mixer, aci::Aci};
use vektor_common::*;
use vektor_cpu::{BlockCache, Exit, OP_CYCLES, X86Cpu};
use vektor_kernel::{Effect, KernelState};
use vektor_loader::{Media, Xbe};
use vektor_mem::{CpuBus, Device, Mmio, PAGE, RW, XboxMemory};
use vektor_nv2a::Nv2aState;
pub use vektor_nv2a::{ShaderStats, replay};

const SLICE: u32 = 4096;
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
    aci: Aci,
    apu: vektor_apu::voice::Apu,
    xid: [[u8; 20]; 4],
    usb: ohci::Ohci,
    ports: ports::Ports,
}
impl Devices {
    fn irq_lines(&self) -> u16 {
        (u16::from(self.usb.irq()) << 1)
            | (u16::from(self.gpu.irq()) << 3)
            | (u16::from(self.aci.irq()) << 6)
    }
}
impl Mmio for Devices {
    fn io_read(&mut self, port: u16, n: usize) -> GuestResult<u32> {
        self.ports.read(port, n, self.irq_lines())
    }
    fn io_write(&mut self, port: u16, n: usize, value: u32) -> GuestResult<()> {
        self.ports.write(port, n, value)
    }
    fn pending_irq(&self) -> Option<u8> {
        self.ports.vector(self.irq_lines())
    }
    fn acknowledge_irq(&mut self) {
        self.ports.acknowledge(self.irq_lines())
    }
    fn device_work(&self) -> bool {
        self.gpu.pending()
    }
    fn read_bytes(&self, d: Device, va: u32, out: &mut [u8]) -> GuestResult<()> {
        match d {
            Device::Nv2a if matches!(va, ports::GPU_START..=ports::GPU_END) => {
                self.ports.gpu_read(va, out)
            }
            Device::Nv2a => self.gpu.read_bytes(va, out),
            Device::Aci => self.aci.read(va, out),
            _ => Err(Fault::Mmio(va)),
        }
    }
    fn write_bytes(&mut self, d: Device, va: u32, data: &[u8]) -> GuestResult<()> {
        match d {
            Device::Nv2a if matches!(va, ports::GPU_START..=ports::GPU_END) => {
                self.ports.gpu_write(va, data)
            }
            Device::Nv2a => self.gpu.write_bytes(va, data),
            Device::Aci => self.aci.write(va, data),
            _ => Err(Fault::Mmio(va)),
        }
    }
    fn read(&mut self, d: Device, va: u32) -> GuestResult<u32> {
        match d {
            Device::Apu => self.apu.read(va),
            Device::Nv2a if matches!(va, ports::GPU_START..=ports::GPU_END) => {
                let mut out = [0; 4];
                self.ports.gpu_read(va, &mut out)?;
                Ok(u32::from_le_bytes(out))
            }
            Device::Nv2a => self.gpu.read(va),
            Device::Ohci => self.usb.read(va),
            Device::Aci => {
                let mut bytes = [0; 4];
                self.aci.read(va, &mut bytes)?;
                Ok(u32::from_le_bytes(bytes))
            }
        }
    }
    fn write(&mut self, d: Device, va: u32, value: u32) -> GuestResult<()> {
        match d {
            Device::Apu => self.apu.write(va, value),
            Device::Nv2a if matches!(va, ports::GPU_START..=ports::GPU_END) => {
                self.ports.gpu_write(va, &value.to_le_bytes())
            }
            Device::Nv2a => self.gpu.write(va, value),
            Device::Ohci => self.usb.write(va, value),
            Device::Aci => self.aci.write(va, &value.to_le_bytes()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelCall {
    pub frame: u64,
    pub cycles: u64,
    pub thread: u32,
    pub ordinal: u16,
    pub name: &'static str,
    pub result: Result<Effect, Fault>,
    /// None for failed, non-returning or blocked calls.
    pub eax: Option<u32>,
}
/// Optional wall times for one host frame. Never used for guest scheduling.
#[derive(Default, Debug, Clone, Copy)]
pub struct FrameProfile {
    pub cpu: Duration,
    pub kernel: Duration,
    pub gpu: Duration,
    pub scanout: Duration,
    pub instructions: u64,
    pub calls: u64,
}
pub struct XboxCore {
    executable: Option<u64>,
    trace: Option<VecDeque<KernelCall>>,
    memory: XboxMemory,
    devices: Devices,
    cache: BlockCache,
    kernel: KernelState,
    cpu_clock: Clock,
    gpu_clock: Clock,
    state: State,
    video: Vec<u32>,
    audio: [i16; AUDIO_FRAMES * 2],
    audio_position: usize,
    frame: u64,
    last_eip: u32,
}
impl XboxCore {
    pub fn load(path: Option<&Path>, size: RamSize) -> io::Result<Self> {
        Self::load_with_saves(path, size, None)
    }
    pub fn load_with_saves(
        path: Option<&Path>,
        size: RamSize,
        save: Option<&Path>,
    ) -> io::Result<Self> {
        if let Some(path) = path {
            let (data, media) = Media::load(path)?;
            Self::from_image(Some(&data), size, Some(media), save)
        } else {
            Self::boot(None, size)
        }
    }
    pub fn boot(data: Option<&[u8]>, size: RamSize) -> io::Result<Self> {
        Self::from_image(data, size, None, None)
    }
    fn from_image(
        data: Option<&[u8]>,
        size: RamSize,
        media: Option<Media>,
        save: Option<&Path>,
    ) -> io::Result<Self> {
        let mut memory = XboxMemory::new(size);
        let mut limit = size.bytes() as u32;
        let (state, cpu, slots, free, ceiling, image, title) = if let Some(bytes) = data {
            let image = Xbe::parse(bytes)?;
            let stack_bytes = image
                .stack
                .max(64 * 1024)
                .checked_next_multiple_of(PAGE as u32)
                .ok_or(io::Error::other("stack overflow"))?;
            image.install(&mut memory).map_err(io::Error::other)?;
            let slots = image.imports(&memory).map_err(io::Error::other)?;
            if slots.iter().any(|&(_, ordinal)| ordinal == 168) {
                limit -= vektor_mem::INSTANCE_SIZE;
                memory.map_instances().map_err(io::Error::other)?;
            }
            let bottom = limit
                .checked_sub(stack_bytes)
                .ok_or(io::Error::other("stack exceeds RAM"))?;
            let end = image.base + image.size;
            if end + PAGE as u32 > bottom {
                return Err(io::Error::other("XBE overlaps stack"));
            }
            vektor_kernel::link(&mut memory, &slots).map_err(io::Error::other)?;
            memory
                .map_image(bottom, stack_bytes, RW)
                .map_err(io::Error::other)?;
            let title = image
                .certificate
                .as_ref()
                .map(|c| c.title_id)
                .filter(|&id| id != 0)
                .unwrap_or_else(|| {
                    bytes.iter().fold(0x811c9dc5u32, |a, &v| {
                        (a ^ u32::from(v)).wrapping_mul(0x01000193)
                    })
                });
            (
                State::Running,
                X86Cpu::new(image.entry, limit - 16),
                slots,
                end,
                bottom - PAGE as u32,
                Some(image),
                title,
            )
        } else {
            (State::Monitor, X86Cpu::default(), vec![], 0, limit, None, 0)
        };
        let last_eip = cpu.eip;
        let mut kernel = KernelState::boot(cpu, free, ceiling);
        if let Some(image) = image {
            kernel
                .prepare_main(
                    &mut memory,
                    image.tls.as_ref(),
                    ceiling + PAGE as u32,
                    limit,
                )
                .map_err(io::Error::other)?;
            kernel
                .install_sections(&mut memory, &image)
                .map_err(io::Error::other)?;
            kernel.mount(media, save.map(Path::to_path_buf), title);
        }
        Ok(Self {
            executable: data.map(checkpoint::fingerprint),
            trace: None,
            state,
            memory,
            devices: Devices::default(),
            cache: BlockCache::new(slots),
            last_eip,
            kernel,
            cpu_clock: Clock::default(),
            gpu_clock: Clock::default(),
            video: vec![0; WIDTH * HEIGHT],
            audio: [0; AUDIO_FRAMES * 2],
            audio_position: 0,
            frame: 0,
        })
    }
    pub fn quick_reboot_requested(&self) -> bool {
        self.state == State::Halted && self.kernel.quick_reboot_requested()
    }
    pub fn reset(&mut self, replacement: Self) -> io::Result<()> {
        self.replace_machine(replacement, true)
    }
    fn replace_machine(&mut self, mut replacement: Self, reset: bool) -> io::Result<()> {
        if self.memory.ram().len() != replacement.memory.ram().len() {
            return Err(io::Error::other("RAM size changed"));
        }
        if reset
            && self.quick_reboot_requested()
            && self.executable.is_some()
            && self.executable == replacement.executable
        {
            replacement
                .kernel
                .inherit_persistent(&self.kernel, &mut replacement.memory, &self.memory)
                .map_err(io::Error::other)?;
        }
        replacement.cache.fast_fpu = self.cache.fast_fpu;
        replacement.devices.apu.dsp_enabled = self.devices.apu.dsp_enabled;
        replacement
            .devices
            .gpu
            .inherit_host_resources(&mut self.devices.gpu);
        std::mem::swap(&mut self.memory, &mut replacement.memory);
        // Reuse the original RAM address. The replacement has a fresh block cache.
        let old = std::mem::replace(self, replacement);
        self.memory.reset_from(old.memory);
        Ok(())
    }
    /// Make the optional, read-only vektor/C tree visible to guest mounts.
    pub fn set_system_directory(&mut self, root: Option<&Path>) -> io::Result<()> {
        self.kernel.set_system_directory(root)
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
    /// One execution policy shared by every guest thread.
    pub fn set_fast_fpu(&mut self, enabled: bool) {
        self.cache.fast_fpu = enabled;
    }
    pub fn set_dsp(&mut self, enabled: bool) {
        self.devices.apu.dsp_enabled = enabled;
    }
    pub fn decodes(&self) -> u64 {
        self.cache.decodes
    }
    pub fn chains(&self) -> u64 {
        self.cache.chains
    }
    pub fn take_debug_log(&mut self) -> Vec<String> {
        self.kernel.take_debug_log()
    }
    pub fn enable_kernel_trace(&mut self) {
        self.trace = Some(VecDeque::with_capacity(256))
    }
    pub fn take_kernel_trace(&mut self) -> impl Iterator<Item = KernelCall> + '_ {
        self.trace.iter_mut().flat_map(|q| q.drain(..))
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
    pub fn connect_controller(&mut self, port: usize, connected: bool) {
        self.devices.usb.connect(port, connected);
    }
    /// Motor strengths by front-panel port, left then right.
    pub fn rumble(&self) -> [[u16; 2]; 4] {
        if matches!(self.state, State::Running) {
            self.devices.usb.motors()
        } else {
            [[0; 2]; 4]
        }
    }
    /// USB0 drives IRQ1 on the guest interrupt controller.
    pub fn usb_irq(&self) -> bool {
        self.devices.usb.irq()
    }
    pub fn set_shader_cache(&mut self, root: Option<&Path>) -> io::Result<()> {
        self.devices.gpu.set_shader_cache(root)
    }
    pub fn enable_replay(&mut self, enabled: bool) {
        self.devices.gpu.enable_replay(enabled);
    }
    pub fn widescreen(&self) -> bool {
        self.kernel.widescreen()
    }
    pub fn render_pass(&self) -> Option<&replay::RenderPass> {
        if self.kernel.video_blank() || !matches!(self.state, State::Running | State::Halted) {
            return None;
        }
        self.devices.gpu.render_pass(&self.memory)
    }
    pub fn shader_stats(&self) -> ShaderStats {
        self.devices.gpu.shader_stats()
    }
    pub fn gpu_work(&self) -> (u64, u64) {
        (self.devices.gpu.dma_words(), self.devices.gpu.triangles())
    }
    pub fn aci_irq(&self) -> bool {
        self.devices.aci.irq()
    }
    pub fn run_frame(&mut self, pads: [Pad; 4]) -> GuestResult<()> {
        self.run_frame_with_profile(pads, None)
    }
    pub fn run_frame_with_profile(
        &mut self,
        pads: [Pad; 4],
        mut profile: Option<&mut FrameProfile>,
    ) -> GuestResult<()> {
        if let Some(p) = &mut profile {
            **p = FrameProfile::default();
        }
        if let State::Faulted(e) = self.state {
            return Err(e);
        }
        let result = self.step(pads, profile);
        if let Err(e) = result {
            self.state = State::Faulted(e);
            self.audio.fill(0);
            monitor::fault(&mut self.video, self.last_eip, e);
        }
        result
    }
    fn step(&mut self, pads: [Pad; 4], mut profile: Option<&mut FrameProfile>) -> GuestResult<()> {
        self.devices.gpu.begin_host_frame();
        self.devices.xid = pads.map(Pad::xid);
        self.devices.mixer.frame(&mut self.audio);
        self.audio_position = 0;
        let end = self.kernel.cycles + self.cpu_clock.frame(CPU_HZ);
        if self.state == State::Running {
            self.execute_until(end, profile.as_deref_mut())?
        }
        self.kernel
            .advance(&mut self.memory, end - self.kernel.cycles)?;
        if self.state == State::Running {
            self.kernel.service_io(&mut self.memory)?;
        }
        self.devices
            .usb
            .advance(end, &mut self.memory, &self.devices.xid);
        self.service_audio(end)?;
        self.service_gpu(profile.as_deref_mut())?;
        let started = profile.as_ref().map(|_| Instant::now());
        self.devices.gpu.advance_timer(end);
        self.devices.gpu.vblank(self.gpu_clock.frame(GPU_HZ));
        if self.state == State::Monitor {
            monitor::render(
                &mut self.video,
                pads[0],
                self.frame,
                self.memory.ram().len() >> 20,
            );
        } else if self.kernel.video_blank() {
            self.video.fill(0);
        } else {
            self.devices.gpu.scanout(&self.memory, &mut self.video)?;
        }
        if let (Some(p), Some(t)) = (profile, started) {
            p.scanout = t.elapsed();
        }
        self.frame += 1;
        Ok(())
    }
    // MCPX works in quanta of 32 stereo frames. Derive deadlines from the
    // absolute sample index so rounding never accumulates across video frames.
    fn service_audio(&mut self, now: u64) -> GuestResult<Option<u64>> {
        use vektor_apu::voice::QUANTUM;
        while self.audio_position < AUDIO_FRAMES {
            let next = self.audio_position + QUANTUM;
            let samples = u128::from(self.frame) * AUDIO_FRAMES as u128 + next as u128;
            let deadline = (samples * u128::from(CPU_HZ) / AUDIO_HZ as u128) as u64;
            if now < deadline {
                return Ok(
                    (self.devices.aci.running() || self.devices.apu.running()).then_some(deadline)
                );
            }
            let out = &mut self.audio[2 * self.audio_position..2 * next];
            for &(pa, value) in self.devices.apu.mix(self.memory.ram(), out)? {
                self.memory.write_phys(pa, &value.to_le_bytes())?;
            }
            self.devices.aci.mix(self.memory.ram(), out);
            self.audio_position = next;
        }
        Ok(None)
    }
    fn service_gpu(&mut self, profile: Option<&mut FrameProfile>) -> GuestResult<()> {
        let started = profile.as_ref().map(|_| Instant::now());
        self.devices.gpu.service(&mut self.memory)?;
        if let (Some(p), Some(t)) = (profile, started) {
            p.gpu += t.elapsed();
        }
        Ok(())
    }
    fn execute_until(
        &mut self,
        end: u64,
        mut profile: Option<&mut FrameProfile>,
    ) -> GuestResult<()> {
        while self.kernel.cycles < end {
            let now = self.kernel.cycles;
            self.devices.gpu.advance_timer(now);
            self.kernel.service_io(&mut self.memory)?;
            self.devices
                .usb
                .advance(now, &mut self.memory, &self.devices.xid);
            let usb = self.devices.usb.deadline().unwrap_or(end);
            let sound = self.service_audio(now)?.unwrap_or(end);
            let next = self
                .kernel
                .scheduler
                .deadline(now)
                .unwrap_or(end)
                .min(self.kernel.timer_deadline().unwrap_or(end))
                .min(self.kernel.io_deadline().unwrap_or(end))
                .min(self.devices.gpu.timer_deadline().unwrap_or(end))
                .min(usb)
                .min(sound)
                .min(end);
            let budget = ((next - now) / OP_CYCLES).min(SLICE as u64) as u32;
            if budget == 0 {
                self.kernel.advance(&mut self.memory, next - now)?;
                continue;
            }
            self.kernel.sample_interrupts(self.devices.irq_lines());
            let Some((mut t, borrowed)) = self.kernel.next_slice() else {
                self.kernel.advance(&mut self.memory, next - now)?;
                continue;
            };
            if t.cpu.interruptible() {
                self.kernel
                    .start_raised_callback(&mut t, &mut self.memory)?;
            }
            self.kernel.start_apc(&mut t, &mut self.memory)?;
            let mut bus = CpuBus::new(&mut self.memory, &mut self.devices);
            // Guest TSC includes sleep, idle and other threads' elapsed cycles.
            t.cpu.tsc = now;
            let started = profile.as_ref().map(|_| Instant::now());
            let result = t.cpu.run(&mut bus, &mut self.cache, budget);
            self.last_eip = t.cpu.eip;
            let (used, exit) = result?;
            if let (Some(p), Some(start)) = (&mut profile, started) {
                p.cpu += start.elapsed();
                p.instructions += u64::from(used);
            }
            self.kernel
                .advance(&mut self.memory, used as u64 * OP_CYCLES)?;
            if let Exit::Idle = exit {
                self.kernel
                    .advance(&mut self.memory, next - self.kernel.cycles)?;
            }
            if let Exit::CallbackReturn = exit {
                self.kernel.finish_callback(&mut t, &mut self.memory)?;
            }
            if let Exit::Device = exit {
                self.service_gpu(profile.as_deref_mut())?;
            }
            if let Exit::Kernel(n) = exit {
                // Also charge aliases reached via jump/ret so a loop of traps is bounded.
                self.kernel
                    .advance(&mut self.memory, HLE_CYCLES.min(end - self.kernel.cycles))?;
                let started = profile.as_ref().map(|_| Instant::now());
                let result = self.kernel.dispatch(n, &mut t, &mut self.memory);
                if let (Some(p), Some(start)) = (&mut profile, started) {
                    p.kernel += start.elapsed();
                    p.calls += 1;
                }
                if let Some(history) = &mut self.trace {
                    if history.len() == 256 {
                        history.pop_front();
                    }
                    let returning =
                        !matches!(result, Err(_) | Ok(Effect::Terminate | Effect::Halt))
                            && t.wait.is_none();
                    history.push_back(KernelCall {
                        frame: self.frame,
                        cycles: self.kernel.cycles,
                        thread: t.id,
                        ordinal: n,
                        name: vektor_kernel::catalog::symbol(n).name,
                        result,
                        eax: returning.then_some(t.cpu.gpr[vektor_cpu::EAX]),
                    });
                }
                match result? {
                    Effect::Continue | Effect::Yield => (),
                    Effect::SleepUntil(deadline) => t.wake = deadline,
                    Effect::PortBuffer {
                        port,
                        address,
                        count,
                        width,
                        input,
                    } => {
                        let mut word = [0u8; 4];
                        let bytes = width as usize;
                        for i in 0..count {
                            let p = address + i * u32::from(width);
                            if input {
                                let v = self.devices.io_read(port, bytes)?;
                                self.memory.copy_to_guest(p, &v.to_le_bytes()[..bytes])?;
                            } else {
                                self.memory.copy_from_guest(p, &mut word[..bytes])?;
                                self.devices
                                    .io_write(port, bytes, u32::from_le_bytes(word))?;
                            }
                        }
                    }
                    Effect::Pci(args) => self.devices.ports.hal(&mut self.memory, args)?,
                    Effect::Display {
                        format,
                        pitch,
                        physical,
                    } => self.devices.gpu.configure(format, pitch, physical)?,
                    Effect::Terminate => {
                        if !self.kernel.has_threads() {
                            self.state = State::Halted;
                            break;
                        }
                        continue;
                    }
                    Effect::Halt => {
                        // A halted worker can still own a handle or reference in
                        // the checkpoint. No thread executes while halted.
                        self.kernel.end_slice(t, borrowed);
                        self.state = State::Halted;
                        break;
                    }
                }
            }
            self.kernel.end_slice(t, borrowed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_apu::{Format, Voice};

    #[test]
    fn deferred_draws_reject_late_guest_writes() {
        let mut core = XboxCore::boot(Some(&prism::xbe()), RamSize::Retail).unwrap();
        core.enable_replay(true);
        for base in [0x800000, 0xa00000] {
            core.run_frame([Pad::default(); 4]).unwrap();
            let pass = core.render_pass().unwrap();
            assert!(pass.valid_modules());
            core.memory.write_phys(0x300000, &[0]).unwrap();
            assert!(core.render_pass().is_some());
            core.memory
                .write_phys(base + WIDTH as u32 * HEIGHT as u32 * 4 - 1, &[0])
                .unwrap();
            assert!(core.render_pass().is_none());
        }
    }

    #[test]
    fn delayed_flip_can_reuse_depth_but_not_modified_color_or_a_previous_session() {
        let mut core = XboxCore::boot(Some(&prism::xbe()), RamSize::Retail).unwrap();
        core.enable_replay(true);
        core.run_frame([Pad::default(); 4]).unwrap();
        core.devices.gpu.begin_host_frame();
        core.memory.write_phys(0xa00000, &[7]).unwrap();
        assert!(core.render_pass().is_some());
        core.memory.write_phys(0x800000, &[7]).unwrap();
        assert!(core.render_pass().is_none());
        core.run_frame([Pad::default(); 4]).unwrap();
        assert!(core.render_pass().is_some());
        core.devices.gpu.begin_host_frame();
        assert!(core.render_pass().is_some());
        core.devices.gpu.begin_host_frame();
        assert!(core.render_pass().is_none());
    }

    #[test]
    fn queued_stereo_adpcm_reaches_the_frame_audio_buffer() {
        let mut core = XboxCore::boot(None, RamSize::Retail).unwrap();
        let mut data = [0; 72];
        data[..2].copy_from_slice(&500i16.to_le_bytes());
        data[4..6].copy_from_slice(&(-1000i16).to_le_bytes());
        let voice = Voice::from_bytes(
            &data,
            Format::XboxAdpcm {
                frames_per_block: 64,
            },
            2,
            48000,
            [32768, 32768],
        )
        .unwrap();
        core.devices.mixer.voices.push(voice);
        core.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(&core.audio()[..128], &[500, -1000].repeat(64));
        assert!(core.audio()[128..].iter().all(|&x| x == 0));
        core.run_frame([Pad::default(); 4]).unwrap();
        assert!(core.audio().iter().all(|&x| x == 0));
    }
}
