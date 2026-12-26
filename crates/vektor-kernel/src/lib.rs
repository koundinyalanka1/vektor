//! Native, ordinal-indexed Xbox kernel services. Device effects return to the core.
#![forbid(unsafe_code)]
use std::collections::VecDeque;
use vektor_common::{CPU_HZ, Fault, GuestResult};
use vektor_cpu::{EAX, ECX, EDX, ESP, X86Cpu};
use vektor_mem::{KERNEL, PAGE, XboxMemory};

const TICK_PA: u32 = 0x800;
const COUNTER_HZ: u64 = 3_375_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    Continue,
    Display {
        format: u32,
        pitch: u32,
        physical: u32,
    },
    Yield,
    SleepUntil(u64),
    Halt,
}
#[derive(Clone, Copy, Debug)]
pub enum Abi {
    Stdcall,
    Fastcall,
    Cdecl,
}
#[derive(Clone, Copy)]
pub struct Export {
    pub name: &'static str,
    pub abi: Abi,
    pub words: usize,
}
macro_rules! exports {
    ($($n:literal => $name:ident($abi:ident,$words:literal)),* $(,)?)=>{
        pub const EXPORTS:[Option<Export>;0x177]={
            let mut table=[None;0x177];
            $(table[$n]=Some(Export{name:stringify!($name),abi:Abi::$abi,words:$words});)*
            table
        };
    }
}
exports! {
    3=>AvSetDisplayMode(Stdcall,6),
    49=>HalReturnToFirmware(Stdcall,1),
    99=>KeDelayExecutionThread(Stdcall,3),
    103=>KeGetCurrentIrql(Stdcall,0),
    126=>KeQueryPerformanceCounter(Stdcall,0),
    127=>KeQueryPerformanceFrequency(Stdcall,0),
    165=>MmAllocateContiguousMemory(Stdcall,1),
    166=>MmAllocateContiguousMemoryEx(Stdcall,5),
    173=>MmGetPhysicalAddress(Stdcall,1),
    238=>NtYieldExecution(Stdcall,0),
}
pub fn link(mem: &mut XboxMemory, slots: &[(u32, u16)]) -> GuestResult<()> {
    for &(va, n) in slots {
        let address = match n {
            156 => KERNEL + TICK_PA,
            // Do not make data imports point at function sentinels.
            16
            | 22
            | 30
            | 31
            | 40..=42
            | 64
            | 70
            | 71
            | 88
            | 89
            | 102
            | 120
            | 154
            | 157
            | 162
            | 164
            | 240
            | 245
            | 249
            | 259
            | 321..=326
            | 353..=357 => return Err(Fault::Ordinal(n)),
            1..=0x176 => KERNEL | n as u32,
            _ => return Err(Fault::Ordinal(n)),
        };
        mem.write_phys(mem.physical(va)?, &address.to_le_bytes())?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Thread {
    pub id: u32,
    pub priority: u8,
    pub irql: u8,
    pub cpu: X86Cpu,
    pub wake: u64,
}
#[derive(Default)]
pub struct ThreadScheduler {
    queue: VecDeque<Thread>,
}
impl ThreadScheduler {
    pub fn enqueue(&mut self, thread: Thread) {
        self.queue.push_back(thread)
    }
    pub fn next(&mut self, now: u64) -> Option<Thread> {
        let mut best = None;
        let mut priority = 0;
        for (i, t) in self.queue.iter().enumerate() {
            if t.wake <= now && (best.is_none() || t.priority > priority) {
                best = Some(i);
                priority = t.priority;
            }
        }
        self.queue.remove(best?)
    }
    pub fn deadline(&self, now: u64) -> Option<u64> {
        self.queue.iter().map(|t| t.wake).filter(|&t| t > now).min()
    }
}

pub struct KernelState {
    pub scheduler: ThreadScheduler,
    pub cycles: u64,
    free: u32,
    limit: u32,
}
impl KernelState {
    pub fn boot(cpu: X86Cpu, start: u32, limit: u32) -> Self {
        let mut scheduler = ThreadScheduler::default();
        scheduler.enqueue(Thread {
            id: 1,
            priority: 8,
            irql: 0,
            cpu,
            wake: 0,
        });
        Self {
            scheduler,
            cycles: 0,
            free: start,
            limit,
        }
    }
    pub fn advance(&mut self, mem: &mut XboxMemory, cycles: u64) -> GuestResult<()> {
        self.cycles += cycles;
        let ms = self.cycles / (CPU_HZ / 1000);
        mem.write_phys(TICK_PA, &(ms as u32).to_le_bytes())
    }
    fn allocate(&mut self, n: u32, low: u32, high: u32, alignment: u32) -> Option<u32> {
        let align = alignment.max(PAGE as u32);
        if n == 0 || !align.is_power_of_two() {
            return None;
        }
        let start = self.free.max(low).checked_next_multiple_of(align)?;
        let end = start
            .checked_add(n)?
            .checked_next_multiple_of(PAGE as u32)?;
        if end > self.limit || end - 1 > high {
            return None;
        }
        self.free = end;
        Some(KERNEL + start)
    }
    pub fn dispatch(&mut self, n: u16, t: &mut Thread, mem: &XboxMemory) -> GuestResult<Effect> {
        let export = EXPORTS
            .get(n as usize)
            .copied()
            .flatten()
            .ok_or(Fault::Ordinal(n))?;
        let cpu = &mut t.cpu;
        let sp = cpu.gpr[ESP];
        let ret = mem.read_word(sp)?;
        let mut a = [0; 6];
        let mut stack = 4;
        for (i, arg) in a.iter_mut().take(export.words).enumerate() {
            if matches!(export.abi, Abi::Fastcall) && i < 2 {
                *arg = cpu.gpr[[ECX, EDX][i]];
            } else {
                *arg = mem.read_word(sp.checked_add(stack).ok_or(Fault::Read(sp))?)?;
                stack += 4;
            }
        }
        let pop = if matches!(export.abi, Abi::Cdecl) {
            4
        } else {
            stack
        };
        let new_sp = sp.checked_add(pop).ok_or(Fault::Read(sp))?;
        let mut effect = Effect::Continue;
        let value = match n {
            3 => {
                effect = Effect::Display {
                    format: a[3],
                    pitch: a[4],
                    physical: a[5],
                };
                0
            }
            49 => {
                effect = Effect::Halt;
                0
            }
            99 => {
                let lo = mem.read_word(a[2])? as u64;
                let hi = mem.read_word(a[2].checked_add(4).ok_or(Fault::Read(a[2]))?)? as u64;
                let ticks = ((hi << 32) | lo) as i64;
                if ticks > 0 || a[1] != 0 || t.irql > 1 {
                    return Err(Fault::Unsupported("absolute, alertable or high-IRQL delay"));
                }
                let delay =
                    (u128::from(ticks.unsigned_abs()) * CPU_HZ as u128).div_ceil(10_000_000);
                effect = Effect::SleepUntil(
                    self.cycles
                        .saturating_add(delay.min(u64::MAX as u128) as u64),
                );
                0
            }
            103 => t.irql as u32,
            126 | 127 => {
                let counter = if n == 127 {
                    COUNTER_HZ
                } else {
                    (self.cycles as u128 * COUNTER_HZ as u128 / CPU_HZ as u128) as u64
                };
                cpu.gpr[EDX] = (counter >> 32) as u32;
                counter as u32
            }
            165 => self.allocate(a[0], 0, u32::MAX, 0).unwrap_or(0),
            166 => {
                if !matches!(a[4], 4 | 0x204 | 0x404) {
                    return Err(Fault::Unsupported("contiguous memory protection"));
                }
                self.allocate(a[0], a[1], a[2], a[3]).unwrap_or(0)
            }
            173 => mem.physical(a[0])?,
            238 => {
                effect = Effect::Yield;
                0
            }
            _ => return Err(Fault::Ordinal(n)),
        };
        cpu.gpr[EAX] = value;
        cpu.gpr[ESP] = new_sp;
        cpu.eip = ret;
        Ok(effect)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn priorities_fifo_and_sleep() {
        let mut s = ThreadScheduler::default();
        for (id, priority, wake) in [(1, 1, 0), (2, 4, 2), (3, 2, 0), (4, 2, 0)] {
            s.enqueue(Thread {
                id,
                priority,
                wake,
                cpu: X86Cpu::default(),
                irql: 0,
            });
        }
        assert_eq!(s.deadline(0), Some(2));
        assert_eq!(s.next(0).unwrap().id, 3);
        assert_eq!(s.next(0).unwrap().id, 4);
        assert_eq!(s.next(2).unwrap().id, 2);
    }
    #[test]
    fn marshals_stack_and_data() {
        let mut m = XboxMemory::new(vektor_common::RamSize::Retail);
        let sp = KERNEL + 0x4000;
        link(&mut m, &[(sp + 32, 156)]).unwrap();
        let mut k = KernelState::boot(X86Cpu::new(0, sp), 0x18220, 0x30000);
        k.advance(&mut m, CPU_HZ).unwrap();
        assert_eq!(m.read_word(m.read_word(sp + 32).unwrap()), Ok(1000));
        let mut t = k.scheduler.next(0).unwrap();
        m.write_word(sp, 0x10100).unwrap();
        m.write_word(sp + 4, 0x2000).unwrap();
        k.dispatch(165, &mut t, &m).unwrap();
        assert_eq!(
            (t.cpu.eip, t.cpu.gpr[ESP], t.cpu.gpr[EAX]),
            (0x10100, sp + 8, KERNEL + 0x19000)
        );
        assert_eq!(k.dispatch(350, &mut t, &m), Err(Fault::Ordinal(350)));
    }
}
