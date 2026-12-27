//! Native, ordinal-indexed Xbox kernel services. Device effects return to the core.
#![forbid(unsafe_code)]
mod apc;
mod atomic;
mod calendar;
mod console;
mod deferred;
mod digest;
mod memory;
mod rtl;
mod sections;
mod storage;
mod threads;
use std::{collections::VecDeque, path::PathBuf};
pub use threads::Wait;
use vektor_loader::Media;
const INVALID: u32 = 0xc000000d;
const INVALID_HANDLE: u32 = 0xc0000008;
const ACCESS: u32 = 0xc0000005;
const NOT_SUPPORTED: u32 = 0xc00000bb;
const NO_MEMORY: u32 = 0xc0000017;
use vektor_common::{CPU_HZ, Fault, GuestResult};
use vektor_cpu::{EAX, ECX, EDX, ESP, X86Cpu};
use vektor_mem::{KERNEL, XboxMemory};

const LAUNCH_PA: u32 = 0x804;
const SYMLINK_TYPE: u32 = KERNEL + 0x920;
const THREAD_TYPE_PA: u32 = 0x900;
const TICK_PA: u32 = 0x800;
const HARDWARE_PA: u32 = 0x810;
const INTERRUPT_PA: u32 = 0x820;
const SYSTEM_PA: u32 = 0x830;
// Start at 2001-11-15 00:00 UTC on every cold boot. NT counts 100 ns from 1601.
const BOOT_TIME: u64 = (11644473600 + 1005782400) * 10_000_000;
fn ticks(cycles: u64) -> u64 {
    (u128::from(cycles) * 10_000_000 / u128::from(CPU_HZ)) as u64
}
fn publish_time(mem: &mut XboxMemory, pa: u32, time: u64) -> GuestResult<()> {
    let mut bytes = [0; 12];
    bytes[..8].copy_from_slice(&time.to_le_bytes());
    bytes[8..].copy_from_slice(&((time >> 32) as u32).to_le_bytes());
    mem.write_phys(pa, &bytes)
}
const COUNTER_HZ: u64 = 3_375_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    Continue,
    Pci([u32; 6]),
    PortBuffer {
        port: u16,
        address: u32,
        count: u32,
        width: u8,
        input: bool,
    },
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
    1=>AvGetSavedDataAddress(Stdcall,0),
    2=>AvSendTVEncoderOption(Stdcall,4),
    3=>AvSetDisplayMode(Stdcall,6),
    4=>AvSetSavedDataAddress(Stdcall,1),
    9=>HalReadSMCTrayState(Stdcall,2),
    14=>ExAllocatePool(Stdcall,1),
    15=>ExAllocatePoolWithTag(Stdcall,2),
    17=>ExFreePool(Stdcall,1),
    19=>ExInterlockedAddLargeInteger(Stdcall,4),
    20=>ExInterlockedAddLargeStatistic(Fastcall,2),
    21=>ExInterlockedCompareExchange64(Fastcall,3),
    23=>ExQueryPoolBlockSize(Stdcall,1),
    24=>ExQueryNonVolatileSetting(Stdcall,5),
    29=>ExSaveNonVolatileSetting(Stdcall,4),
    32=>ExfInterlockedInsertHeadList(Fastcall,2),
    33=>ExfInterlockedInsertTailList(Fastcall,2),
    34=>ExfInterlockedRemoveHeadList(Fastcall,1),
    39=>HalDisableSystemInterrupt(Stdcall,1),
    43=>HalEnableSystemInterrupt(Stdcall,2),
    44=>HalGetInterruptVector(Stdcall,2),
    45=>HalReadSMBusValue(Stdcall,4),
    46=>HalReadWritePCISpace(Stdcall,6),
    47=>HalRegisterShutdownNotification(Stdcall,2),
    49=>HalReturnToFirmware(Stdcall,1),
    50=>HalWriteSMBusValue(Stdcall,4),
    51=>InterlockedCompareExchange(Fastcall,3),
    52=>InterlockedDecrement(Fastcall,1),
    53=>InterlockedIncrement(Fastcall,1),
    54=>InterlockedExchange(Fastcall,2),
    55=>InterlockedExchangeAdd(Fastcall,2),
    56=>InterlockedFlushSList(Fastcall,1),
    57=>InterlockedPopEntrySList(Fastcall,1),
    58=>InterlockedPushEntrySList(Fastcall,2),
    67=>IoCreateSymbolicLink(Stdcall,2),
    69=>IoDeleteSymbolicLink(Stdcall,1),
    97=>KeCancelTimer(Stdcall,1),
    98=>KeConnectInterrupt(Stdcall,1),
    99=>KeDelayExecutionThread(Stdcall,3),
    100=>KeDisconnectInterrupt(Stdcall,1),
    101=>KeEnterCriticalRegion(Stdcall,0),
    103=>KeGetCurrentIrql(Stdcall,0),
    104=>KeGetCurrentThread(Stdcall,0),
    107=>KeInitializeDpc(Stdcall,3),
    108=>KeInitializeEvent(Stdcall,3),
    109=>KeInitializeInterrupt(Stdcall,7),
    110=>KeInitializeMutant(Stdcall,2),
    112=>KeInitializeSemaphore(Stdcall,3),
    113=>KeInitializeTimerEx(Stdcall,2),
    119=>KeInsertQueueDpc(Stdcall,3),
    121=>KeIsExecutingDpc(Stdcall,0),
    122=>KeLeaveCriticalRegion(Stdcall,0),
    123=>KePulseEvent(Stdcall,3),
    125=>KeQueryInterruptTime(Stdcall,0),
    126=>KeQueryPerformanceCounter(Stdcall,0),
    127=>KeQueryPerformanceFrequency(Stdcall,0),
    128=>KeQuerySystemTime(Stdcall,1),
    129=>KeRaiseIrqlToDpcLevel(Stdcall,0),
    131=>KeReleaseMutant(Stdcall,4),
    132=>KeReleaseSemaphore(Stdcall,4),
    137=>KeRemoveQueueDpc(Stdcall,1),
    138=>KeResetEvent(Stdcall,1),
    145=>KeSetEvent(Stdcall,3),
    149=>KeSetTimer(Stdcall,4),
    150=>KeSetTimerEx(Stdcall,5),
    158=>KeWaitForMultipleObjects(Stdcall,8),
    159=>KeWaitForSingleObject(Stdcall,5),
    160=>KfRaiseIrql(Fastcall,1),
    161=>KfLowerIrql(Fastcall,1),
    165=>MmAllocateContiguousMemory(Stdcall,1),
    166=>MmAllocateContiguousMemoryEx(Stdcall,5),
    167=>MmAllocateSystemMemory(Stdcall,2),
    168=>MmClaimGpuInstanceMemory(Stdcall,2),
    169=>MmCreateKernelStack(Stdcall,2),
    170=>MmDeleteKernelStack(Stdcall,2),
    171=>MmFreeContiguousMemory(Stdcall,1),
    172=>MmFreeSystemMemory(Stdcall,2),
    173=>MmGetPhysicalAddress(Stdcall,1),
    174=>MmIsAddressValid(Stdcall,1),
    179=>MmQueryAddressProtect(Stdcall,1),
    180=>MmQueryAllocationSize(Stdcall,1),
    181=>MmQueryStatistics(Stdcall,1),
    184=>NtAllocateVirtualMemory(Stdcall,5),
    185=>NtCancelTimer(Stdcall,2),
    186=>NtClearEvent(Stdcall,1),
    187=>NtClose(Stdcall,1),
    189=>NtCreateEvent(Stdcall,4),
    190=>NtCreateFile(Stdcall,9),
    192=>NtCreateMutant(Stdcall,3),
    193=>NtCreateSemaphore(Stdcall,4),
    194=>NtCreateTimer(Stdcall,3),
    196=>NtDeviceIoControlFile(Stdcall,10),
    198=>NtFlushBuffersFile(Stdcall,2),
    199=>NtFreeVirtualMemory(Stdcall,3),
    201=>NtOpenDirectoryObject(Stdcall,2),
    202=>NtOpenFile(Stdcall,6),
    203=>NtOpenSymbolicLinkObject(Stdcall,2),
    204=>NtProtectVirtualMemory(Stdcall,4),
    205=>NtPulseEvent(Stdcall,2),
    206=>NtQueueApcThread(Stdcall,5),
    207=>NtQueryDirectoryFile(Stdcall,10),
    208=>NtQueryDirectoryObject(Stdcall,6),
    209=>NtQueryEvent(Stdcall,2),
    210=>NtQueryFullAttributesFile(Stdcall,2),
    211=>NtQueryInformationFile(Stdcall,5),
    213=>NtQueryMutant(Stdcall,2),
    214=>NtQuerySemaphore(Stdcall,2),
    215=>NtQuerySymbolicLinkObject(Stdcall,3),
    216=>NtQueryTimer(Stdcall,2),
    217=>NtQueryVirtualMemory(Stdcall,2),
    218=>NtQueryVolumeInformationFile(Stdcall,5),
    219=>NtReadFile(Stdcall,8),
    221=>NtReleaseMutant(Stdcall,2),
    222=>NtReleaseSemaphore(Stdcall,3),
    224=>NtResumeThread(Stdcall,2),
    225=>NtSetEvent(Stdcall,2),
    226=>NtSetInformationFile(Stdcall,5),
    229=>NtSetTimerEx(Stdcall,8),
    230=>NtSignalAndWaitForSingleObjectEx(Stdcall,5),
    233=>NtWaitForSingleObject(Stdcall,3),
    234=>NtWaitForSingleObjectEx(Stdcall,4),
    235=>NtWaitForMultipleObjectsEx(Stdcall,6),
    236=>NtWriteFile(Stdcall,8),
    238=>NtYieldExecution(Stdcall,0),
    254=>PsCreateSystemThread(Stdcall,5),
    255=>PsCreateSystemThreadEx(Stdcall,10),
    256=>PsQueryStatistics(Stdcall,1),
    258=>PsTerminateSystemThread(Stdcall,1),
    260=>RtlAnsiStringToUnicodeString(Stdcall,3),
    261=>RtlAppendStringToString(Stdcall,2),
    262=>RtlAppendUnicodeStringToString(Stdcall,2),
    263=>RtlAppendUnicodeToString(Stdcall,2),
    267=>RtlCharToInteger(Stdcall,3),
    268=>RtlCompareMemory(Stdcall,3),
    269=>RtlCompareMemoryUlong(Stdcall,3),
    270=>RtlCompareString(Stdcall,3),
    271=>RtlCompareUnicodeString(Stdcall,3),
    272=>RtlCopyString(Stdcall,2),
    273=>RtlCopyUnicodeString(Stdcall,2),
    274=>RtlCreateUnicodeString(Stdcall,2),
    275=>RtlDowncaseUnicodeChar(Stdcall,1),
    276=>RtlDowncaseUnicodeString(Stdcall,3),
    277=>RtlEnterCriticalSection(Stdcall,1),
    278=>RtlEnterCriticalSectionAndRegion(Stdcall,1),
    279=>RtlEqualString(Stdcall,3),
    280=>RtlEqualUnicodeString(Stdcall,3),
    281=>RtlExtendedIntegerMultiply(Stdcall,3),
    282=>RtlExtendedLargeIntegerDivide(Stdcall,4),
    283=>RtlExtendedMagicDivide(Stdcall,5),
    284=>RtlFillMemory(Stdcall,3),
    285=>RtlFillMemoryUlong(Stdcall,3),
    286=>RtlFreeAnsiString(Stdcall,1),
    287=>RtlFreeUnicodeString(Stdcall,1),
    289=>RtlInitAnsiString(Stdcall,2),
    290=>RtlInitUnicodeString(Stdcall,2),
    291=>RtlInitializeCriticalSection(Stdcall,1),
    292=>RtlIntegerToChar(Stdcall,4),
    293=>RtlIntegerToUnicodeString(Stdcall,3),
    294=>RtlLeaveCriticalSection(Stdcall,1),
    295=>RtlLeaveCriticalSectionAndRegion(Stdcall,1),
    296=>RtlLowerChar(Stdcall,1),
    297=>RtlMapGenericMask(Stdcall,2),
    298=>RtlMoveMemory(Stdcall,3),
    299=>RtlMultiByteToUnicodeN(Stdcall,5),
    300=>RtlMultiByteToUnicodeSize(Stdcall,3),
    301=>RtlNtStatusToDosError(Stdcall,1),
    304=>RtlTimeFieldsToTime(Stdcall,2),
    305=>RtlTimeToTimeFields(Stdcall,2),
    306=>RtlTryEnterCriticalSection(Stdcall,1),
    307=>RtlUlongByteSwap(Fastcall,1),
    308=>RtlUnicodeStringToAnsiString(Stdcall,3),
    309=>RtlUnicodeStringToInteger(Stdcall,3),
    310=>RtlUnicodeToMultiByteN(Stdcall,5),
    311=>RtlUnicodeToMultiByteSize(Stdcall,3),
    313=>RtlUpcaseUnicodeChar(Stdcall,1),
    314=>RtlUpcaseUnicodeString(Stdcall,3),
    315=>RtlUpcaseUnicodeToMultiByteN(Stdcall,5),
    316=>RtlUpperChar(Stdcall,1),
    317=>RtlUpperString(Stdcall,2),
    318=>RtlUshortByteSwap(Fastcall,1),
    320=>RtlZeroMemory(Stdcall,2),
    327=>XeLoadSection(Stdcall,1),
    328=>XeUnloadSection(Stdcall,1),
    329=>READ_PORT_BUFFER_UCHAR(Stdcall,3),
    330=>READ_PORT_BUFFER_USHORT(Stdcall,3),
    331=>READ_PORT_BUFFER_ULONG(Stdcall,3),
    332=>WRITE_PORT_BUFFER_UCHAR(Stdcall,3),
    333=>WRITE_PORT_BUFFER_USHORT(Stdcall,3),
    334=>WRITE_PORT_BUFFER_ULONG(Stdcall,3),
    335=>XcSHAInit(Stdcall,1),
    336=>XcSHAUpdate(Stdcall,3),
    337=>XcSHAFinal(Stdcall,2),
    366=>HalWriteSMCScratchRegister(Stdcall,1),
}
pub fn link(mem: &mut XboxMemory, slots: &[(u32, u16)]) -> GuestResult<()> {
    for &(va, n) in slots {
        let address = match n {
            120 => INTERRUPT_PA + KERNEL,
            154 => {
                publish_time(mem, SYSTEM_PA, BOOT_TIME)?;
                SYSTEM_PA + KERNEL
            }
            156 => KERNEL + TICK_PA,
            164 => {
                // A cold launch has no handoff page. The export is the
                // writable pointer variable, not the page it may name.
                mem.write_phys(LAUNCH_PA, &[0; 4])?;
                KERNEL + LAUNCH_PA
            }
            249 => {
                mem.write_phys(SYMLINK_TYPE - KERNEL, &[0; 24])?;
                mem.write_phys(SYMLINK_TYPE - KERNEL + 24, b"Symb")?;
                SYMLINK_TYPE
            }
            259 => {
                // Native HLE owns object lifetime. Guest code identifies the
                // object type by this stable address, never a host pointer.
                mem.write_phys(THREAD_TYPE_PA, &[0; 24])?;
                mem.write_phys(THREAD_TYPE_PA + 24, b"Thre")?;
                KERNEL + THREAD_TYPE_PA
            }
            // XboxHardwareInfo. A clear bit 0 selects direct USB0 ports.
            322 => {
                mem.write_phys(HARDWARE_PA, &[0; 8])?;
                KERNEL + HARDWARE_PA
            }
            324 => {
                // Synthetic retail version tuple, without any kernel binary.
                mem.write_phys(
                    0x850,
                    [1u16, 0, 5838, 1].map(u16::to_le_bytes).as_flattened(),
                )?;
                KERNEL + 0x850
            }
            326 => {
                let path = b"\\Device\\CdRom0\\default.xbe\0";
                let size = path.len() as u32;
                mem.write_phys(
                    0x860,
                    [(size << 16) | (size - 1), KERNEL + 0x870]
                        .map(u32::to_le_bytes)
                        .as_flattened(),
                )?;
                mem.write_phys(0x870, path)?;
                KERNEL + 0x860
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
            | 157
            | 162
            | 240
            | 245
            | 321
            | 323
            | 325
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
    pub wait: Option<Wait>,
    pub suspended: bool,
    apc: apc::Apcs,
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
            if t.suspended || t.wake > now {
                continue;
            }
            // A guest at DISPATCH_LEVEL retains the single processor across
            // device deadlines, HLE returns and frame boundaries.
            if t.irql >= 2 {
                best = Some(i);
                break;
            }
            if best.is_none() || t.priority > priority {
                best = Some(i);
                priority = t.priority;
            }
        }
        let mut thread = self.queue.remove(best?)?;
        thread.wait = None;
        thread.apc.alertable = false;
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
    sections: sections::Sections,
    console: console::Console,
    objects: threads::Objects,
    deferred: deferred::Deferred,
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
            apc: Default::default(),
        });
        Self {
            scheduler,
            cycles: 0,
            storage: storage::Storage::default(),
            sections: Default::default(),
            console: console::Console::default(),
            objects: threads::Objects::default(),
            deferred: deferred::Deferred::default(),
            memory: memory::MemoryManager::new(start, limit),
        }
    }
    pub fn set_system_directory(&mut self, root: Option<&std::path::Path>) -> std::io::Result<()> {
        self.storage.system = root.map(Media::system_partition).transpose()?.flatten();
        Ok(())
    }
    pub fn mount(&mut self, media: Option<Media>, save: Option<PathBuf>, title: u32) {
        self.storage.mount(media, save, format!("{title:08X}"));
        self.console = console::Console::load(self.storage.read_settings());
    }
    pub fn advance(&mut self, mem: &mut XboxMemory, cycles: u64) -> GuestResult<()> {
        self.cycles += cycles;
        self.expire_timers();
        self.expire_guest_timers(mem)?;
        let interrupt = ticks(self.cycles);
        publish_time(mem, INTERRUPT_PA, interrupt)?;
        publish_time(mem, SYSTEM_PA, BOOT_TIME + interrupt)?;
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
            if self.raised_callback() {
                return Err(Fault::Unsupported("thread exit in raised callback"));
            }
            self.abandon_guest_mutants(t, mem)?;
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
        let ret = mem.stack_word(cpu.paging(), cpu.stack_address(sp, 4, false)?)?;
        let mut a = [0; 10];
        let mut stack = 4;
        for (i, arg) in a.iter_mut().take(export.words).enumerate() {
            if matches!(export.abi, Abi::Fastcall) && i < 2 {
                *arg = cpu.gpr[[ECX, EDX][i]];
            } else {
                *arg = mem.stack_word(
                    cpu.paging(),
                    cpu.stack_address(cpu.stack_adjust(sp, stack), 4, false)?,
                )?;
                stack += 4;
            }
        }
        let pop = if matches!(export.abi, Abi::Cdecl) {
            4
        } else {
            stack
        };
        let new_sp = cpu.stack_adjust(sp, pop);
        let mut effect = Effect::Continue;
        let value = match n {
            1 | 2 | 4 | 9 | 24 | 29 | 45 | 50 | 366 => self.console_call(n, &a, mem)?,
            3 => {
                effect = Effect::Display {
                    format: a[3],
                    pitch: a[4],
                    physical: a[5],
                };
                0
            }
            14 | 15 => self
                .memory
                .pool(a[0], if n == 15 { a[1] } else { 0 })
                .unwrap_or(0),
            17 => {
                if !self.memory.free_pool(a[0]) {
                    return Err(Fault::Write(a[0]));
                }
                0
            }
            19..=21 | 32..=34 | 51..=58 => {
                let result = atomic::call(n, &a, mem)?;
                if matches!(n, 19 | 21) {
                    cpu.gpr[EDX] = (result >> 32) as u32;
                }
                result as u32
            }
            301 => storage::dos_error(a[0]),
            304 | 305 => calendar::call(n, a[0], a[1], mem)?,
            23 => self.memory.pool_size(a[0]).unwrap_or(0),
            46 => {
                effect = Effect::Pci([a[0], a[1], a[2], a[3], a[4], a[5]]);
                0
            }
            47 => self
                .deferred
                .shutdown
                .register(a[0], a[1] as u8 != 0, mem)?,
            49 => {
                if self.deferred.shutdown.enter(cpu, mem)? {
                    return Ok(Effect::Continue);
                }
                effect = Effect::Halt;
                0
            }
            99 => {
                if t.irql > 1 {
                    NOT_SUPPORTED
                } else {
                    match self.delay(mem, a[2]) {
                        Ok(deadline)
                            if t.irql == 0
                                && a[0] as u8 == 1
                                && a[1] as u8 != 0
                                && t.apc.arm(deadline, self.cycles) =>
                        {
                            apc::USER_APC
                        }
                        Ok(deadline) => {
                            effect = Effect::SleepUntil(deadline);
                            0
                        }
                        Err(status) => status,
                    }
                }
            }
            101 | 122 | 277 | 278 | 291 | 294 | 295 | 306 => self.critical(n, t, mem, a[0])?,
            97 | 108 | 110 | 112 | 113 | 123 | 131 | 132 | 138 | 145 | 149 | 150 | 158 | 159 => {
                self.guest_dispatch(n, t, mem, &a).unwrap_or_else(|e| e)
            }
            107 | 119 | 121 | 137 => self.dpc(n, mem, &a)?,
            103 => t.irql as u32,
            39 | 43 | 44 | 98 | 100 | 109 => self.interrupt_call(n, &a, mem)?,
            104 => cpu.fs_base.wrapping_add(0x100),
            125 => {
                let now = ticks(self.cycles);
                cpu.gpr[EDX] = (now >> 32) as u32;
                now as u32
            }
            126 | 127 => {
                let counter = if n == 127 {
                    COUNTER_HZ
                } else {
                    (self.cycles as u128 * COUNTER_HZ as u128 / CPU_HZ as u128) as u64
                };
                cpu.gpr[EDX] = (counter >> 32) as u32;
                counter as u32
            }
            128 => {
                mem.copy_to_guest(a[0], &(BOOT_TIME + ticks(self.cycles)).to_le_bytes())?;
                0
            }
            129 | 160 | 161 => {
                let next = if n == 129 { 2 } else { a[0] as u8 };
                let old = t.irql;
                if next > 31
                    || next < self.callback_level()
                    || (n == 161 && next > old)
                    || (n != 161 && next < old)
                {
                    return Err(Fault::Unsupported("invalid IRQL transition"));
                }
                if cpu.fs_base != 0 {
                    mem.copy_to_guest(cpu.fs_base.wrapping_add(0x24), &[next])?;
                }
                t.irql = next;
                u32::from(old)
            }
            165 => self.memory.contiguous(a[0], 0, u32::MAX, 0, 4),
            166 => self.memory.contiguous(a[0], a[1], a[2], a[3], a[4]),
            171 => {
                self.memory.free_contiguous(a[0]);
                0
            }
            173 => mem.physical(a[0])?,
            167 => self.memory.system(a[0], a[1], false, mem),
            168 => {
                // Preserve the lower 64 KiB for video. The sentinel requests
                // the entire remaining instance area.
                let padding = vektor_mem::INSTANCE_SIZE / 2;
                match mem.instance_window() {
                    Some(base) if a[0] == u32::MAX || a[0] <= padding => {
                        mem.write_word(a[1], padding)?;
                        KERNEL + base + padding
                    }
                    _ => 0,
                }
            }
            169 => self.memory.system(a[0], 4, true, mem),
            170 => {
                self.memory.release_system(a[1], a[0], true);
                0
            }
            172 => self.memory.release_system(a[0], a[1], false),
            174 => u32::from(mem.protection(a[0]) != 0),
            179 => match self.memory.query(a[0], false) {
                0 => mem.protection(a[0]),
                p => p,
            },
            180 => self.memory.query(a[0], true),
            181 | 217 | 256 => self.memory_information(n, &a, mem).unwrap_or_else(|e| e),
            184 | 199 | 204 => self
                .memory
                .virtual_call(n, &a, mem)
                .unwrap_or_else(|status| status),
            67 | 69 | 201 | 203 | 208 | 215 => {
                let handle = if matches!(n, 201 | 203) {
                    self.new_handle()
                } else {
                    Ok(0)
                };
                handle
                    .and_then(|h| self.storage.namespace_call(n, &a, mem, h))
                    .unwrap_or_else(|status| status)
            }
            206 => self.queue_apc(t, &a).unwrap_or_else(|e| e),
            185..=187
            | 189
            | 192..=194
            | 205
            | 209
            | 213
            | 214
            | 216
            | 221
            | 222
            | 224
            | 225
            | 229
            | 230
            | 233..=235
            | 254
            | 255 => self
                .object_call(n, &a, mem, t)
                .unwrap_or_else(|status| status),
            219 | 236 if a[1] != 0 || a[2] != 0 => {
                self.submit_io(t, n, &a, mem).unwrap_or_else(|e| e)
            }
            207 => self.query_directory(t, &a, mem).unwrap_or_else(|e| e),
            196 => self.device_control(t, &a, mem).unwrap_or_else(|e| e),
            198 | 210 | 211 | 218 | 226 => {
                self.storage.information(n, &a, mem).unwrap_or_else(|e| e)
            }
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
            260..=263
            | 267..=276
            | 279
            | 280
            | 284..=287
            | 289
            | 290
            | 292
            | 293
            | 296..=300
            | 307..=311
            | 313..=318
            | 320 => self.rtl(n, &a, mem)?,
            281..=283 => {
                let x = u64::from(a[0]) | (u64::from(a[1]) << 32);
                let y = u64::from(a[2]);
                let v = match n {
                    281 => x.wrapping_mul(a[2] as i32 as u64),
                    282 => {
                        let quotient = x.checked_div(y).ok_or(Fault::Divide { eip: cpu.eip })?;
                        if a[3] != 0 {
                            mem.write_word(a[3], (x % y) as u32)?;
                        }
                        quotient
                    }
                    _ => {
                        let m = y | (u64::from(a[3]) << 32);
                        let product = u128::from((x as i64).unsigned_abs()) * u128::from(m);
                        let q = (product >> (64 + (a[4] & 63))) as u64;
                        if (x as i64) < 0 { q.wrapping_neg() } else { q }
                    }
                };
                cpu.gpr[EDX] = (v >> 32) as u32;
                v as u32
            }
            335..=337 => digest::call(mem, n, &a)?,
            327 | 328 => self.sections.change(mem, a[0], n == 327)?,
            329..=334 => {
                let width = 1u8 << ((n - 329) % 3);
                let len = a[2]
                    .checked_mul(u32::from(width))
                    .filter(|&bytes| bytes <= 8 * 1024 * 1024)
                    .ok_or(Fault::Unsupported("port buffer length"))?;
                mem.validate(a[1], len as usize, n <= 331)?;
                effect = Effect::PortBuffer {
                    port: a[0] as u16,
                    address: a[1],
                    count: a[2],
                    width,
                    input: n <= 331,
                };
                0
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
    fn interrupt_and_absolute_time_share_the_guest_clock() {
        let mut m = XboxMemory::new(vektor_common::RamSize::Retail);
        let sp = KERNEL + 0x4000;
        link(&mut m, &[(sp + 32, 120), (sp + 36, 154)]).unwrap();
        let mut k = KernelState::boot(X86Cpu::new(0, sp), 0x20000, 0x40000);
        k.advance(&mut m, CPU_HZ * 500).unwrap();
        let mut t = k.scheduler.next(k.cycles).unwrap();
        for (slot, time) in [(32, 5_000_000_000u64), (36, BOOT_TIME + 5_000_000_000)] {
            let pa = m.read_word(sp + slot).unwrap();
            assert_eq!(m.read_word(pa), Ok(time as u32));
            for offset in [4, 8] {
                assert_eq!(m.read_word(pa + offset), Ok((time >> 32) as u32));
            }
        }
        k.dispatch(125, &mut t, &mut m).unwrap();
        assert_eq!(t.cpu.gpr[EDX], 1);
        assert_eq!(t.cpu.gpr[EAX], 5_000_000_000u64 as u32);
        m.write_word(sp + 8, sp + 16).unwrap();
        k.dispatch(128, &mut t, &mut m).unwrap();
        assert_eq!(k.delay(&m, sp + 16), Ok(k.cycles));
        m.copy_to_guest(sp + 16, &(BOOT_TIME + 5_000_000_001).to_le_bytes())
            .unwrap();
        assert_eq!(k.delay(&m, sp + 16), Ok(k.cycles + 74));
        m.copy_to_guest(sp + 16, &(-1i64).to_le_bytes()).unwrap();
        assert_eq!(k.delay(&m, sp + 16), Ok(k.cycles + 74));
    }

    #[test]
    fn fastcall_irql_holds_cpu_until_lowered() {
        let mut m = XboxMemory::new(vektor_common::RamSize::Retail);
        let sp = KERNEL + 0x4000;
        let mut k = KernelState::boot(X86Cpu::new(0, sp), 0x20000, 0x40000);
        k.prepare_main(&mut m, None, 0x41000, 0x50000).unwrap();
        let mut t = k.scheduler.next(0).unwrap();
        let mut other = t.clone();
        other.priority = 30;
        other.id = 4;
        k.scheduler.enqueue(other);
        k.dispatch(104, &mut t, &mut m).unwrap();
        assert_eq!(m.read_word(t.cpu.fs_base + 0x28), Ok(t.cpu.gpr[EAX]));
        k.dispatch(129, &mut t, &mut m).unwrap();
        assert_eq!((t.irql, t.cpu.gpr[EAX]), (2, 0));
        t.cpu.gpr[ECX] = 0xabcd_0005;
        k.dispatch(160, &mut t, &mut m).unwrap();
        assert_eq!((t.irql, t.cpu.gpr[EAX], t.cpu.gpr[ESP]), (5, 2, sp + 12));
        assert_eq!(m.read_word(t.cpu.fs_base + 0x24).unwrap() & 255, 5);
        k.scheduler.enqueue(t);
        let mut t = k.scheduler.next(0).unwrap();
        assert_eq!(t.id, 1);
        k.dispatch(99, &mut t, &mut m).unwrap();
        assert_eq!(t.cpu.gpr[EAX], NOT_SUPPORTED);
        t.cpu.gpr[ECX] = 0;
        k.dispatch(161, &mut t, &mut m).unwrap();
        assert_eq!((t.irql, t.cpu.gpr[ESP]), (0, sp + 32));
        k.scheduler.enqueue(t);
        assert_eq!(k.scheduler.next(0).unwrap().id, 4);
    }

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
                apc: Default::default(),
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
