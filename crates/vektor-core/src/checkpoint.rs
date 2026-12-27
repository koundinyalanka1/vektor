//! Portable save states taken between calls to run_frame. Every read is
//! bounded. Only a fully decoded replacement may become the live machine.
use super::*;
use vektor_common::snapshot::{Decoder, Snapshot, StateError, StateResult};

const MAGIC: &[u8; 8] = b"VEKTOR\0\0";
const VERSION: u32 = 38;
const HEADER: usize = 40;
const EXTRA: usize = 48 * 1024 * 1024;

/// FNV-1a is a regression and accidental-corruption check, not authentication.
pub(super) fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, v| {
        (h ^ u64::from(*v)).wrapping_mul(0x100000001b3)
    })
}
vektor_common::state_fields!(Devices {
    gpu,
    mixer,
    aci,
    xid,
    apu,
    usb,
    ports
});

impl XboxCore {
    /// Fixed for a loaded game as required by retro_serialize_size.
    pub fn state_capacity(&self) -> usize {
        self.memory.ram().len() + EXTRA
    }

    pub fn save_state(&self) -> StateResult<Vec<u8>> {
        let mode = match self.state {
            State::Monitor => 0u8,
            State::Running => 1,
            State::Halted => 2,
            State::Faulted(_) => return Err(StateError::Faulted),
        };
        let mut out = vec![0; HEADER];
        mode.encode(&mut out);
        self.cache.fast_fpu.encode(&mut out);
        self.frame.encode(&mut out);
        self.last_eip.encode(&mut out);
        self.cpu_clock.encode(&mut out);
        self.gpu_clock.encode(&mut out);
        self.audio_position.encode(&mut out);
        self.audio.encode(&mut out);
        for pixel in &self.video {
            pixel.encode(&mut out);
        }
        self.memory.save_pages(&mut out);
        self.devices.encode(&mut out);
        self.kernel.save(&mut out);
        let len = out.len();
        if len > self.state_capacity() {
            return Err(StateError::Capacity);
        }
        out[..8].copy_from_slice(MAGIC);
        out[8..12].copy_from_slice(&VERSION.to_le_bytes());
        out[12..16].copy_from_slice(&(self.memory.ram().len() as u32).to_le_bytes());
        out[16..24].copy_from_slice(&self.executable.unwrap_or(0).to_le_bytes());
        out[24..32].copy_from_slice(&(len as u64).to_le_bytes());
        let checksum = fingerprint(&out[HEADER..]);
        out[32..40].copy_from_slice(&checksum.to_le_bytes());
        Ok(out)
    }

    pub fn load_state(&mut self, bytes: &[u8]) -> StateResult<()> {
        use StateError::*;
        let mut header = Decoder::new(bytes);
        if header.take(8)? != MAGIC {
            return Err(Corrupt);
        }
        let version = header.read::<u32>()?;
        if !matches!(version, 1..=VERSION) {
            return Err(Version);
        }
        let size = if header.read::<u32>()? as usize == self.memory.ram().len() {
            if self.memory.ram().len() == RamSize::Retail.bytes() {
                RamSize::Retail
            } else {
                RamSize::Debug
            }
        } else {
            return Err(Configuration);
        };
        if header.read::<u64>()? != self.executable.unwrap_or(0) {
            return Err(Content);
        }
        let len = header.read::<usize>()?;
        let hash = header.read::<u64>()?;
        // The standalone format ends exactly at len. Frontends can pass
        // the entire fixed buffer, padded with zeroes after the payload.
        if !(HEADER..=self.state_capacity()).contains(&len)
            || len > bytes.len()
            || (bytes.len() != len
                && (bytes.len() != self.state_capacity() || bytes[len..].iter().any(|&b| b != 0)))
        {
            return Err(Corrupt);
        }
        let payload = &bytes[HEADER..len];
        if fingerprint(payload) != hash {
            return Err(Corrupt);
        }
        let mut input = Decoder::with_version(payload, version);
        let state = match input.read::<u8>()? {
            0 if self.executable.is_none() => State::Monitor,
            1 if self.executable.is_some() => State::Running,
            2 if self.executable.is_some() => State::Halted,
            _ => return Err(Corrupt),
        };
        // States from the original writer predate the integer backend.
        let fast = version == 1 || input.read::<bool>()?;
        if fast != self.cache.fast_fpu {
            return Err(FloatingPoint);
        }
        let frame = input.read::<u64>()?;
        let last_eip = input.read()?;
        let cpu_clock: Clock = input.read()?;
        let gpu_clock: Clock = input.read()?;
        let audio_position = input.read()?;
        let audio = input.read()?;
        let video = input
            .take(WIDTH * HEIGHT * 4)?
            .chunks_exact(4)
            .map(|v| u32::from_le_bytes(v.try_into().unwrap()))
            .collect();
        let mut memory = XboxMemory::restore_pages(size, &mut input)?;
        if self.memory.instance_window().is_some() {
            memory.map_instances().map_err(|_| Corrupt)?;
        }
        let devices: Devices = input.read()?;
        if devices.apu.dsp_enabled != self.devices.apu.dsp_enabled {
            return Err(StateError::Dsp);
        }
        let kernel = self.kernel.restore(&mut input)?;
        input.finish()?;
        if version < 25 {
            kernel
                .publish_section_counts(&mut memory)
                .map_err(|_| Corrupt)?;
        }
        // Leave ample cycle headroom and reject deadlines that could cause
        // unbounded USB catch-up on the first restored frame.
        let cycles = |frequency| u128::from(frame) * u128::from(frequency) / u128::from(FPS);
        if frame > 1 << 38
            || cycles(CPU_HZ) != u128::from(kernel.cycles)
            || cycles(GPU_HZ) != u128::from(devices.gpu.cycles)
            || !cpu_clock.matches_frame(frame, CPU_HZ)
            || !gpu_clock.matches_frame(frame, GPU_HZ)
            || !devices.usb.aligned_with(kernel.cycles)
            || audio_position > AUDIO_FRAMES
            || (state == State::Running && !kernel.has_threads())
            || (state != State::Halted && kernel.quick_reboot_requested())
        {
            return Err(Corrupt);
        }
        let replacement = Self {
            executable: self.executable,
            trace: self.trace.as_ref().map(|_| VecDeque::new()),
            memory,
            devices,
            cache: self.cache.cold(),
            kernel,
            cpu_clock,
            gpu_clock,
            state,
            video,
            audio,
            audio_position,
            frame,
            last_eip,
        };
        self.replace_machine(replacement, false)
            .map_err(|_| Configuration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_apu::Voice;

    fn advance(machine: &mut XboxCore, n: u32) {
        for _ in 0..n {
            machine.run_frame([Pad::default(); 4]).unwrap();
        }
    }
    #[test]
    fn restore_prism_into_fresh_machine_then_replay_exactly() {
        let image = prism::xbe();
        let mut original = XboxCore::boot(Some(&image), RamSize::Retail).unwrap();
        advance(&mut original, 2);
        let state = original.save_state().unwrap();
        assert!(state.len() < original.ram().len() / 2);
        let mut other = XboxCore::boot(Some(&image), RamSize::Retail).unwrap();
        let published = other.ram_ptr();
        other.load_state(&state).unwrap();
        assert_eq!(other.ram_ptr(), published);
        assert_eq!(other.decodes(), 0);
        assert_eq!(other.video(), original.video());
        assert_eq!(other.ram(), original.ram());
        advance(&mut original, 2);
        advance(&mut other, 2);
        assert_eq!(original.gpu_work(), other.gpu_work());
        assert_eq!(original.save_state().unwrap(), other.save_state().unwrap());
    }
    #[test]
    fn restore_audio_progress_and_fractional_mixer_phase() {
        let image = probe::audio_xbe();
        let mut m = XboxCore::boot(Some(&image), RamSize::Retail).unwrap();
        let voice = Voice::pcm(vec![128, -500, 77, 1024].into(), 11025, [32768; 2])
            .unwrap()
            .with_loop(0..4)
            .unwrap();
        m.devices.mixer.voices.push(voice);
        advance(&mut m, 1);
        let saved = m.save_state().unwrap();
        advance(&mut m, 1);
        let audio = m.audio;
        m.load_state(&saved).unwrap();
        advance(&mut m, 1);
        assert_eq!(m.audio, audio);
    }
    #[test]
    fn invalid_states_fail_before_replacing_live_machine() {
        use StateError::*;
        let mut m = XboxCore::boot(Some(&probe::xbe()), RamSize::Retail).unwrap();
        advance(&mut m, 1);
        let original = m.save_state().unwrap();
        m.set_fast_fpu(true);
        assert_eq!(m.load_state(&original), Err(FloatingPoint));
        m.set_fast_fpu(false);
        for len in [0, 8, HEADER, original.len() - 1] {
            assert_eq!(m.load_state(&original[..len]), Err(Corrupt));
        }
        for (at, e) in [
            (0, Corrupt),
            (8, Version),
            (12, Configuration),
            (16, Content),
            (39, Corrupt),
            (40, Corrupt),
        ] {
            let mut data = original.clone();
            data[at] ^= 255;
            assert_eq!(m.load_state(&data), Err(e));
        }
        // Truncate after all device and RAM reads, then fix the header so
        // kernel validation, not the checksum, is what rejects this state.
        let mut bad = original.clone();
        bad.pop();
        let n = bad.len() as u64;
        let checksum = fingerprint(&bad[HEADER..]);
        bad[24..32].copy_from_slice(&n.to_le_bytes());
        bad[32..40].copy_from_slice(&checksum.to_le_bytes());
        assert_eq!(m.load_state(&bad), Err(Corrupt));
        assert_eq!(m.save_state().unwrap(), original);
    }
}
