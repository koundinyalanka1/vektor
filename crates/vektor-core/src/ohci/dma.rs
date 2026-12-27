//! OHCI 1.0a general transfer descriptors and done queue. Endpoints and
//! transfer buffers refer to physical RAM. No address is a host pointer.
use super::{Ohci, WDH, xid::Reply};
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

const LIMIT: usize = 256;
const STALL: u32 = 4;
const NO_DEVICE: u32 = 5;
const UNDERRUN: u32 = 9;
const OVERRUN: u32 = 8;

fn bytes(mem: &XboxMemory, start: u32, count: usize) -> GuestResult<&[u8]> {
    mem.ram()
        .get(start as usize..)
        .and_then(|s| s.get(..count))
        .ok_or(Fault::Read(start))
}
fn word(mem: &XboxMemory, at: u32) -> GuestResult<u32> {
    Ok(u32::from_le_bytes(bytes(mem, at, 4)?.try_into().unwrap()))
}
fn descriptor(mem: &XboxMemory, at: u32) -> GuestResult<[u32; 4]> {
    let raw = bytes(mem, at, 16)?;
    Ok(std::array::from_fn(|i| {
        u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}
fn put(mem: &mut XboxMemory, addr: u32, value: u32) -> GuestResult<()> {
    mem.write_phys(addr, &value.to_le_bytes())
}

/// The first fragment runs up to a 4 KiB boundary. The second page is
/// selected by BufferEnd and need not be adjacent or higher in RAM.
struct Buffer {
    start: u32,
    second: u32,
    split: usize,
    length: usize,
}
impl Buffer {
    fn new(mem: &XboxMemory, start: u32, end: u32) -> GuestResult<Self> {
        let second = end & !4095;
        let (split, rest) = if start == 0 {
            (0, 0)
        } else if start & !4095 == second {
            (
                (end.checked_sub(start).ok_or(Fault::Read(start))? + 1) as usize,
                0,
            )
        } else {
            (
                (4096 - (start & 4095)) as usize,
                ((end & 4095) + 1) as usize,
            )
        };
        bytes(mem, start, split)?;
        if rest > 0 {
            bytes(mem, second, rest)?;
        }
        Ok(Self {
            start,
            second,
            split,
            length: split + rest,
        })
    }
    fn get(&self, mem: &XboxMemory, dest: &mut [u8]) -> GuestResult<()> {
        let n = self.split.min(dest.len());
        dest[..n].copy_from_slice(bytes(mem, self.start, n)?);
        if dest.len() > n {
            let tail = bytes(mem, self.second, dest.len() - n)?;
            dest[n..].copy_from_slice(tail);
        }
        Ok(())
    }
    fn set(&self, mem: &mut XboxMemory, src: &[u8]) -> GuestResult<()> {
        let n = self.split.min(src.len());
        mem.write_phys(self.start, &src[..n])?;
        if src.len() > n {
            mem.write_phys(self.second, &src[n..])?;
        }
        Ok(())
    }
    fn remaining(&self, transferred: usize) -> u32 {
        if transferred == self.length {
            0
        } else if transferred < self.split {
            self.start + transferred as u32
        } else {
            self.second + (transferred - self.split) as u32
        }
    }
}

impl Ohci {
    pub(super) fn service(
        &mut self,
        mem: &mut XboxMemory,
        reports: &[[u8; 20]; 4],
    ) -> GuestResult<()> {
        bytes(mem, self.hcca, 256)?;
        mem.write_phys(self.hcca + 0x80, &u32::from(self.frame).to_le_bytes())?;
        if self.delay > 0 && self.delay < 7 {
            self.delay -= 1;
        }
        if self.control & 0x10 != 0 && self.command & 2 != 0 {
            self.control_current = self.control_head;
            self.command &= !2;
            if self.walk(mem, reports, self.control_current, false)? {
                self.command |= 2;
            }
            self.control_current = 0;
        }
        if self.control & 4 != 0 {
            let head = word(mem, self.hcca + 4 * u32::from(self.frame & 31))? & !15;
            self.walk(mem, reports, head, true)?;
        }
        if self.done != 0 && self.delay == 0 && self.status & WDH == 0 {
            let other_irq = self.status & self.enabled & 0x7fff_ffff != 0;
            put(mem, self.hcca + 0x84, self.done | u32::from(other_irq))?;
            self.done = 0;
            self.delay = 7;
            self.status |= WDH;
        }
        Ok(())
    }

    fn walk(
        &mut self,
        mem: &mut XboxMemory,
        reports: &[[u8; 20]; 4],
        mut ed: u32,
        periodic: bool,
    ) -> GuestResult<bool> {
        let mut budget = LIMIT;
        let mut retry = false;
        while ed != 0 {
            budget = budget.checked_sub(1).ok_or(Fault::Read(ed))?;
            let [flags, tail, mut head, next] = descriptor(mem, ed)?;
            if flags & 0xc000 == 0 {
                // skip disabled endpoints and isochronous EDs
                while head & 1 == 0 && head & !15 != tail & !15 {
                    let td = head & !15;
                    if td == 0 {
                        return Err(Fault::Read(td));
                    }
                    budget = budget.checked_sub(1).ok_or(Fault::Read(td))?;
                    let [info, cbp, link, end] = descriptor(mem, td)?;
                    let buffer = Buffer::new(mem, cbp, end)?;
                    let address = (flags & 127) as u8;
                    let ep = (flags >> 7) & 15;
                    let pid = match (flags >> 11) & 3 {
                        0 => (info >> 19) & 3,
                        fixed => fixed,
                    };
                    let mut packet = [0; 64];
                    let len = buffer.length.min(packet.len());
                    let data = &mut packet[..len];
                    if pid != 2 {
                        buffer.get(mem, data)?;
                    }
                    let device = self
                        .ports
                        .iter_mut()
                        .enumerate()
                        .find(|(_, port)| port.enabled() && port.pad.address == address);
                    let (condition, count) = if let Some((i, port)) = device {
                        let max_packet = ((flags >> 16) & 0x7ff) as usize;
                        if max_packet == 0 || max_packet > 64 || (pid != 2 && buffer.length > 64) {
                            (OVERRUN, 0)
                        } else {
                            match port.pad.transfer(ep, pid, data, &reports[i ^ 2]) {
                                Reply::Nak => {
                                    retry = true;
                                    break;
                                }
                                Reply::Stall => (STALL, 0),
                                Reply::Ack(n) => {
                                    if pid == 2 {
                                        buffer.set(mem, &data[..n])?;
                                    }
                                    let short = n < buffer.length && info & (1 << 18) == 0;
                                    (if short { UNDERRUN } else { 0 }, n)
                                }
                            }
                        }
                    } else {
                        (NO_DEVICE, 0)
                    };
                    // A successful packet advances the data toggle. T[1] selects
                    // explicit DATA0/1, otherwise use the endpoint's carry bit.
                    let toggle = if info & (1 << 25) != 0 {
                        (info >> 23) & 2
                    } else {
                        head & 2
                    };
                    let carry = if condition == 0 { toggle ^ 2 } else { head & 2 };
                    head = (link & !15) | carry | u32::from(condition != 0);
                    put(mem, td, (info & 0x03ff_ffff) | (condition << 28))?;
                    put(mem, td + 4, buffer.remaining(count))?;
                    put(mem, td + 8, self.done)?;
                    put(mem, ed + 8, head)?;
                    self.done = td;
                    self.delay = self.delay.min(((info >> 21) & 7) as u8);
                    if periodic {
                        break;
                    }
                }
            }
            ed = next & !15;
        }
        Ok(retry)
    }
}
