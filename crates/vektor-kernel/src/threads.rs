//! One guest CPU, FIFO ordering among equal-priority waiters, no host threads.
mod control;
#[cfg(test)]
mod dispatch_tests;
mod guest;
mod timers;
mod waits;
use super::*;
use std::collections::BTreeMap;
use vektor_loader::Tls;
use vektor_mem::PAGE;
pub use waits::Wait;
const TIMEOUT: u32 = 0x102;
const RETURN_FROM_START: u32 = KERNEL | 258;

pub(super) enum Object {
    Event {
        manual: bool,
        set: bool,
    },
    Thread {
        id: u32,
        done: bool,
    },
    Semaphore {
        count: u32,
        limit: u32,
    },
    Mutant {
        owner: u32,
        depth: u32,
        abandoned: bool,
    },
    Timer {
        manual: bool,
        set: bool,
        due: Option<u64>,
        period: u64,
    },
}

#[derive(Default)]
pub(super) struct Objects {
    pub entries: BTreeMap<u32, Object>,
    timers: std::collections::BTreeSet<(u64, u32)>,
    guest_timers: std::collections::BTreeSet<(u64, u32)>,
    guest_owners: BTreeMap<u32, u32>,
    next: u32,
    pub(super) allocations: BTreeMap<u32, (u32, u32)>,
    pub(super) references: BTreeMap<u32, u32>,
    pub(super) retired: BTreeMap<u32, u32>,
    template: Vec<u8>,
    tls_bytes: u32,
}
impl KernelState {
    pub(super) fn new_handle(&mut self) -> Result<u32, u32> {
        if self.objects.entries.len() + self.storage.count() >= 4096 {
            return Err(NO_MEMORY);
        }
        self.objects.next = self.objects.next.checked_add(4).ok_or(NO_MEMORY)?;
        Ok(self.objects.next)
    }
    /// Build a separate TIB, current-thread record and TLS template for each context.
    pub fn prepare_main(
        &mut self,
        mem: &mut XboxMemory,
        tls: Option<&Tls>,
        bottom: u32,
        top: u32,
    ) -> GuestResult<()> {
        if let Some(tls) = tls {
            let len = tls
                .end
                .checked_sub(tls.start)
                .ok_or(Fault::Read(tls.start))?;
            let size = len
                .checked_add(tls.zero_fill)
                .ok_or(Fault::Read(tls.start))?;
            if size > 1024 * 1024 {
                return Err(Fault::Unsupported("large TLS template"));
            }
            if tls.callbacks != 0 && mem.read_word(tls.callbacks)? != 0 {
                return Err(Fault::Unsupported("TLS callbacks"));
            }
            let mut initial = vec![0; len as usize];
            mem.copy_from_guest(tls.start, &mut initial)?;
            self.objects.template = initial;
            self.objects.tls_bytes = size;
            if tls.index != 0 {
                mem.write_word(tls.index, 0)?
            }
        }
        let fs = self.install_context(mem, bottom, top, top - 16, 0)?;
        if let Some(main) = self.scheduler.queue.front_mut() {
            // A title may spawn workers and return from its initial routine.
            // Use the same non-returning exit thunk as a worker start frame.
            let sp = main.cpu.gpr[ESP];
            if (bottom..=top - 4).contains(&sp) {
                mem.write_word(sp, RETURN_FROM_START)?;
            }
            main.cpu.fs_base = fs
        }
        Ok(())
    }
    fn install_context(
        &mut self,
        mem: &mut XboxMemory,
        low: u32,
        high: u32,
        sp: u32,
        requested: u32,
    ) -> GuestResult<u32> {
        // An explicit PsCreateSystemThreadEx allocation lives immediately
        // below StackBase. The CRT addresses it by a negative TLS index.
        // The implicit XBE template for other threads has its own allocation.
        let implicit = if requested == 0 {
            self.objects.tls_bytes
        } else {
            0
        };
        let fs = self
            .memory
            .private(PAGE as u32 + implicit)
            .ok_or(Fault::Write(high))?;
        let thread = fs + 0x100;
        let (tls, size) = if requested == 0 {
            (fs + PAGE as u32, implicit)
        } else {
            (high - requested, requested)
        };
        for (address, value) in [
            (fs, u32::MAX),
            (fs + 4, high),
            (fs + 8, low),
            (fs + 0x18, fs),
            (fs + 0x1c, fs),
            (fs + 0x20, fs + 0x28),
            (fs + 0x28, thread),
            (thread, 6), // ThreadObject dispatcher type
            (thread + 4, 0),
            (thread + 8, thread + 8),
            (thread + 12, thread + 8),
            (thread + 0x10, thread + 0x10),
            (thread + 0x14, thread + 0x10),
            (thread + 0x30, 8 << 16),
            (thread + 0x70, 8),
            (thread + 0x74, 0),
            (thread + 0x1c, high),
            (thread + 0x20, low),
            (thread + 0x24, sp),
            (thread + 0x68, 0),
            (thread + 0x28, if size == 0 { 0 } else { tls }),
        ] {
            mem.write_word(address, value)?
        }
        mem.copy_to_guest(fs + 0x24, &[0])?;
        if size != 0 {
            for offset in (0..size).step_by(PAGE) {
                let len = ((size - offset) as usize).min(PAGE);
                mem.copy_to_guest(tls + offset, &[0; PAGE][..len])?;
            }
            let initial = &self.objects.template;
            mem.copy_to_guest(tls, &initial[..initial.len().min(size as usize)])?;
        }
        Ok(fs)
    }
    fn spawn(&mut self, mem: &mut XboxMemory, a: &[u32]) -> Result<u32, u32> {
        if a[1] != 0 || a[8] != 0 {
            return Err(NOT_SUPPORTED);
        }
        let id_ptr = a[4];
        mem.validate(a[0], 4, true).map_err(|_| ACCESS)?;
        if id_ptr != 0 {
            mem.validate(id_ptr, 4, true).map_err(|_| ACCESS)?
        }
        let size = a[2]
            .max(16384)
            .checked_add(a[3])
            .and_then(|n| n.checked_next_multiple_of(PAGE as u32))
            .ok_or(NO_MEMORY)?;
        let handle = self.new_handle()?;
        let stack = self.memory.private(size).ok_or(NO_MEMORY)?;
        let top = stack + size;
        let sp = ((top - a[3]) & !15) - 20;
        let fs = match self.install_context(mem, stack, top, sp, a[3]) {
            Ok(v) => v,
            Err(_) => {
                self.memory.free_private(stack);
                return Err(NO_MEMORY);
            }
        };
        let suspend_count = u8::from(a[7] as u8 != 0);
        mem.copy_to_guest(fs + 0x175, &[suspend_count])
            .map_err(|_| ACCESS)?;
        self.objects.allocations.insert(handle, (stack, fs));
        let (entry, first) = if a[9] == 0 {
            (a[5], a[6])
        } else {
            (a[9], a[5])
        };
        for (addr, value) in [
            (sp, RETURN_FROM_START),
            (sp + 4, first),
            (sp + 8, a[6]),
            (a[0], handle),
        ] {
            mem.write_word(addr, value).map_err(|_| ACCESS)?
        }
        if id_ptr != 0 {
            mem.write_word(id_ptr, handle).map_err(|_| ACCESS)?
        }
        let mut cpu = X86Cpu::new(entry, sp);
        cpu.fs_base = fs;
        self.objects.entries.insert(
            handle,
            Object::Thread {
                id: handle,
                done: false,
            },
        );
        self.scheduler.enqueue(Thread {
            id: handle,
            priority: 8,
            irql: 0,
            cpu,
            wake: 0,
            wait: None,
            suspend_count,
            apc: Default::default(),
        });
        Ok(0)
    }
    pub(super) fn terminate(&mut self, id: u32) {
        if let Some((stack, fs)) = self.objects.allocations.remove(&id) {
            self.memory.free_private(stack);
            if self.objects.entries.contains_key(&id) || self.objects.references.contains_key(&id) {
                self.objects.retired.insert(id, fs);
            } else {
                self.memory.free_private(fs);
            }
        }
        let mut released = Vec::new();
        for (&h, obj) in &mut self.objects.entries {
            if let Object::Mutant {
                owner,
                depth,
                abandoned,
            } = obj
            {
                if *owner == id {
                    *owner = 0;
                    *depth = 0;
                    *abandoned = true;
                    released.push(h);
                }
            }
        }
        for h in released {
            self.wake_waiters(h);
        }
        if let Some(Object::Thread { done, .. }) = self.objects.entries.get_mut(&id) {
            *done = true;
            self.wake_waiters(id);
        }
    }
    pub fn has_threads(&self) -> bool {
        !self.scheduler.queue.is_empty()
    }
    pub(super) fn object_call(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        t: &mut Thread,
    ) -> Result<u32, u32> {
        let h = a[0];
        match n {
            187 => {
                if self.storage.busy(h) {
                    return Err(NOT_SUPPORTED);
                }
                if self
                    .scheduler
                    .queue
                    .iter()
                    .any(|v| v.wait.as_ref().is_some_and(|w| w.contains(h)))
                {
                    return Err(NOT_SUPPORTED);
                }
                if !self.storage.close(h) {
                    let obj = self.objects.entries.remove(&h).ok_or(INVALID_HANDLE)?;
                    self.release_retired(h);
                    if let Object::Timer { due: Some(d), .. } = obj {
                        self.objects.timers.remove(&(d, h));
                    }
                }
            }
            189 | 192..=194 => return self.create_sync(n, a, mem, t.id),
            186 | 205 | 221 | 222 | 225 => return self.signal_sync(n, a, mem, t.id),
            209 | 213 | 214 => return self.query_sync(n, a, mem, t.id),
            185 | 216 | 229 => return self.timer_call(n, a, mem),
            124 | 140 | 143 | 144 | 148 | 152 | 224 | 231 => {
                return self.thread_control(n, a, mem, t);
            }
            246 | 248 | 250 | 251 => return self.thread_reference(n, a, mem, t),
            230 | 233..=235 => return self.wait_sync(n, a, mem, t),
            254 | 255 => {
                let args = if n == 255 {
                    a
                } else {
                    &[a[0], 0, 0, 0, a[1], a[2], a[3], 0, a[4], 0]
                };
                return self.spawn(mem, args);
            }
            _ => return Err(NOT_SUPPORTED),
        }
        Ok(0)
    }
    pub(super) fn delay(&self, mem: &XboxMemory, ptr: u32) -> Result<u64, u32> {
        let mut bytes = [0; 8];
        mem.copy_from_guest(ptr, &mut bytes).map_err(|_| ACCESS)?;
        Ok(self.deadline_for(i64::from_le_bytes(bytes)))
    }
    fn deadline_for(&self, value: i64) -> u64 {
        let (base, interval) = if value > 0 {
            (0, (value as u64).saturating_sub(BOOT_TIME))
        } else {
            (self.cycles, value.unsigned_abs())
        };
        let cycles = (u128::from(interval) * u128::from(CPU_HZ)).div_ceil(10_000_000);
        base.saturating_add(cycles.min(u128::from(u64::MAX)) as u64)
            .max(self.cycles)
    }
}

vektor_common::state_fields!(Thread {
    id,
    priority,
    irql,
    cpu,
    wake,
    wait,
    suspend_count,
    apc
});

impl KernelState {
    pub fn save(&self, out: &mut Vec<u8>) {
        use vektor_common::snapshot::{Snapshot, put_blob};
        self.cycles.encode(out);
        self.memory.save(out);
        self.objects.next.encode(out);
        self.objects.tls_bytes.encode(out);
        put_blob(out, &self.objects.template);
        (self.objects.entries.len() as u32).encode(out);
        for (handle, obj) in &self.objects.entries {
            handle.encode(out);
            match obj {
                Object::Event { manual, set } => {
                    out.push(0);
                    manual.encode(out);
                    set.encode(out);
                }
                Object::Thread { id, done } => {
                    out.push(1);
                    id.encode(out);
                    done.encode(out);
                }
                Object::Semaphore { count, limit } => {
                    out.push(2);
                    count.encode(out);
                    limit.encode(out);
                }
                Object::Mutant {
                    owner,
                    depth,
                    abandoned,
                } => {
                    out.push(3);
                    owner.encode(out);
                    depth.encode(out);
                    abandoned.encode(out);
                }
                Object::Timer {
                    manual,
                    set,
                    due,
                    period,
                } => {
                    out.push(4);
                    manual.encode(out);
                    set.encode(out);
                    due.encode(out);
                    period.encode(out);
                }
            }
        }
        (self.objects.allocations.len() as u32).encode(out);
        for (id, (stack, fs)) in &self.objects.allocations {
            id.encode(out);
            stack.encode(out);
            fs.encode(out);
        }
        (self.scheduler.queue.len() as u32).encode(out);
        for t in &self.scheduler.queue {
            t.encode(out);
        }
        (self.objects.guest_timers.len() as u32).encode(out);
        for &(due, p) in &self.objects.guest_timers {
            due.encode(out);
            p.encode(out);
        }
        (self.objects.guest_owners.len() as u32).encode(out);
        for (&p, &id) in &self.objects.guest_owners {
            p.encode(out);
            id.encode(out);
        }
        self.deferred.save(out);
        self.storage.save(out);
        self.console.encode(out);
        self.sections.save(out);
        for table in [&self.objects.references, &self.objects.retired] {
            (table.len() as u32).encode(out);
            for (id, value) in table {
                id.encode(out);
                value.encode(out);
            }
        }
    }
    pub fn restore(
        &self,
        input: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        use std::collections::BTreeSet;
        use vektor_common::snapshot::StateError::Corrupt;
        let cycles = input.read()?;
        let memory = self.memory.restore(input)?;
        let next = input.read::<u32>()?;
        let tls_bytes = input.read()?;
        let template = input.blob(1024 * 1024)?.to_vec();
        if next % 4 != 0 || tls_bytes != self.objects.tls_bytes || template != self.objects.template
        {
            return Err(Corrupt);
        }
        let mut objects = Objects {
            next,
            template,
            tls_bytes,
            ..Objects::default()
        };
        let valid = |h: u32| h != 0 && h % 4 == 0 && h <= next;
        for _ in 0..input.count(4096)? {
            let handle = input.read()?;
            let object = match input.read::<u8>()? {
                0 => Object::Event {
                    manual: input.read()?,
                    set: input.read()?,
                },
                1 => {
                    let id = input.read()?;
                    if id != handle {
                        return Err(Corrupt);
                    }
                    Object::Thread {
                        id,
                        done: input.read()?,
                    }
                }
                2 => {
                    let count = input.read()?;
                    let limit = input.read()?;
                    if limit == 0 || limit > i32::MAX as u32 || count > limit {
                        return Err(Corrupt);
                    }
                    Object::Semaphore { count, limit }
                }
                3 => {
                    let owner = input.read()?;
                    let depth = input.read()?;
                    let abandoned = input.read()?;
                    if depth > 0x8000_0001
                        || (depth == 0) != (owner == 0)
                        || (abandoned && depth != 0)
                    {
                        return Err(Corrupt);
                    }
                    Object::Mutant {
                        owner,
                        depth,
                        abandoned,
                    }
                }
                4 => {
                    let manual = input.read()?;
                    let set = input.read()?;
                    let due = input.read::<Option<u64>>()?;
                    let period = input.read()?;
                    let ms = CPU_HZ / 1000;
                    if period % ms != 0
                        || period / ms > i32::MAX as u64
                        || (due.is_none() && period != 0)
                    {
                        return Err(Corrupt);
                    }
                    if let Some(d) = due {
                        if d <= cycles {
                            return Err(Corrupt);
                        }
                        objects.timers.insert((d, handle));
                    }
                    Object::Timer {
                        manual,
                        set,
                        due,
                        period,
                    }
                }
                _ => return Err(Corrupt),
            };
            if !valid(handle) || objects.entries.insert(handle, object).is_some() {
                return Err(Corrupt);
            }
        }
        let mut private = BTreeSet::new();
        for _ in 0..input.count(8192)? {
            let handle = input.read()?;
            let stack = input.read()?;
            let fs = input.read()?;
            if !valid(handle)
                || !memory.private_at(stack)
                || !memory.private_at(fs)
                || !private.insert(stack)
                || !private.insert(fs)
                || objects.allocations.insert(handle, (stack, fs)).is_some()
            {
                return Err(Corrupt);
            }
        }
        let mut scheduler = ThreadScheduler::default();
        let mut live = BTreeSet::new();
        for _ in 0..input.count(8193)? {
            let t: Thread = input.read()?;
            let fs = t.cpu.fs_base;
            if t.irql > 31
                || t.priority > 31
                || t.suspend_count > 127
                || (input.version() < 35 && t.suspend_count > 1)
                || (t.irql >= 2
                    && (t.suspend_count != 0
                        || t.wait.is_some()
                        || t.wake > cycles
                        || scheduler.queue.iter().any(|q| q.irql >= 2)))
            {
                return Err(Corrupt);
            }
            if !live.insert(t.id)
                || t.wait
                    .as_ref()
                    .is_some_and(|w| w.validate(&objects).is_err())
            {
                return Err(Corrupt);
            }
            if t.id == 1 {
                if fs != 0 && (!memory.private_at(fs) || !private.insert(fs)) {
                    return Err(Corrupt);
                }
            } else if !objects.allocations.get(&t.id).is_some_and(|a| a.1 == fs) {
                return Err(Corrupt);
            }
            scheduler.enqueue(t);
        }
        for (h, obj) in &objects.entries {
            if matches!(obj,Object::Mutant{owner,..} if *owner!=0 && !live.contains(owner)) {
                return Err(Corrupt);
            }
            if let Object::Thread { id, done } = obj {
                if live.contains(id) == *done {
                    return Err(Corrupt);
                }
            } else if objects.allocations.contains_key(h) {
                return Err(Corrupt);
            }
        }
        if objects.allocations.keys().any(|id| !live.contains(id)) {
            return Err(Corrupt);
        }
        if input.version() >= 20 {
            let mut seen = BTreeSet::new();
            for _ in 0..input.count(guest::LIMIT)? {
                let due = input.read()?;
                let p = input.read()?;
                if due <= cycles || !guest::valid_key(p) || !seen.insert(p) {
                    return Err(Corrupt);
                }
                objects.guest_timers.insert((due, p));
            }
            for _ in 0..input.count(guest::LIMIT)? {
                let p = input.read()?;
                let id = input.read()?;
                if !guest::valid_key(p) || !seen.insert(p) || !live.contains(&id) {
                    return Err(Corrupt);
                }
                objects.guest_owners.insert(p, id);
            }
        }
        let deferred = deferred::Deferred::restore(input, &scheduler)?;
        let storage = self.storage.restore(input)?;
        let console = if input.version() >= 13 {
            input.read()?
        } else {
            super::console::Console::default()
        };
        if !storage.valid_requests(&scheduler, &objects)
            || storage.count() + objects.entries.len() > 4096
            || storage.handles().any(|h| {
                !valid(h)
                    || objects.entries.contains_key(&h)
                    || objects.allocations.contains_key(&h)
            })
        {
            return Err(Corrupt);
        }
        let sections = self.sections.restore(input)?;
        if input.version() >= 35 {
            for _ in 0..input.count(32768)? {
                let id = input.read()?;
                let count = input.read()?;
                if count == 0 || objects.references.insert(id, count).is_some() {
                    return Err(Corrupt);
                }
            }
            for _ in 0..input.count(32768)? {
                let id = input.read()?;
                let fs = input.read()?;
                if (id != 1 && !valid(id))
                    || live.contains(&id)
                    || !memory.private_at(fs)
                    || !private.insert(fs)
                    || storage.handles().any(|h| h == id)
                    || !match objects.entries.get(&id) {
                        None => objects.references.contains_key(&id),
                        Some(Object::Thread { done: true, .. }) => true,
                        _ => false,
                    }
                    || objects.retired.insert(id, fs).is_some()
                {
                    return Err(Corrupt);
                }
            }
            if objects
                .references
                .keys()
                .any(|id| !live.contains(id) && !objects.retired.contains_key(id))
            {
                return Err(Corrupt);
            }
        }
        Ok(Self {
            scheduler,
            deferred,
            cycles,
            storage,
            console,
            debug_log: Vec::new(),
            sections,
            objects,
            memory,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;
    #[test]
    fn restore_blocked_thread_and_suspended_worker_in_original_order() {
        use vektor_common::snapshot::Decoder;
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut k = KernelState::boot(X86Cpu::default(), 0x10000, 0x40000);
        k.prepare_main(&mut mem, None, 0x41000, 0x50000).unwrap();
        k.spawn(
            &mut mem,
            &[KERNEL + 512, 0, 0x4000, 0, 0, 0x2345, 0, 1, 0, 0],
        )
        .unwrap();
        let worker = mem.read_word(KERNEL + 512).unwrap();
        let mut main = k.scheduler.next(0).unwrap();
        main.wait = Some(Wait::single(worker));
        main.wake = u64::MAX;
        k.scheduler.enqueue(main);
        let mut bytes = vec![];
        k.save(&mut bytes);
        let mut restored = k.restore(&mut Decoder::new(&bytes)).unwrap();
        assert!(restored.scheduler.next(0).is_none());
        let w = restored.scheduler.queue.pop_front().unwrap();
        assert_eq!(w.suspend_count, 1);
        assert_eq!(w.cpu.eip, 0x2345);
        restored.terminate(worker);
        assert_eq!(restored.scheduler.next(0).unwrap().id, 1);
    }

    #[test]
    fn automatic_and_manual_events_and_timeout() {
        let mut ram = XboxMemory::new(RamSize::Retail);
        for manual in [false, true] {
            let mut k = KernelState::boot(X86Cpu::default(), 0x10000, 0x40000);
            let mut t = k.scheduler.next(0).unwrap();
            k.object_call(
                189,
                &[KERNEL + 100, 0, u32::from(!manual), 0],
                &mut ram,
                &mut t,
            )
            .unwrap();
            let handle = ram.read_word(KERNEL + 100).unwrap();
            for id in [8, 12] {
                let mut worker = t.clone();
                worker.id = id;
                assert_eq!(
                    k.object_call(233, &[handle, 0, 0], &mut ram, &mut worker),
                    Ok(TIMEOUT)
                );
                k.scheduler.enqueue(worker);
            }
            assert!(k.scheduler.next(0).is_none());
            k.object_call(225, &[handle, 0], &mut ram, &mut t).unwrap();
            assert_eq!(k.scheduler.next(0).unwrap().id, 8);
            assert_eq!(k.scheduler.next(0).is_some(), manual);
            k.object_call(186, &[handle], &mut ram, &mut t).unwrap();
            ram.copy_to_guest(KERNEL + 200, &(-10000i64).to_le_bytes())
                .unwrap();
            assert_eq!(
                k.object_call(233, &[handle, 0, KERNEL + 200], &mut ram, &mut t),
                Ok(TIMEOUT)
            );
            k.scheduler.enqueue(t);
            assert!(k.scheduler.next(732999).is_none());
            assert_eq!(k.scheduler.next(733000).unwrap().id, 1);
        }
    }
    #[test]
    fn worker_tls_is_private_and_stacks_are_reclaimed_after_handle_close() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut k = KernelState::boot(X86Cpu::default(), 0x10000, 0x19000);
        let start = KERNEL + 4096;
        mem.write_word(start, 99).unwrap();
        k.prepare_main(
            &mut mem,
            Some(&Tls {
                start,
                end: start + 4,
                index: start + 4,
                callbacks: 0,
                zero_fill: 8,
                characteristics: 0,
            }),
            0x30000,
            0x40000,
        )
        .unwrap();
        let mut t = k.scheduler.next(0).unwrap();
        for _ in 0..20 {
            k.object_call(
                255,
                &[start + 16, 0, 0x4000, 16, 0, 0x11000, 42, 1, 0, 0],
                &mut mem,
                &mut t,
            )
            .unwrap();
            let h = mem.read_word(start + 16).unwrap();
            assert!(k.scheduler.next(0).is_none());
            k.object_call(224, &[h, 0], &mut mem, &mut t).unwrap();
            let worker = k.scheduler.next(0).unwrap();
            assert_ne!(worker.cpu.fs_base, t.cpu.fs_base);
            let ptr = mem.read_word(worker.cpu.fs_base + 0x28).unwrap();
            let tls = mem.read_word(ptr + 0x28).unwrap();
            assert_eq!(mem.read_word(tls), Ok(99));
            assert_eq!(mem.read_word(tls + 4), Ok(0));
            mem.write_word(tls + 4, 77).unwrap();
            assert_eq!(mem.read_word(worker.cpu.gpr[ESP] + 4), Ok(42));
            k.object_call(187, &[h], &mut mem, &mut t).unwrap();
            k.terminate(h);
        }
    }
}
