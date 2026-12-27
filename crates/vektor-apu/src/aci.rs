//! MCPX AC'97 PCM-out bus master. The Xbox MMIO layout is documented at
//! https://xboxdevwiki.net/ACI. Stream registers follow the AMD-768 ACI.
//! Descriptors contain physical addresses and lengths in 16-bit samples.
use vektor_common::{Fault, GuestResult};

pub const BASE: u32 = 0xfec0_0000;
const PCM: u32 = 0x110;
const HALTED: u8 = 1;
const LAST: u8 = 2;
const LAST_IRQ: u8 = 4;
const COMPLETION: u8 = 8;
const FIFO_ERROR: u8 = 16;

#[derive(Default)]
struct Block {
    pointer: u32,
    remaining: u16,
    interrupt: bool,
    repeat_last: bool,
}

pub struct Aci {
    table: u32,
    current: u8,
    last: u8,
    status: u8,
    control: u8,
    global: u32,
    block: Block,
    exhausted: bool,
    hold: [i16; 2],
}

vektor_common::state_fields!(
    Block {
        pointer,
        remaining,
        interrupt,
        repeat_last
    },
    |b| b.remaining % 2 == 0
);
vektor_common::state_fields!(
    Aci {
        table,
        current,
        last,
        status,
        control,
        global,
        block,
        exhausted,
        hold
    },
    |s| s.current < 32 && s.last < 32
);

impl Default for Aci {
    fn default() -> Self {
        Self {
            table: 0,
            current: 0,
            last: 0,
            status: HALTED,
            control: 0,
            global: 2,
            block: Block::default(),
            exhausted: false,
            hold: [0; 2],
        }
    }
}
impl Aci {
    pub fn irq(&self) -> bool {
        (self.status & LAST_IRQ != 0 && self.control & 4 != 0)
            || (self.status & FIFO_ERROR != 0 && self.control & 8 != 0)
            || (self.status & COMPLETION != 0 && self.control & 16 != 0)
    }
    pub fn running(&self) -> bool {
        self.control & 1 != 0
    }
    fn register(&self, offset: u32) -> Option<u32> {
        Some(match offset {
            PCM => self.table,
            0x114 => u32::from_le_bytes([self.current, self.last, self.status, 0]),
            0x118 => {
                u32::from(self.block.remaining)
                    | (u32::from((self.current + 1) & 31) << 16)
                    | (u32::from(self.control) << 24)
            }
            0x12c => self.global,
            0x130 => 0x100 | (u32::from(self.irq()) << 6), // primary codec ready
            0x134 => 0,
            _ => return None,
        })
    }
    pub fn read(&self, va: u32, out: &mut [u8]) -> GuestResult<()> {
        let offset = va.wrapping_sub(BASE);
        let lane = (offset & 3) as usize;
        let word = self.register(offset & !3).ok_or(Fault::Mmio(va))?;
        if !matches!(out.len(), 1 | 2 | 4) || lane + out.len() > 4 {
            return Err(Fault::Mmio(va));
        }
        out.copy_from_slice(&word.to_le_bytes()[lane..lane + out.len()]);
        Ok(())
    }
    pub fn write(&mut self, va: u32, data: &[u8]) -> GuestResult<()> {
        let offset = va.wrapping_sub(BASE);
        let lane = (offset & 3) as usize;
        if !matches!(data.len(), 1 | 2 | 4) || lane + data.len() > 4 {
            return Err(Fault::Mmio(va));
        }
        let aligned = offset & !3;
        let mut word = self.register(aligned).ok_or(Fault::Mmio(va))?.to_le_bytes();
        word[lane..lane + data.len()].copy_from_slice(data);
        let touched = lane..lane + data.len();
        match aligned {
            PCM => self.table = u32::from_le_bytes(word) & !7,
            0x114 => {
                if touched.contains(&1) {
                    self.last = word[1] & 31;
                    if self.exhausted && self.last != self.current {
                        self.exhausted = false;
                        self.current = (self.current + 1) & 31;
                        self.status &= !LAST;
                        if self.running() {
                            self.status &= !HALTED;
                        }
                    }
                }
                if touched.contains(&2) {
                    self.status &= !(word[2] & (LAST_IRQ | COMPLETION | FIFO_ERROR));
                }
            }
            0x118 if touched.contains(&3) => {
                if word[3] & 2 != 0 {
                    *self = Self {
                        global: self.global,
                        ..Self::default()
                    };
                } else {
                    self.control = word[3] & 0x1d;
                    if self.running() && !self.exhausted {
                        self.status &= !HALTED;
                    } else {
                        self.status |= HALTED;
                    }
                }
            }
            0x12c => {
                let value = u32::from_le_bytes(word);
                if value & 2 == 0 {
                    *self = Self::default();
                }
                self.global = value & !4;
            }
            _ => (),
        }
        Ok(())
    }
    fn fetch(&mut self, ram: &[u8]) -> Option<()> {
        let at = (self.table as usize).checked_add(self.current as usize * 8)?;
        let &raw = ram.get(at..)?.first_chunk::<8>()?;
        let pointer = u32::from_le_bytes(raw[..4].try_into().ok()?);
        let remaining = u16::from_le_bytes([raw[4], raw[5]]);
        // Stereo frames are atomic. Validate the entire guest span before
        // latching the block so a bad descriptor cannot leak partial samples.
        if remaining < 2 || remaining % 2 != 0 || pointer & 1 != 0 {
            return None;
        }
        ram.get(pointer as usize..)?.get(..remaining as usize * 2)?;
        self.block = Block {
            pointer,
            remaining,
            interrupt: raw[7] & 0x80 != 0,
            repeat_last: raw[7] & 0x40 != 0,
        };
        self.status = (self.status & !LAST) | if self.current == self.last { LAST } else { 0 };
        Some(())
    }
    fn finish(&mut self) {
        if self.block.interrupt {
            self.status |= COMPLETION;
        }
        if self.current == self.last {
            self.exhausted = true;
            self.status |= HALTED | LAST_IRQ | LAST;
            if !self.block.repeat_last {
                self.hold = [0; 2];
            }
        } else {
            self.current = (self.current + 1) & 31;
            self.status &= !LAST;
        }
    }
    /// Mix the next stereo pairs from guest RAM. Host callbacks never drive DMA.
    pub fn mix(&mut self, ram: &[u8], output: &mut [i16]) {
        if !self.running() {
            return;
        }
        for pair in output.chunks_exact_mut(2) {
            if !self.exhausted {
                if self.block.remaining == 0 && self.fetch(ram).is_none() {
                    self.error();
                    return;
                }
                let Some(&sample) = ram
                    .get(self.block.pointer as usize..)
                    .and_then(|s| s.first_chunk::<4>())
                else {
                    self.error();
                    return;
                };
                self.hold = [
                    i16::from_le_bytes([sample[0], sample[1]]),
                    i16::from_le_bytes([sample[2], sample[3]]),
                ];
                self.block.pointer = self.block.pointer.wrapping_add(4);
                self.block.remaining -= 2;
            }
            pair[0] = pair[0].saturating_add(self.hold[0]);
            pair[1] = pair[1].saturating_add(self.hold[1]);
            if !self.exhausted && self.block.remaining == 0 {
                self.finish();
            }
        }
    }
    fn error(&mut self) {
        self.status |= FIFO_ERROR | HALTED;
        self.control &= !1;
        self.block = Block::default();
        self.hold = [0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BDL: u32 = BASE + PCM;
    fn setup(length: u32) -> (Aci, [u8; 512]) {
        let mut a = Aci::default();
        let mut mem = [0; 512];
        mem[..4].copy_from_slice(&256u32.to_le_bytes());
        mem[4..8].copy_from_slice(&length.to_le_bytes());
        mem[256..264].copy_from_slice(&[1, 0, 2, 0, 3, 0, 4, 0]);
        a.write(BDL, &0u32.to_le_bytes()).unwrap();
        a.write(BDL + 5, &[0]).unwrap();
        a.write(BDL + 11, &[0x1d]).unwrap();
        (a, mem)
    }
    #[test]
    fn pause_refill_and_acknowledge_without_clobbering_other_lanes() {
        let (mut a, mut mem) = setup(0x8000_0004);
        let mut pair = [0; 2];
        a.mix(&mem, &mut pair);
        assert_eq!(pair, [1, 2]);
        let mut remaining = [0; 2];
        a.read(BDL + 8, &mut remaining).unwrap();
        assert_eq!(u16::from_le_bytes(remaining), 2);
        a.write(BDL + 11, &[0]).unwrap();
        a.mix(&mem, &mut pair);
        assert_eq!(pair, [1, 2]);
        a.write(BDL + 11, &[0x1d]).unwrap();
        pair.fill(0);
        a.mix(&mem, &mut pair);
        assert_eq!(pair, [3, 4]);
        assert!(a.irq());
        assert_eq!(a.status, HALTED | LAST | COMPLETION | LAST_IRQ);
        a.write(BDL + 6, &[COMPLETION, 0]).unwrap();
        assert!(a.irq());
        a.write(BDL + 6, &[LAST_IRQ]).unwrap();
        assert!(!a.irq());
        mem.copy_within(..8, 8);
        a.write(BDL + 5, &[1]).unwrap();
        assert_eq!(a.current, 1);
        let mut out = [0; 6];
        a.mix(&mem, &mut out);
        assert_eq!(out, [1, 2, 3, 4, 0, 0]);
        a.write(BDL + 11, &[2]).unwrap();
        assert_eq!(a.status, HALTED);
        assert!(!a.irq());
    }
    #[test]
    fn overrun_or_incomplete_pairs_stop_before_playback() {
        for len in [0, 1, 3, 130, 65535] {
            let (mut a, mem) = setup(len);
            let mut out = [0; 8];
            a.mix(&mem, &mut out);
            assert_eq!(out, [0; 8]);
            assert!(a.irq());
            assert!(!a.running());
            assert_eq!(a.status, FIFO_ERROR | HALTED);
        }
        let (mut a, mem) = setup(4);
        a.write(BDL, &0xffff_fff8u32.to_le_bytes()).unwrap();
        a.mix(&mem, &mut [0; 2]);
        assert!(a.irq());
        assert!(a.read(BDL + 7, &mut [0; 2]).is_err());
    }
    #[test]
    fn ring_wrap_and_repeat_last_pair() {
        let (mut a, mut mem) = setup(0x4000_0004);
        for i in 1..32 {
            mem.copy_within(..8, 8 * i);
        }
        a.write(BDL + 5, &[31]).unwrap();
        let mut out = [0; 132];
        a.mix(&mem, &mut out);
        assert_eq!(a.current, 31);
        assert_eq!(out[124..], [1, 2, 3, 4, 3, 4, 3, 4]);
        a.write(BDL + 5, &[0]).unwrap();
        assert_eq!(a.current, 0);
        let mut pair = [i16::MAX, -8];
        a.mix(&mem, &mut pair);
        assert_eq!(pair, [i16::MAX, -6]);
    }
}
