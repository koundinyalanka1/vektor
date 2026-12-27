//! MCPX GP and EP DMA. Public command and sample layouts
//! https://xboxdevwiki.net/DSP#DMA
//! A quantum shares one physical write set across both processors. The EP
//! can consume freshly written GP scratch before the host commits the pages.
use super::*;
use std::collections::BTreeMap;
use vektor_common::snapshot::{Decoder, Snapshot, StateError, StateResult};

const END: u32 = 1 << 14;
const FROZEN: u32 = 8;
const RUN: u32 = 16;
const DONE: u32 = 128;
const BAD: Fault = Fault::Unsupported("DSP DMA descriptor");
const OVER: Fault = Fault::Unsupported("DSP DMA work limit");

pub(crate) struct Bus<'a> {
    ram: &'a [u8],
    writes: BTreeMap<u32, u32>,
    commands: usize,
    samples: u32,
    pcm: bool,
}
impl<'a> Bus<'a> {
    pub(crate) fn new(ram: &'a [u8]) -> Self {
        Self {
            ram,
            writes: BTreeMap::new(),
            commands: 256,
            samples: 65536,
            pcm: false,
        }
    }
    pub(crate) fn finish(self, out: &mut Vec<(u32, u32)>) -> bool {
        out.extend(self.writes);
        self.pcm
    }
    fn word(&self, p: u32) -> GuestResult<u32> {
        if let Some(v) = self.writes.get(&p) {
            return Ok(*v);
        }
        let b = self
            .ram
            .get(p as usize..)
            .and_then(|s| s.get(..4))
            .ok_or(Fault::Read(p))?;
        Ok(u32::from_le_bytes(b.try_into().unwrap()))
    }
    fn physical(&self, table: u32, limit: u32, offset: u32) -> GuestResult<u32> {
        let page = offset >> 12;
        if page > limit || table & 3 != 0 || offset & 3 != 0 {
            return Err(BAD);
        }
        let base = self.word(table.checked_add(page * 8).ok_or(BAD)?)?;
        if base & 4095 != 0 {
            return Err(BAD);
        }
        let pa = base | (offset & 4095);
        if self.ram.len().saturating_sub(pa as usize) < 4 {
            return Err(Fault::Read(pa));
        }
        Ok(pa)
    }
}

#[derive(Default)]
pub(super) struct Dma {
    // Scratch, FIFO. The limit is the last permitted scatter table index.
    tables: [u32; 2],
    limits: [u32; 2],
    // Four output rings followed by two input rings, in bytes.
    rings: [[u32; 3]; 6],
    next: u32,
    start: u32,
    control: u32,
    config: u32,
    irq: u32,
}

impl Snapshot for Dma {
    fn encode(&self, out: &mut Vec<u8>) {
        self.tables.encode(out);
        self.limits.encode(out);
        self.rings.encode(out);
        [self.next, self.start, self.control, self.config, self.irq].encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        if input.version() < 21 {
            return Ok(Self::default());
        }
        let tables = input.read()?;
        let limits = input.read()?;
        let rings = input.read()?;
        let [next, start, control, config, irq] = input.read()?;
        if control & !(FROZEN | RUN) != 0 || (next | start | config | irq) > MASK {
            return Err(StateError::Corrupt);
        }
        Ok(Self {
            tables,
            limits,
            rings,
            next,
            start,
            control,
            config,
            irq,
        })
    }
}
impl Dma {
    pub(super) fn reset(&mut self) {
        self.next = 0;
        self.start = 0;
        self.control = 0;
        self.config = 0;
        self.irq = 0;
    }
    fn slot(&mut self, r: u32) -> Option<&mut u32> {
        match r {
            0x2040 | 0x2044 => Some(&mut self.tables[((r - 0x2040) / 4) as usize]),
            0x20d4 | 0x20d8 => Some(&mut self.limits[((r - 0x20d4) / 4) as usize]),
            0x3024..=0x307c if r & 3 == 0 => {
                self.rings[((r - 0x3024) / 16) as usize].get_mut((((r - 0x3024) % 16) / 4) as usize)
            }
            _ => None,
        }
    }
    fn get(&self, r: u32) -> Option<u32> {
        match r {
            0x2040 | 0x2044 => Some(self.tables[((r - 0x2040) / 4) as usize]),
            0x20d4 | 0x20d8 => Some(self.limits[((r - 0x20d4) / 4) as usize]),
            0x3024..=0x307c if r & 3 == 0 => self.rings[((r - 0x3024) / 16) as usize]
                .get((((r - 0x3024) % 16) / 4) as usize)
                .copied(),
            _ => None,
        }
    }
    pub(super) fn peripheral(&self, r: u32) -> GuestResult<u32> {
        match r {
            0xffffc5 => Ok(self.irq),
            0xffffd4 => Ok(self.next),
            0xffffd5 => Ok(self.start),
            0xffffd6 => Ok(self.control),
            0xffffd7 => Ok(self.config),
            _ => Err(Fault::Unsupported("DSP peripheral read")),
        }
    }
}

impl Dsp {
    pub(crate) fn dma_read(&self, r: u32) -> Option<u32> {
        self.dma.get(r)
    }
    pub(crate) fn dma_write(&mut self, r: u32, v: u32) -> Option<()> {
        *self.dma.slot(r)? = v;
        Some(())
    }

    pub(super) fn peripheral_write(
        &mut self,
        r: u32,
        v: u32,
        mix: &mut Option<&mut MixBuffer>,
        bus: &mut Bus<'_>,
    ) -> GuestResult<()> {
        let v = v & MASK;
        match r {
            0xffffc5 => self.dma.irq &= !v,
            0xffffd4 => self.dma.next = v,
            0xffffd5 => self.dma.start = v,
            0xffffd7 => self.dma.config = v,
            0xffffd6 => {
                match v & 7 {
                    0 => return Ok(()),
                    1 => self.dma.control |= RUN,
                    2 => self.dma.control &= !RUN,
                    3 => self.dma.control |= FROZEN,
                    4 => self.dma.control &= !FROZEN,
                    _ => return Err(Fault::Unsupported("DSP DMA action")),
                }
                if self.dma.control == RUN {
                    self.chain(mix, bus)?;
                }
            }
            _ => return Err(Fault::Unsupported("DSP peripheral write")),
        }
        Ok(())
    }
    fn chain(&mut self, mix: &mut Option<&mut MixBuffer>, bus: &mut Bus<'_>) -> GuestResult<()> {
        while self.dma.next & END == 0 {
            bus.commands = bus.commands.checked_sub(1).ok_or(OVER)?;
            let p = self.dma.next as usize;
            let cmd: [u32; 7] = self.x.get(p..p + 7).ok_or(BAD)?.try_into().unwrap();
            if let Some(offset) = self.command(cmd, mix, bus)? {
                self.x[p + 4] = offset & MASK;
            }
            self.dma.next = cmd[0];
        }
        self.dma.irq |= DONE;
        Ok(())
    }
    fn dma_load(&self, addr: u32, mix: &Option<&mut MixBuffer>) -> GuestResult<u32> {
        match addr {
            0..=0x17ff => self.load(false, addr, mix),
            0x1800..=0x27ff => self.load(true, addr - 0x1800, mix),
            0x2800..=0x37ff => Ok(self.p[(addr - 0x2800) as usize]),
            _ => Err(BAD),
        }
    }
    fn dma_store(
        &mut self,
        addr: u32,
        v: u32,
        mix: &mut Option<&mut MixBuffer>,
    ) -> GuestResult<()> {
        match addr {
            0..=0x17ff => self.store(false, addr, v, mix),
            0x1800..=0x27ff => self.store(true, addr - 0x1800, v, mix),
            0x2800..=0x37ff => {
                self.p[(addr - 0x2800) as usize] = v & MASK;
                Ok(())
            }
            _ => Err(BAD),
        }
    }

    fn command(
        &mut self,
        cmd: [u32; 7],
        mix: &mut Option<&mut MixBuffer>,
        bus: &mut Bus<'_>,
    ) -> GuestResult<Option<u32>> {
        let [_, control, count, local, offset, base, last] = cmd;
        let format = (control >> 10) & 7;
        let group = match format {
            0 => 4,
            1 => 2,
            2 | 3 | 6 => 1,
            _ => return Ok(None),
        };
        let output = control & 2 != 0;
        let buffer = (control >> 5) & 15;
        let step = control >> 14;
        let interleave = control & 1 != 0;
        let channels = (count & 15) + 1;
        let samples = if interleave {
            (count >> 4) * channels
        } else {
            count
        };
        if samples == 0 || samples % group != 0 {
            return Ok(None);
        }
        bus.samples = bus.samples.checked_sub(samples).ok_or(OVER)?;
        let ring = match buffer {
            0..=3 if output => Some(buffer as usize),
            0 | 1 => Some(buffer as usize + 4),
            2 | 3 => return Ok(None),
            14 | 15 => None,
            _ => return Err(BAD),
        };
        let view = usize::from(ring.is_some());
        let (first, end, mut pos) = if let Some(i) = ring {
            let [start, end, cur] = self.dma.rings[i];
            if start >= end || cur >= end || (start | end) & 3 != 0 {
                return Err(BAD);
            }
            (start, end, cur.max(start))
        } else if buffer == 14 && offset < last + 1 {
            if (base | (last + 1)) & 3 != 0 {
                return Err(BAD);
            }
            (base, base + last + 1, base + offset)
        } else {
            (0, u32::MAX, offset)
        };
        let addr = |s: u32| {
            let stride = if format == 3 { 2 } else { 1 };
            if interleave {
                local + s / channels * stride + (s % channels) * step
            } else {
                local + s * step * stride
            }
        };
        for i in (0..samples).step_by(group as usize) {
            let pa = bus.physical(self.dma.tables[view], self.dma.limits[view], pos)?;
            let mut data = if output { 0 } else { bus.word(pa)? };
            for lane in 0..group {
                let a = addr(i + lane);
                if output {
                    let v = self.dma_load(a, mix)?;
                    data |= match format {
                        0 => {
                            ((((signed(v) + 0x8000) >> 16) + 128).clamp(0, 255) as u32)
                                << (lane * 8)
                        }
                        1 => (v >> 8) << (lane * 16),
                        2 => v << 8,
                        3 => (v >> 16) | (self.dma_load(a + 1, mix)? << 8),
                        _ => v,
                    };
                } else {
                    let v = match format {
                        0 => (((data >> (lane * 8)) & 255) ^ 128) << 16,
                        1 => ((data >> (lane * 16)) & 65535) << 8,
                        2 => data >> 8,
                        3 => {
                            self.dma_store(a + 1, data >> 8, mix)?;
                            (data & 255) << 16
                        }
                        _ => data & MASK,
                    };
                    self.dma_store(a, v, mix)?;
                }
            }
            if output {
                bus.writes.insert(pa, data);
            }
            pos = pos.checked_add(4).ok_or(BAD)?;
            if pos == end {
                pos = first;
            }
        }
        if let Some(i) = ring {
            self.dma.rings[i][2] = pos;
            bus.pcm |= i == 0;
        }
        Ok((ring.is_none() && control & 16 != 0).then_some(pos - first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn memory() -> Vec<u8> {
        let mut ram = vec![0; 0x5000];
        ram[0..4].copy_from_slice(&0x3000u32.to_le_bytes());
        ram[8..12].copy_from_slice(&0x1000u32.to_le_bytes());
        ram
    }
    #[test]
    fn formats_and_bias_rounding_match_hardware_examples() {
        let mut ram = memory();
        let mut d = Dsp::new(false);
        for (format, n, raw, expected, out) in [
            (
                0,
                4,
                0x78563412,
                &[0x920000, 0xb40000, 0xd60000, 0xf80000][..],
                0x78563412,
            ),
            (1, 2, 0x89ab1234, &[0x123400, 0x89ab00], 0x89ab1234),
            (2, 1, 0x123456ff, &[0x123456], 0x12345600),
            (3, 1, 0x789abc12, &[0x120000, 0x789abc], 0x789abc12),
            (6, 1, 0xff123456, &[0x123456], 0x123456),
        ] {
            ram[0x3000..0x3004].copy_from_slice(&u32::to_le_bytes(raw));
            let mut bus = Bus::new(&ram);
            let ctrl = (1 << 14) | (format << 10) | (15 << 5);
            d.command([END, ctrl, n, 0, 0, 0, 0], &mut None, &mut bus)
                .unwrap();
            assert_eq!(&d.x[..expected.len()], expected);
            d.command([END, ctrl | 2, n, 0, 4, 0, 0], &mut None, &mut bus)
                .unwrap();
            assert_eq!(bus.writes[&0x3004], out);
        }
        let mut bus = Bus::new(&ram);
        d.x[..4].copy_from_slice(&[0x800000, 0x7e7fff, 0x7e8000, 0x7fffff]);
        d.command([END, 0x41e2, 4, 0, 0, 0, 0], &mut None, &mut bus)
            .unwrap();
        assert_eq!(bus.writes[&0x3000], 0xfffffe00);
    }

    #[test]
    fn chained_circular_scratch_crosses_scatter_pages_and_restores_frozen() {
        let ram = memory();
        let mut bus = Bus::new(&ram);
        let mut d = Dsp::new(false);
        d.dma_write(0x20d4, 1).unwrap();
        d.y[..3].copy_from_slice(&[1, 2, 3]);
        d.x[0..7].copy_from_slice(&[7, 0x59d2, 3, 0x1800, 4, 0xffc, 7]);
        d.x[7..14].copy_from_slice(&[END, 0x59e0, 2, 0x2800, 0xffc, 0, 0]);
        for action in [3, 1] {
            d.peripheral_write(0xffffd6, action, &mut None, &mut bus)
                .unwrap();
        }
        assert!(bus.writes.is_empty());
        let mut saved = vec![];
        d.encode(&mut saved);
        let mut d = Dsp::decode(&mut Decoder::new(&saved)).unwrap();
        d.peripheral_write(0xffffd6, 4, &mut None, &mut bus)
            .unwrap();
        assert_eq!(bus.writes[&0x1000], 3);
        assert_eq!(bus.writes[&0x3ffc], 2);
        assert_eq!(d.x[4], 0);
        assert_eq!(d.p[..2], [2, 3]);
        assert_eq!(d.dma.peripheral(0xffffc5).unwrap(), DONE);
        d.peripheral_write(0xffffc5, DONE, &mut None, &mut bus)
            .unwrap();
        assert_eq!(d.dma.irq, 0);
    }

    #[test]
    fn input_fifo_wraps_and_output_fifo_reuses_shared_view() {
        let ram = memory();
        let mut bus = Bus::new(&ram);
        let mut d = Dsp::new(true);
        for (offset, v) in [
            (0x3034, 8),
            (0x3038, 16),
            (0x303c, 12),
            (0x3074, 8),
            (0x3078, 16),
            (0x307c, 0),
        ] {
            d.dma_write(offset, v).unwrap();
            assert_eq!(d.dma_read(offset), Some(v));
        }
        assert_eq!(d.dma_read(0x3030), None);
        d.x[..3].copy_from_slice(&[1, 2, 3]);
        d.command([END, 0x5822, 3, 0, 0, 0, 0], &mut None, &mut bus)
            .unwrap();
        d.command([END, 0x5820, 5, 0x1800, 0, 0, 0], &mut None, &mut bus)
            .unwrap();
        assert_eq!(d.y[..5], [2, 3, 2, 3, 2]);
        assert_eq!(d.dma_read(0x303c), Some(8));
        assert_eq!(d.dma_read(0x307c), Some(12));
    }
    #[test]
    fn cyclic_lists_out_of_range_pages_and_bad_rings_are_bounded() {
        let ram = memory();
        let mut bus = Bus::new(&ram);
        let mut d = Dsp::new(false);
        assert_eq!(d.chain(&mut None, &mut bus), Err(OVER));
        for cmd in [
            [END, 0x59e2, 1, 0, 4096, 0, 0],
            [END, 0x59e2, 1, 0, 3, 0, 0],
            [END, 0x5802, 1, 0, 0, 0, 0],
            [END, 0x59e2, 1, 0x3800, 0, 0, 0],
            [END, 0x59e2, MASK, 0, 0, 0, 0],
        ] {
            assert!(d.command(cmd, &mut None, &mut bus).is_err());
        }
        assert!(bus.writes.is_empty());
    }
}
