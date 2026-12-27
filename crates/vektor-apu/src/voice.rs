//! MCPX voice table and scatter-gather reader. Register field names and
//! addresses follow the XboxDev hardware inspection tables. Advance voices
//! in 32-frame groups. All source reads finish before cursor writeback.
use crate::{
    adpcm,
    dsp::{Dsp, dma::Bus},
};
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};

const BASE: u32 = 0xfe80_0000;
const ACTIVE: u32 = 1 << 21;
const PAUSED: u32 = 1 << 18;
const END: u16 = 0xffff;
const MASK: u32 = 0x00ff_ffff;
const ONE: u64 = 1 << 24;
const BINS: usize = 32;
pub const QUANTUM: usize = 32;
pub type MixBuffer = [[i32; QUANTUM]; BINS];

#[derive(Clone, Copy, Default)]
struct Phase {
    cursor: u32,
    fraction: u32,
}
vektor_common::state_fields!(Phase { cursor, fraction }, |p| p.cursor <= MASK
    && p.fraction <= MASK);

pub struct Apu {
    pub dsp_enabled: bool,
    gp: Dsp,
    ep: Dsp,
    control: u32,
    voices: u32,
    pages: u32,
    lists: [u16; 3],
    phase: [Phase; 256],
    mix: Box<MixBuffer>,
    updates: Vec<(u32, u32)>,
}
impl Default for Apu {
    fn default() -> Self {
        Self {
            dsp_enabled: false,
            gp: Dsp::new(false),
            ep: Dsp::new(true),
            control: 0,
            voices: 0,
            pages: 0,
            lists: [END; 3],
            phase: [Phase::default(); 256],
            mix: Box::new([[0; QUANTUM]; BINS]),
            updates: Vec::new(),
        }
    }
}
impl Snapshot for Apu {
    fn encode(&self, out: &mut Vec<u8>) {
        self.control.encode(out);
        self.voices.encode(out);
        self.pages.encode(out);
        self.lists.encode(out);
        self.phase.encode(out);
        self.mix.encode(out);
        self.dsp_enabled.encode(out);
        self.gp.encode(out);
        self.ep.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        if input.version() < 7 {
            return Ok(Self::default());
        }
        let state = Self {
            control: input.read()?,
            voices: input.read()?,
            pages: input.read()?,
            lists: input.read()?,
            phase: input.read()?,
            mix: Box::new(input.read()?),
            dsp_enabled: input.version() >= 8 && input.read()?,
            gp: if input.version() >= 8 {
                input.read()?
            } else {
                Dsp::new(false)
            },
            ep: if input.version() >= 8 {
                input.read()?
            } else {
                Dsp::new(true)
            },
            updates: Vec::new(),
        };
        if !state.gp.valid(false)
            || !state.ep.valid(true)
            || state
                .mix
                .iter()
                .flatten()
                .any(|&v| !(-8388608..=8388607).contains(&v))
        {
            return Err(StateError::Corrupt);
        }
        Ok(state)
    }
}

fn word(ram: &[u8], p: u32) -> GuestResult<u32> {
    let bytes = ram
        .get(p as usize..)
        .and_then(|s| s.get(..4))
        .ok_or(Fault::Read(p))?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

/// Positive fixed-point exponentiation by squaring. Pitch is signed Q4.12
/// octaves from 48 kHz. Use Q32 multipliers and Q24 fractional sample cursors.
fn power(mut factor: u64, mut n: u32) -> u64 {
    let mut product = 1 << 32;
    let times = |x: u64, y: u64| ((u128::from(x) * u128::from(y) + (1 << 31)) >> 32) as u64;
    while n != 0 {
        if n & 1 != 0 {
            product = times(product, factor);
        }
        factor = times(factor, factor);
        n >>= 1;
    }
    product
}
fn increment(pitch: i16) -> u64 {
    let ratio = power(4_295_694_175, (pitch & 4095) as u32);
    ratio >> (8 - (pitch >> 12))
}
fn gain(attenuation: u32) -> i64 {
    // Approximate the first two target attenuations in units of 1/64 dB.
    if attenuation == 4095 {
        0
    } else {
        (power(4_287_248_048, attenuation) >> 16) as i64
    }
}

struct Stream<'a> {
    ram: &'a [u8],
    pages: u32,
    base: u32,
    channels: usize,
    container: u32,
    cached: Option<u32>,
    decoded: [i16; 128],
}
impl Stream<'_> {
    fn fetch(&self, offset: u32, mut dest: &mut [u8]) -> GuestResult<()> {
        let mut pos = self
            .base
            .checked_add(offset)
            .ok_or(Fault::Read(self.base))?;
        while !dest.is_empty() {
            let entry = self
                .pages
                .checked_add((pos >> 12) * 8)
                .ok_or(Fault::Read(self.pages))?;
            let page = word(self.ram, entry)?;
            if page & 4095 != 0 {
                return Err(Fault::Read(page));
            }
            let address = page | (pos & 4095);
            let count = dest.len().min(4096 - (pos & 4095) as usize);
            let data = self
                .ram
                .get(address as usize..)
                .and_then(|s| s.get(..count))
                .ok_or(Fault::Read(address))?;
            dest[..count].copy_from_slice(data);
            dest = &mut dest[count..];
            pos = pos.checked_add(count as u32).ok_or(Fault::Read(pos))?;
        }
        Ok(())
    }
    fn sample(&mut self, index: u32) -> GuestResult<[i32; 2]> {
        if self.container == 2 {
            let block = index / 64;
            if self.cached != Some(block) {
                let mut bytes = [0u8; 72];
                self.fetch(
                    block * 36 * self.channels as u32,
                    &mut bytes[..36 * self.channels],
                )?;
                adpcm::decode(
                    &bytes[..36 * self.channels],
                    self.channels,
                    &mut self.decoded[..64 * self.channels],
                )
                .map_err(|_| Fault::Unsupported("MCPX ADPCM header"))?;
                self.cached = Some(block);
            }
            return Ok(std::array::from_fn(|side| {
                let i = (index as usize % 64) * self.channels + side % self.channels;
                i32::from(self.decoded[i]) << 8
            }));
        }
        let size = match self.container {
            0 => 1,
            1 => 2,
            _ => 4,
        };
        let mut bytes = [0u8; 8];
        let stride = self.channels * size;
        self.fetch(index * stride as u32, &mut bytes[..stride])?;
        Ok(std::array::from_fn(|side| {
            let p = side % self.channels * size;
            match size {
                1 => (i32::from(bytes[p]) - 128) << 16,
                2 => i32::from(i16::from_le_bytes([bytes[p], bytes[p + 1]])) << 8,
                _ => i32::from_le_bytes(bytes[p..p + 4].try_into().unwrap()) >> 8,
            }
        }))
    }
}

impl Apu {
    pub fn running(&self) -> bool {
        self.control != 0 && self.lists != [END; 3]
            || self.dsp_enabled && (self.gp.running() || self.ep.running())
    }
    fn dma_port(offset: u32) -> Option<(bool, u32)> {
        match offset {
            0x2040 | 0x2044 | 0x20d4 | 0x20d8 | 0x3024..=0x307c => Some((false, offset)),
            0x2048 | 0x204c | 0x20dc | 0x20e0 => Some((true, offset - 8)),
            0x4024..=0x407c => Some((true, offset - 0x1000)),
            _ => None,
        }
    }
    pub fn read(&self, va: u32) -> GuestResult<u32> {
        if let Some((ep, r)) = Self::dma_port(va.wrapping_sub(BASE)) {
            return (if ep { &self.ep } else { &self.gp })
                .dma_read(r)
                .ok_or(Fault::Mmio(va));
        }
        Ok(match va.wrapping_sub(BASE) {
            0x2000 => self.control,
            0x202c => self.voices,
            0x2030 => self.pages,
            0x2054 => u32::from(self.lists[0]),
            0x2060 => u32::from(self.lists[1]),
            0x206c => u32::from(self.lists[2]),
            r @ 0x35000..=0x35ffc if r & 3 == 0 => {
                let n = (r - 0x35000) as usize / 4;
                self.mix[n / 32][n % 32] as u32 & MASK
            }
            r @ 0x30000..=0x3ffff => self.gp.read(r - 0x30000).ok_or(Fault::Mmio(va))?,
            r @ 0x50000..=0x5ffff => self.ep.read(r - 0x50000).ok_or(Fault::Mmio(va))?,
            _ => return Err(Fault::Mmio(va)),
        })
    }
    pub fn write(&mut self, va: u32, value: u32) -> GuestResult<()> {
        if let Some((ep, r)) = Self::dma_port(va.wrapping_sub(BASE)) {
            return (if ep { &mut self.ep } else { &mut self.gp })
                .dma_write(r, value)
                .ok_or(Fault::Mmio(va));
        }
        match va.wrapping_sub(BASE) {
            0x2000 => self.control = value,
            0x202c => {
                self.voices = value;
                self.phase.fill(Phase::default());
            }
            0x2030 => self.pages = value,
            0x2054 => self.lists[0] = value as u16,
            0x2060 => self.lists[1] = value as u16,
            0x206c => self.lists[2] = value as u16,
            r @ 0x35000..=0x35ffc if r & 3 == 0 => {
                let n = (r - 0x35000) as usize / 4;
                self.mix[n / 32][n % 32] = ((value << 8) as i32) >> 8;
            }
            r @ 0x30000..=0x3ffff => self.gp.write(r - 0x30000, value).ok_or(Fault::Mmio(va))?,
            r @ 0x50000..=0x5ffff => self.ep.write(r - 0x50000, value).ok_or(Fault::Mmio(va))?,
            _ => return Err(Fault::Mmio(va)),
        }
        Ok(())
    }
    /// Caller applies the bounded write list through the dirty-page tracker.
    pub fn mix<'a>(&'a mut self, ram: &[u8], out: &mut [i16]) -> GuestResult<&'a [(u32, u32)]> {
        self.updates.clear();
        if !self.running() {
            return Ok(&[]);
        }
        if out.len() != QUANTUM * 2 {
            return Err(Fault::Unsupported("MCPX quantum size"));
        }
        let mut accum = [[0i64; BINS]; QUANTUM];
        let mut visited = [false; 256];
        let lists = if self.control == 0 {
            [END; 3]
        } else {
            self.lists
        };
        for mut voice in lists {
            while voice != END {
                let id = usize::from(voice);
                if id >= visited.len() || visited[id] {
                    return Err(Fault::Unsupported("invalid MCPX voice list"));
                }
                visited[id] = true;
                let addr = self
                    .voices
                    .checked_add(id as u32 * 128)
                    .ok_or(Fault::Read(self.voices))?;
                let record = ram
                    .get(addr as usize..)
                    .and_then(|s| s.get(..128))
                    .ok_or(Fault::Read(addr))?;
                let field = |offset: usize| {
                    u32::from_le_bytes(record[offset..offset + 4].try_into().unwrap())
                };
                let link = field(0x7c);
                voice = link as u16;
                let flags = field(0x54);
                if flags & ACTIVE == 0 {
                    self.phase[id] = Phase::default();
                    continue;
                }
                if flags & PAUSED != 0 {
                    continue;
                }
                let fmt = field(4);
                if fmt & ((1 << 21) | (1 << 24)) != 0 {
                    return Err(Fault::Unsupported("MCPX multipass or stream segment list"));
                }
                let mut stream = Stream {
                    ram,
                    pages: self.pages,
                    base: field(0x20) & MASK,
                    channels: 1 + ((fmt >> 27) & 1) as usize,
                    container: fmt >> 30,
                    cached: None,
                    decoded: [0; 128],
                };
                let looped = fmt & (1 << 25) != 0;
                let start = field(0x24) & MASK;
                let offset = field(0x58);
                let mut index = offset & MASK;
                let last = field(0x5c) & MASK;
                if index > last || looped && start > last {
                    return Err(Fault::Unsupported("MCPX voice range"));
                }
                let step = increment((link >> 16) as i16);
                let phase = &mut self.phase[id];
                let mut frac = if phase.cursor == index {
                    u64::from(phase.fraction)
                } else {
                    0
                };
                let bins = field(0);
                let vol = field(0x60);
                let gains = [gain((vol >> 8) & 4095), gain(vol >> 20)];
                let level = i64::from(offset >> 24);
                let mut done = false;
                for samples in &mut accum {
                    let next = if index < last {
                        index + 1
                    } else if looped {
                        start
                    } else {
                        last
                    };
                    let s0 = stream.sample(index)?;
                    let s1 = if frac != 0 { stream.sample(next)? } else { s0 };
                    for side in 0..2 {
                        let bin = (bins as usize >> (side * 5)) & 31;
                        let delta = i64::from(s1[side] - s0[side]);
                        let sample = i64::from(s0[side]) + delta * frac as i64 / (ONE as i64);
                        samples[bin] += sample * gains[side] * level / (65536 * 255);
                    }
                    frac += step;
                    index += (frac >> 24) as u32;
                    frac &= u64::from(MASK);
                    if index > last {
                        if looped {
                            index = start + (index - start) % (last - start + 1);
                        } else {
                            done = true;
                            index = last;
                            frac = 0;
                            break;
                        }
                    }
                }
                *phase = Phase {
                    cursor: index,
                    fraction: frac as u32,
                };
                self.updates.push((addr + 0x58, (offset & !MASK) | index));
                if done {
                    self.updates.push((addr + 0x54, flags & !ACTIVE));
                }
            }
        }
        for (i, row) in accum.iter().enumerate() {
            for (bin, &sample) in self.mix.iter_mut().zip(row) {
                bin[i] = sample.clamp(-8388608, 8388607) as i32;
            }
        }
        if self.dsp_enabled {
            let mut bus = Bus::new(ram);
            self.gp.process(Some(&mut self.mix), &mut bus)?;
            self.ep.process(None, &mut bus)?;
            // FIFO 0 carries PCM to guest RAM. AC'97 fetches it after
            // committing the DMA writes. Do not also mix the raw bins.
            if bus.finish(&mut self.updates) {
                return Ok(&self.updates);
            }
        }
        for (i, pair) in out.chunks_exact_mut(2).enumerate() {
            for (side, sample) in pair.iter_mut().enumerate() {
                *sample = sample.saturating_add((self.mix[side][i] >> 8) as i16);
            }
        }
        Ok(&self.updates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(ram: &mut [u8], p: usize, v: u32) {
        ram[p..p + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn setup() -> (Apu, Vec<u8>) {
        let mut apu = Apu::default();
        let mut ram = vec![0; 0x4000];
        for (addr, value) in [(0x2000, 1), (0x202c, 0), (0x2030, 0x100), (0x2054, 0)] {
            apu.write(BASE + addr, value).unwrap();
        }
        for (p, v) in [
            (0, 32),
            (4, 0x58000000),
            (0x20, 4094),
            (0x54, ACTIVE),
            (0x58, 0xff000000),
            (0x5c, 1),
            (0x7c, 65535),
            (0x100, 0x3000),
            (0x108, 0x1000),
        ] {
            put(&mut ram, p, v);
        }
        ram[0x3ffe..].copy_from_slice(&500i16.to_le_bytes());
        ram[0x1000..0x1002].copy_from_slice(&(-800i16).to_le_bytes());
        put(&mut ram, 0x1002, 0x10003000);
        (apu, ram)
    }
    #[test]
    fn stereo_pcm16_spans_noncontiguous_pages_and_retires() {
        let (mut apu, ram) = setup();
        let mut out = [0; 64];
        let writes = apu.mix(&ram, &mut out).unwrap();
        assert_eq!(writes, [(0x58, 0xff000001), (0x54, 0)]);
        assert_eq!(out[..6], [500, -800, 12288, 4096, 0, 0]);
        assert_eq!(apu.read(BASE + 0x35000), Ok(500 << 8));
        assert_eq!(apu.read(BASE + 0x35080), Ok(((-800i32 << 8) as u32) & MASK));
    }
    #[test]
    fn pcm8_loop_half_speed_and_channel_mute() {
        let (mut apu, mut ram) = setup();
        put(&mut ram, 4, 1 << 25);
        put(&mut ram, 0x60, 0xfff00000);
        put(&mut ram, 0x7c, 0xf000ffff);
        ram[0x3ffe..].copy_from_slice(&[128, 130]);
        let mut out = [0; 64];
        apu.mix(&ram, &mut out).unwrap();
        for samples in out.chunks_exact(8) {
            assert_eq!(samples, [0, 0, 256, 0, 512, 0, 256, 0]);
        }
        put(&mut ram, 0x54, ACTIVE | PAUSED);
        let mut silence = [0; 64];
        assert!(apu.mix(&ram, &mut silence).unwrap().is_empty());
        assert_eq!(silence, [0; 64]);
    }
    #[test]
    fn invalid_dma_voice_cycle_and_adpcm_index_fault_without_output() {
        for (addr, value) in [(0x108, 0x5000), (0x7c, 0), (4, 1 << 24), (0x58, 3)] {
            let (mut apu, mut ram) = setup();
            put(&mut ram, addr, value);
            let mut out = [0; 64];
            assert!(apu.mix(&ram, &mut out).is_err());
            assert_eq!(out, [0; 64]);
        }
        let (mut apu, mut ram) = setup();
        put(&mut ram, 4, 2 << 30);
        ram[0x1000] = 89;
        assert!(apu.mix(&ram, &mut [0; 64]).is_err());
    }
    #[test]
    fn pitch_increment_is_monotone_through_all_octaves() {
        assert_eq!(increment(0), ONE);
        assert_eq!(increment(-4096), ONE / 2);
        assert_eq!(increment(4096), ONE * 2);
        for p in i16::MIN..i16::MAX {
            assert!(increment(p) < increment(p + 1));
        }
    }
}
