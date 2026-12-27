//! DSP56300 subset for the MCPX global and encode processors.
//! Encodings follow DSP56300 Family Manual rev. 5, chapters 12 and 13.
//! P, X and Y addresses are word indices. Only the host MMIO aperture
//! uses four-byte spacing. Data words carry 24 bits and A/B carry 56.
pub(crate) mod dma;
use crate::voice::MixBuffer;
use vektor_common::{Fault, GuestResult};
const MASK: u32 = 0x00ff_ffff;
const LIMIT: usize = 106_667; // bounded work at nominal 160 MHz / 1500 frames/s

fn signed(v: u32) -> i32 {
    ((v << 8) as i32) >> 8
}
fn wide(v: i64) -> i64 {
    (v << 8) >> 8
}
fn fractional(v: u32) -> i64 {
    i64::from(signed(v)) << 24
}
fn limited(v: i64) -> u32 {
    (v >> 24).clamp(-8388608, 8388607) as u32 & MASK
}
fn rounded(v: i64) -> i64 {
    let high = v >> 24;
    let low = v & 0x00ff_ffff;
    (high + i64::from(low > 0x800000 || (low == 0x800000 && high & 1 != 0))) << 24
}

#[derive(Default)]
struct Loop {
    start: u32,
    end: u32,
    left: u32,
}
vektor_common::state_fields!(Loop { start, end, left }, |v| v.start <= v.end
    && v.end < 4096
    && (1..=4095).contains(&v.left));

#[derive(Default)]
struct Core {
    pc: u32,
    stopped: bool,
    negative: bool,
    zero: bool,
    // X0,X1,Y0,Y1
    data: [u32; 4],
    acc: [i64; 2],
    r: [u32; 8],
    n: [u32; 8],
    loops: Vec<Loop>,
    calls: Vec<u32>,
    rep: u32,
}
vektor_common::state_fields!(
    Core {
        pc,
        stopped,
        negative,
        zero,
        data,
        acc,
        r,
        n,
        loops,
        calls,
        rep
    },
    |s| s.pc <= 4096
        && s.loops.len() <= 8
        && s.calls.len() <= 16
        && s.rep <= 4095
        && s.data.iter().chain(&s.r).chain(&s.n).all(|&v| v <= MASK)
        && s.acc.iter().all(|&v| wide(v) == v)
        && s.calls.iter().all(|&v| v < 4096)
);

pub(super) struct Dsp {
    reset: u32,
    core: Core,
    x: Vec<u32>,
    y: Vec<u32>,
    p: Vec<u32>,
    dma: dma::Dma,
}
vektor_common::state_fields!(
    Dsp {
        reset,
        core,
        x,
        y,
        p,
        dma
    },
    |d| d.p.len() == 4096 && d.x.iter().chain(&d.y).chain(&d.p).all(|&v| v <= MASK)
);
enum Transfer {
    None,
    Register(usize, u32),
    Store(bool, u32, u32),
}

impl Dsp {
    pub fn new(ep: bool) -> Self {
        Self {
            reset: 0,
            core: Core::default(),
            x: vec![0; if ep { 3072 } else { 4096 }],
            y: vec![0; if ep { 256 } else { 2048 }],
            p: vec![0; 4096],
            dma: Default::default(),
        }
    }
    pub fn valid(&self, ep: bool) -> bool {
        (self.x.len(), self.y.len()) == if ep { (3072, 256) } else { (4096, 2048) }
    }
    pub fn running(&self) -> bool {
        self.reset & 3 == 3 && !self.core.stopped
    }
    pub fn read(&self, r: u32) -> Option<u32> {
        if r & 3 != 0 {
            return None;
        }
        match r {
            0x0000..=0x3ffc => self.x.get((r / 4) as usize).copied(),
            0x6000..=0x7ffc => self.y.get(((r - 0x6000) / 4) as usize).copied(),
            0xa000..=0xdffc => self.p.get(((r - 0xa000) / 4) as usize).copied(),
            0xfffc => Some(self.reset),
            _ => None,
        }
    }
    pub fn write(&mut self, r: u32, value: u32) -> Option<()> {
        if r & 3 != 0 {
            return None;
        }
        if r == 0xfffc {
            self.reset = value;
            if value & 3 != 3 {
                self.core = Core::default();
                self.dma.reset();
            }
            return Some(());
        }
        let dst = match r {
            0x0000..=0x3ffc => self.x.get_mut((r / 4) as usize)?,
            0x6000..=0x7ffc => self.y.get_mut(((r - 0x6000) / 4) as usize)?,
            0xa000..=0xdffc => self.p.get_mut(((r - 0xa000) / 4) as usize)?,
            _ => return None,
        };
        *dst = value & MASK;
        Some(())
    }

    fn fetch(&mut self) -> GuestResult<u32> {
        let op = *self
            .p
            .get(self.core.pc as usize)
            .ok_or(Fault::Unsupported("DSP program address"))?;
        self.core.pc += 1;
        Ok(op)
    }
    fn load(&self, y: bool, addr: u32, mix: &Option<&mut MixBuffer>) -> GuestResult<u32> {
        if !y && addr >= 0xffffc0 {
            return self.dma.peripheral(addr);
        }
        if !y && (0x1400..0x1800).contains(&addr) {
            let i = (addr - 0x1400) as usize;
            let bins = mix.as_ref().ok_or(Fault::Unsupported("EP has no MIXBUF"))?;
            return Ok(bins[i / 32][i % 32] as u32 & MASK);
        }
        let ram = if y { &self.y } else { &self.x };
        ram.get(addr as usize)
            .copied()
            .ok_or(Fault::Unsupported("DSP read address"))
    }
    fn store(
        &mut self,
        y: bool,
        addr: u32,
        value: u32,
        mix: &mut Option<&mut MixBuffer>,
    ) -> GuestResult<()> {
        if !y && (0x1400..0x1800).contains(&addr) {
            let i = (addr - 0x1400) as usize;
            let bins = mix.as_mut().ok_or(Fault::Unsupported("EP has no MIXBUF"))?;
            bins[i / 32][i % 32] = signed(value);
        } else {
            let ram = if y { &mut self.y } else { &mut self.x };
            *ram.get_mut(addr as usize)
                .ok_or(Fault::Unsupported("DSP write address"))? = value & MASK;
        }
        Ok(())
    }
    fn get(&self, i: usize) -> GuestResult<u32> {
        let c = &self.core;
        let a = c.acc[i & 1];
        Ok(match i {
            4..=7 => c.data[i - 4],
            8 | 9 => a as u32 & MASK,
            10 | 11 => (a >> 48) as u32 & MASK,
            12 | 13 => (a >> 24) as u32 & MASK,
            14 | 15 => limited(a),
            16..=23 => c.r[i - 16],
            24..=31 => c.n[i - 24],
            _ => return Err(Fault::Unsupported("DSP register source")),
        })
    }
    fn set(&mut self, i: usize, value: u32) -> GuestResult<()> {
        let c = &mut self.core;
        let v = value & MASK;
        let a = &mut c.acc[i & 1];
        match i {
            4..=7 => c.data[i - 4] = v,
            8 | 9 => *a = (*a & !i64::from(MASK)) | i64::from(v),
            10 | 11 => *a = (*a & 0x0000_ffff_ffff_ffff) | (i64::from(v as i8) << 48),
            12 | 13 => *a = (*a & !(i64::from(MASK) << 24)) | (i64::from(v) << 24),
            14 | 15 => *a = fractional(v),
            16..=23 => c.r[i - 16] = v,
            24..=31 => c.n[i - 24] = v,
            _ => return Err(Fault::Unsupported("DSP register destination")),
        }
        Ok(())
    }

    /// Resolve and sample parallel sources before changing the accumulator.
    fn transfer(&mut self, op: u32, mix: &Option<&mut MixBuffer>) -> GuestResult<Transfer> {
        let field = op >> 8;
        if field == 0x2000 {
            return Ok(Transfer::None);
        }
        if field & 0xfc00 == 0x2000 {
            let src = ((field >> 5) & 31) as usize;
            return Ok(Transfer::Register((field & 31) as usize, self.get(src)?));
        }
        if field & 0xe000 == 0x2000 {
            let dest = ((field >> 8) & 31) as usize;
            let imm = field & 255;
            return Ok(Transfer::Register(
                dest,
                if matches!(dest, 4..=7 | 14 | 15) {
                    imm << 16
                } else {
                    imm
                },
            ));
        }
        if field & 0xc000 != 0x4000 {
            return Err(Fault::Unsupported("DSP parallel move"));
        }
        let reg = (((field >> 9) & 24) | ((field >> 8) & 7)) as usize;
        if reg < 4 {
            return Err(Fault::Unsupported("DSP long move"));
        }
        let y = field & 0x800 != 0;
        let read = field & 0x80 != 0;
        let effective = field & 0x40 != 0;
        let code = field & 63;
        if effective && code == 0x34 && read {
            return Ok(Transfer::Register(reg, self.fetch()?));
        }
        let addr = if !effective {
            code
        } else if code == 0x30 {
            self.fetch()?
        } else {
            let r = (code & 7) as usize;
            let base = self.core.r[r];
            let n = self.core.n[r];
            let (addr, post) = match code >> 3 {
                0 => (base, base.wrapping_sub(n)),
                1 => (base, base + n),
                2 => (base, base.wrapping_sub(1)),
                3 => (base, base + 1),
                4 => (base, base),
                5 => (base + n, base),
                7 => (base.wrapping_sub(1), base.wrapping_sub(1)),
                _ => return Err(Fault::Unsupported("DSP effective address")),
            };
            self.core.r[r] = post & MASK;
            addr & MASK
        };
        Ok(if read {
            Transfer::Register(reg, self.load(y, addr, mix)?)
        } else {
            Transfer::Store(y, addr, self.get(reg)?)
        })
    }

    fn alu(&mut self, op: u8) -> GuestResult<()> {
        if op == 0 {
            return Ok(());
        }
        let c = &mut self.core;
        let dest = usize::from((op >> 3) & 1);
        let old = c.acc[dest];
        let other = c.acc[dest ^ 1];
        let mut write = true;
        let value = if op >= 128 {
            let pairs = [
                (0, 0),
                (2, 2),
                (1, 0),
                (3, 2),
                (0, 3),
                (2, 0),
                (1, 2),
                (3, 1),
            ];
            let (i, j) = pairs[usize::from(op >> 4 & 7)];
            let product = i64::from(signed(c.data[i])) * i64::from(signed(c.data[j])) * 2;
            let v = if op & 4 == 0 { product } else { -product };
            let v = if op & 2 == 0 { v } else { v + old };
            if op & 1 == 0 { v } else { rounded(v) }
        } else {
            let src = match op >> 4 {
                0 | 1 => other,
                4 => fractional(c.data[0]),
                5 => fractional(c.data[2]),
                6 => fractional(c.data[1]),
                7 => fractional(c.data[3]),
                _ => 0,
            };
            let key = op & 0xf7;
            match key {
                0x01 | 0x41 | 0x51 | 0x61 | 0x71 => {
                    c.acc[dest] = src;
                    return Ok(());
                }
                0x03 => {
                    write = false;
                    old
                }
                0x05 | 0x45 | 0x55 | 0x65 | 0x75 => {
                    write = false;
                    old - src
                }
                0x10 | 0x40 | 0x50 | 0x60 | 0x70 => old + src,
                0x14 | 0x44 | 0x54 | 0x64 | 0x74 => old - src,
                0x11 => rounded(old),
                0x13 => 0,
                0x22 => old >> 1,
                0x32 => old << 1,
                0x26 => old.abs(),
                0x36 => -old,
                _ => return Err(Fault::Unsupported("DSP ALU opcode")),
            }
        };
        let value = wide(value);
        if write {
            c.acc[dest] = value;
        }
        c.zero = value == 0;
        c.negative = value < 0;
        Ok(())
    }

    /// Execute until WAIT, STOP or a bounded instruction budget. For this
    /// first effects path a new 32-sample block wakes a waiting processor.
    pub fn process(
        &mut self,
        mut mix: Option<&mut MixBuffer>,
        bus: &mut dma::Bus<'_>,
    ) -> GuestResult<()> {
        if !self.running() {
            return Ok(());
        }
        for _ in 0..LIMIT {
            let pc = self.core.pc;
            let op = self.fetch()?;
            let repeat = self.core.rep;
            match op {
                0 => (),
                0x86 => return Ok(()),
                0x87 => {
                    self.core.stopped = true;
                    return Ok(());
                }
                0x0c => {
                    self.core.pc = self
                        .core
                        .calls
                        .pop()
                        .ok_or(Fault::Unsupported("DSP return stack empty"))?
                }
                // MOVEP to/from the top 64 words of X peripheral space.
                _ if op & 0xffc0c0 == 0x08c000 || op & 0xffc0c0 == 0x084000 => {
                    let reg = ((op >> 8) & 63) as usize;
                    let port = 0xffffc0 | (op & 63);
                    if op & 0x8000 != 0 {
                        self.peripheral_write(port, self.get(reg)?, &mut mix, bus)?;
                    } else {
                        self.set(reg, self.dma.peripheral(port)?)?;
                    }
                }
                _ if op & 0xffff80 == 0x08f480 => {
                    let v = self.fetch()?;
                    self.peripheral_write(0xffffc0 | (op & 63), v, &mut mix, bus)?;
                }
                // JCLR / JSET #bit,X:pp,target
                _ if op & 0xffc0c0 == 0x0a8080 && op & 31 < 24 => {
                    let target = self.fetch()?;
                    let value = self.dma.peripheral(0xffffc0 | ((op >> 8) & 63))?;
                    if (value & (1 << (op & 31)) != 0) == (op & 32 != 0) {
                        if target >= 4096 {
                            return Err(Fault::Unsupported("DSP bit jump target"));
                        }
                        self.core.pc = target;
                    }
                }
                0x0c0000..=0x0c0fff => self.core.pc = op & 4095,
                0x0d0000..=0x0d0fff => {
                    if self.core.calls.len() >= 16 {
                        return Err(Fault::Unsupported("DSP call stack overflow"));
                    }
                    self.core.calls.push(self.core.pc);
                    self.core.pc = op & 4095;
                }
                0x0e0000..=0x0effff => {
                    let branch = match (op >> 12) & 15 {
                        2 => !self.core.zero,
                        10 => self.core.zero,
                        3 => !self.core.negative,
                        11 => self.core.negative,
                        _ => return Err(Fault::Unsupported("DSP branch condition")),
                    };
                    if branch {
                        self.core.pc = op & 4095;
                    }
                }
                _ if op & 0xff00d0 == 0x060080 => {
                    let count = ((op >> 8) & 255) | ((op & 15) << 8);
                    if count == 0 || repeat != 0 {
                        return Err(Fault::Unsupported("DSP loop count"));
                    }
                    if op & 32 != 0 {
                        self.core.rep = count;
                    } else {
                        let end = self.fetch()?;
                        if end < self.core.pc || end >= 4096 || self.core.loops.len() >= 8 {
                            return Err(Fault::Unsupported("DSP loop range"));
                        }
                        self.core.loops.push(Loop {
                            start: self.core.pc,
                            end,
                            left: count,
                        });
                    }
                }
                _ => {
                    let mv = self.transfer(op, &mix)?;
                    self.alu(op as u8)?;
                    match mv {
                        Transfer::None => (),
                        Transfer::Register(i, v) => self.set(i, v)?,
                        Transfer::Store(false, addr, v) if addr >= 0xffffc0 => {
                            self.peripheral_write(addr, v, &mut mix, bus)?
                        }
                        Transfer::Store(y, addr, v) => self.store(y, addr, v, &mut mix)?,
                    }
                }
            }
            if repeat != 0 {
                self.core.rep -= 1;
                if repeat > 1 {
                    self.core.pc = pc;
                    continue;
                }
            }
            if let Some(frame) = self.core.loops.last_mut() {
                if self.core.pc == frame.end + 1 {
                    frame.left -= 1;
                    if frame.left == 0 {
                        self.core.loops.pop();
                    } else {
                        self.core.pc = frame.start;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::snapshot::{Decoder, Snapshot};
    fn run(words: &[u32]) -> Dsp {
        let mut dsp = Dsp::new(true);
        for (i, &word) in words.iter().enumerate() {
            dsp.write(0xa000 + i as u32 * 4, word).unwrap();
        }
        dsp.write(0xfffc, 3).unwrap();
        dsp.process(None, &mut dma::Bus::new(&[])).unwrap();
        dsp
    }
    #[test]
    fn fractional_multiply_parallel_read_and_accumulation() {
        let d = run(&[
            0x244000, // #0.5,X0
            0x268000, // #-1,Y0
            0x2000d0, // MPY Y0,X0,A
            0x5601d2, // MAC Y0,X0,A A,X:1 (pre-MAC value)
            0x560200, // A,X:2
            0x200036, // NEG A (positive 1.0, requires limiting on store)
            0x5e0700, // A,Y:7
            0x87,
        ]);
        assert_eq!(d.read(4), Some(0xc00000));
        assert_eq!(d.read(8), Some(0x800000));
        assert_eq!(d.read(0x601c), Some(0x7fffff));
        assert!(!d.running());
    }
    #[test]
    fn wait_resume_preserves_loop_and_raw_state() {
        let d = run(&[0x2e4000, 0x060380, 4, 0x86, 0x200022, 0x560000, 0x87]);
        let mut bytes = vec![];
        d.encode(&mut bytes);
        let mut input = Decoder::new(&bytes);
        let mut d = Dsp::decode(&mut input).unwrap();
        input.finish().unwrap();
        assert_eq!(d.core.loops[0].left, 3);
        for _ in 0..3 {
            d.process(None, &mut dma::Bus::new(&[])).unwrap();
        }
        assert_eq!(d.read(0), Some(0x080000));
        assert!(d.core.loops.is_empty());
        assert!(!d.running());
        d.write(0xfffc, 0);
        assert_eq!(d.core.pc, 0);
        assert_eq!(d.read(0xa000), Some(0x2e4000));
    }
    #[test]
    fn repeated_shifts_branch_call_and_return() {
        let d = run(&[
            0x2e4000, 0x0d0006, 0x0e2004, 0xffffff, 0x560000, 0x87, 0x0603a0, 0x200022, 0x0c,
        ]);
        assert_eq!(d.read(0), Some(0x080000));
    }
    #[test]
    fn rejects_bad_ranges_and_bounds_busy_loops() {
        let mut d = Dsp::new(true);
        assert!(d.write(0x6400, 0).is_none());
        assert!(d.read(0x3000).is_none());
        assert!(d.write(0xa001, 0).is_none());
        d.write(0xa000, 0xff0c0000);
        assert_eq!(d.read(0xa000), Some(0x0c0000));
        d.write(0xfffc, 3);
        d.process(None, &mut dma::Bus::new(&[])).unwrap();
        assert_eq!(d.core.pc, 0);
        d.write(0xa000, 0x56f000);
        d.write(0xa004, 0x1400);
        assert!(d.process(None, &mut dma::Bus::new(&[])).is_err());
    }
}
