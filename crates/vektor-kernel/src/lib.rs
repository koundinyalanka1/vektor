//! Native, ordinal-indexed Xbox kernel services. Device effects return to the core.
#![forbid(unsafe_code)]
mod memory;
mod storage;
mod threads;
use std::{collections::VecDeque, path::PathBuf};
use vektor_loader::Media;
const INVALID: u32 = 0xc000000d;
const INVALID_HANDLE: u32 = 0xc0000008;
const ACCESS: u32 = 0xc0000005;
const NOT_SUPPORTED: u32 = 0xc00000bb;
const NO_MEMORY: u32 = 0xc0000017;
use vektor_common::{CPU_HZ, Fault, GuestResult};
use vektor_cpu::{EAX, ECX, EDX, ESP, X86Cpu};
use vektor_mem::{KERNEL, XboxMemory};

const TICK_PA: u32 = 0x800;
const HARDWARE_PA: u32 = 0x810;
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
    Terminate,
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
    171=>MmFreeContiguousMemory(Stdcall,1),
    173=>MmGetPhysicalAddress(Stdcall,1),
    179=>MmQueryAddressProtect(Stdcall,1),
    180=>MmQueryAllocationSize(Stdcall,1),
    184=>NtAllocateVirtualMemory(Stdcall,5),
    186=>NtClearEvent(Stdcall,1),
    187=>NtClose(Stdcall,1),
    189=>NtCreateEvent(Stdcall,4),
    190=>NtCreateFile(Stdcall,9),
    199=>NtFreeVirtualMemory(Stdcall,3),
    202=>NtOpenFile(Stdcall,6),
    204=>NtProtectVirtualMemory(Stdcall,4),
    219=>NtReadFile(Stdcall,8),
    224=>NtResumeThread(Stdcall,2),
    225=>NtSetEvent(Stdcall,2),
    233=>NtWaitForSingleObject(Stdcall,3),
    234=>NtWaitForSingleObjectEx(Stdcall,4),
    236=>NtWriteFile(Stdcall,8),
    254=>PsCreateSystemThread(Stdcall,5),
    255=>PsCreateSystemThreadEx(Stdcall,10),
    258=>PsTerminateSystemThread(Stdcall,1),
    238=>NtYieldExecution(Stdcall,0),
}
pub fn link(mem: &mut XboxMemory, slots: &[(u32, u16)]) -> GuestResult<()> {
    for &(va, n) in slots {
        let address = match n {
            156 => KERNEL + TICK_PA,
            // XboxHardwareInfo. A clear bit 0 selects direct USB0 ports.
            322 => {
                mem.write_phys(HARDWARE_PA, &[0; 8])?;
                KERNEL + HARDWARE_PA
            }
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
            | 321
            | 323..=326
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
    pub wait: Option<u32>,
    pub suspended: bool,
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
            if !t.suspended && t.wake <= now && (best.is_none() || t.priority > priority) {
                best = Some(i);
                priority = t.priority;
            }
        }
        let mut thread = self.queue.remove(best?)?;
        thread.wait = None;
        Some(thread)
    }
    pub fn deadline(&self, now: u64) -> Option<u64> {
        self.queue.iter().map(|t| t.wake).filter(|&t| t > now).min()
    }
}

pub struct KernelState {
    pub scheduler: ThreadScheduler,
    pub cycles: u64,
    storage: storage::Storage,
    objects: threads::Objects,
    memory: memory::MemoryManager,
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
            wait: None,
            suspended: false,
        });
        Self {
            scheduler,
            cycles: 0,
            storage: storage::Storage::default(),
            objects: threads::Objects::default(),
            memory: memory::MemoryManager::new(start, limit),
        }
    }
    pub fn mount(&mut self, media: Option<Media>, save: Option<PathBuf>, title: u32) {
        self.storage.mount(media, save, format!("{title:08X}"))
    }
    pub fn advance(&mut self, mem: &mut XboxMemory, cycles: u64) -> GuestResult<()> {
        self.cycles += cycles;
        let ms = self.cycles / (CPU_HZ / 1000);
        mem.write_phys(TICK_PA, &(ms as u32).to_le_bytes())
    }
    pub fn dispatch(
        &mut self,
        n: u16,
        t: &mut Thread,
        mem: &mut XboxMemory,
    ) -> GuestResult<Effect> {
        if n == 258 {
            self.terminate(t.id);
            return Ok(Effect::Terminate);
        }
        let export = EXPORTS
            .get(n as usize)
            .copied()
            .flatten()
            .ok_or(Fault::Ordinal(n))?;
        let cpu = &mut t.cpu;
        let sp = cpu.gpr[ESP];
        let ret = mem.read_word(sp)?;
        let mut a = [0; 10];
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
                if a[1] != 0 || t.irql > 1 {
                    NOT_SUPPORTED
                } else {
                    match self.delay(mem, a[2]) {
                        Ok(deadline) => {
                            effect = Effect::SleepUntil(deadline);
                            0
                        }
                        Err(status) => status,
                    }
                }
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
            165 => self.memory.contiguous(a[0], 0, u32::MAX, 0, 4),
            166 => self.memory.contiguous(a[0], a[1], a[2], a[3], a[4]),
            171 => {
                self.memory.free_contiguous(a[0]);
                0
            }
            173 => mem.physical(a[0])?,
            179 | 180 => self.memory.query(a[0], n == 180),
            184 | 199 | 204 => self
                .memory
                .virtual_call(n, &a, mem)
                .unwrap_or_else(|status| status),
            186 | 187 | 189 | 224 | 225 | 233 | 234 | 254 | 255 => self
                .object_call(n, &a, mem, t)
                .unwrap_or_else(|status| status),
            190 | 202 | 219 | 236 => {
                let handle = if matches!(n, 190 | 202) {
                    self.new_handle()
                } else {
                    Ok(a[0])
                };
                match handle {
                    Ok(h) => self.storage.call(n, &a, mem, h),
                    Err(status) => status,
                }
            }
            238 => {
                effect = Effect::Yield;
                0
            }
            _ => return Err(Fault::Ordinal(n)),
        };
        let cpu = &mut t.cpu;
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
                wait: None,
                suspended: false,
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
        k.dispatch(165, &mut t, &mut m).unwrap();
        assert_eq!(
            (t.cpu.eip, t.cpu.gpr[ESP], t.cpu.gpr[EAX]),
            (0x10100, sp + 8, KERNEL + 0x19000)
        );
        assert_eq!(k.dispatch(350, &mut t, &mut m), Err(Fault::Ordinal(350)));
    }
}
