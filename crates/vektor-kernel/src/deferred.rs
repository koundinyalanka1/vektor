//! Guest-owned RTL_CRITICAL_SECTION and KDPC objects. All guest callbacks
//! run through the same interpreter, on the interrupted thread's stack.
use super::*;
mod interrupt;
mod shutdown;
use std::collections::{BTreeMap, BTreeSet};
use vektor_common::{
    CALLBACK_RETURN,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};

const DISABLE: u32 = 0x100 + 0x68; // KTHREAD.KernelApcDisable relative to KPCR
const LIST: u32 = KERNEL + 0x840;
const DPC_LIMIT: usize = 1024;
struct Call {
    id: u32,
    irql: u8,
    cpu: X86Cpu,
}
vektor_common::state_fields!(Call { id, irql, cpu }, |c| c.irql <= 31);

const SYNC_LIMIT: usize = 8;
struct Synchronized {
    caller: Call,
    level: u8,
}
vektor_common::state_fields!(Synchronized { caller, level }, |s| (3..=31)
    .contains(&s.level)
    && s.caller.irql <= s.level);

#[derive(Default)]
pub(super) struct Deferred {
    // Waiter ID to physical object address. The scheduler retains FIFO order.
    blocked: BTreeMap<u32, u32>,
    pending: Vec<u32>,
    active: Option<Call>,
    synchronized: Vec<Synchronized>,
    idle: Option<Thread>,
    interrupts: interrupt::Interrupts,
    pub(super) shutdown: shutdown::Shutdown,
}

impl Deferred {
    pub(super) fn save(&self, out: &mut Vec<u8>) {
        (self.blocked.len() as u32).encode(out);
        for (id, pa) in &self.blocked {
            id.encode(out);
            pa.encode(out);
        }
        (self.pending.len() as u32).encode(out);
        for ptr in &self.pending {
            ptr.encode(out);
        }
        self.active.encode(out);
        self.idle.encode(out);
        self.interrupts.encode(out);
        self.shutdown.encode(out);
        (self.synchronized.len() as u32).encode(out);
        for s in &self.synchronized {
            s.encode(out);
        }
    }
    pub(super) fn restore(
        input: &mut Decoder<'_>,
        scheduler: &ThreadScheduler,
    ) -> StateResult<Self> {
        use StateError::Corrupt;
        let mut state = Self::default();
        if input.version() < 6 {
            return Ok(state);
        }
        let parked: BTreeSet<_> = scheduler
            .queue
            .iter()
            .filter(|t| {
                t.wake == u64::MAX && t.wait.is_none() && t.suspend_count == 0 && t.irql < 2
            })
            .map(|t| t.id)
            .collect();
        for _ in 0..input.count(parked.len())? {
            let id = input.read()?;
            let pa = input.read()?;
            if !parked.contains(&id)
                || pa >= 128 * 1024 * 1024
                || state.blocked.insert(id, pa).is_some()
            {
                return Err(Corrupt);
            }
        }
        let mut seen = BTreeSet::new();
        for _ in 0..input.count(DPC_LIMIT)? {
            let ptr = input.read()?;
            if ptr > u32::MAX - 28 || !seen.insert(ptr) {
                return Err(Corrupt);
            }
            state.pending.push(ptr);
        }
        state.active = input.read()?;
        if input.version() >= 20 {
            state.idle = input.read()?;
        }
        state.interrupts = input.read()?;
        state.shutdown = input.read()?;
        if state.interrupts.level().is_some() && state.active.is_none() {
            return Err(Corrupt);
        }
        if let Some(t) = &state.idle {
            if state.active.is_none()
                || t.wait.is_some()
                || t.suspend_count != 0
                || t.wake != 0
                || !(2..=31).contains(&t.irql)
                || !scheduler
                    .queue
                    .iter()
                    .any(|q| q.id == t.id && q.cpu.fs_base == t.cpu.fs_base)
                || scheduler.queue.iter().any(|q| q.irql >= 2)
            {
                return Err(Corrupt);
            }
        }
        if let Some(call) = &state.active {
            let minimum = state.interrupts.level().unwrap_or(2);
            if call.irql >= minimum {
                return Err(Corrupt);
            }
            let matches = |t: &Thread| {
                t.id == call.id && t.irql >= minimum && t.cpu.fs_base == call.cpu.fs_base
            };
            if !state
                .idle
                .as_ref()
                .map_or_else(|| scheduler.queue.iter().any(matches), matches)
            {
                return Err(Corrupt);
            }
        }
        if input.version() >= 38 {
            let mut floor = if state.active.is_some() {
                state.interrupts.level().unwrap_or(2)
            } else {
                0
            };
            let mut owner = state.active.as_ref().map(|call| call.id);
            for _ in 0..input.count(SYNC_LIMIT)? {
                let sync: Synchronized = input.read()?;
                let caller = &sync.caller;
                let matches = |t: &Thread| {
                    t.id == caller.id
                        && t.irql >= sync.level
                        && t.cpu.fs_base == caller.cpu.fs_base
                        && t.suspend_count == 0
                        && t.wait.is_none()
                };
                if caller.irql < floor
                    || owner.is_some_and(|id| id != caller.id)
                    || !state
                        .idle
                        .as_ref()
                        .map_or_else(|| scheduler.queue.iter().any(matches), matches)
                {
                    return Err(Corrupt);
                }
                floor = sync.level;
                owner = Some(caller.id);
                state.synchronized.push(sync);
            }
        }
        Ok(state)
    }
    fn dequeue(&mut self, mem: &mut XboxMemory, index: usize) -> GuestResult<()> {
        let prev = if index == 0 {
            LIST
        } else {
            self.pending[index - 1] + 4
        };
        let next = self.pending.get(index + 1).map_or(LIST, |p| p + 4);
        let ptr = self.pending[index];
        mem.validate(ptr, 28, true)?;
        mem.validate(prev, 4, true)?;
        mem.validate(next + 4, 4, true)?;
        mem.write_word(prev, next)?;
        mem.write_word(next + 4, prev)?;
        mem.copy_to_guest(ptr + 2, &[0])?;
        mem.copy_to_guest(ptr + 4, &[0; 8])?;
        self.pending.remove(index);
        Ok(())
    }
}

impl KernelState {
    /// Run queued DPCs even when the only thread is parked on an object
    /// signalled by the callback. Borrow its unused stack but leave the
    /// real waiter in the scheduler to receive wakeups and APCs.
    pub fn next_slice(&mut self) -> Option<(Thread, bool)> {
        if let Some(t) = self.deferred.idle.take() {
            return Some((t, true));
        }
        if let Some(t) = self.scheduler.next(self.cycles) {
            return Some((t, false));
        }
        if !self.deferred.interrupts.ready() {
            self.deferred.pending.first()?;
        }
        let mut t = self
            .scheduler
            .queue
            .iter()
            .find(|t| t.irql < 2 && t.cpu.interruptible() && !t.cpu.halted())?
            .clone();
        t.wake = 0;
        t.suspend_count = 0;
        t.wait = None;
        t.apc = Default::default();
        Some((t, true))
    }
    pub fn end_slice(&mut self, t: Thread, borrowed: bool) {
        if !borrowed {
            self.scheduler.enqueue(t);
        } else if self.raised_callback() {
            self.deferred.idle = Some(t);
        }
    }
    pub(super) fn callback_level(&self) -> u8 {
        if let Some(sync) = self.deferred.synchronized.last() {
            sync.level
        } else if self.deferred.active.is_some() {
            self.deferred.interrupts.level().unwrap_or(2)
        } else {
            0
        }
    }
    pub(super) fn raised_callback(&self) -> bool {
        self.deferred.active.is_some() || !self.deferred.synchronized.is_empty()
    }

    pub(super) fn dpc(&mut self, n: u16, mem: &mut XboxMemory, a: &[u32]) -> GuestResult<u32> {
        if n == 121 {
            return Ok((self.deferred.active.is_some()
                && self.deferred.interrupts.level().is_none())
            .into());
        }
        let p = a[0];
        mem.validate(p, 28, true)?;
        let pa = mem.physical(p)?;
        let mut index = None;
        for (i, &ptr) in self.deferred.pending.iter().enumerate() {
            if mem.physical(ptr)? == pa {
                index = Some(i);
                break;
            }
        }
        match n {
            107 => {
                if index.is_some() {
                    return Err(Fault::Unsupported("reinitializing queued KDPC"));
                }
                let words = [19u32, 0, 0, a[1], a[2], 0, 0];
                mem.copy_to_guest(p, words.map(u32::to_le_bytes).as_flattened())?;
                Ok(0)
            }
            119 => {
                if index.is_some() || self.deferred.pending.len() >= DPC_LIMIT {
                    return Ok(0);
                }
                if mem.read_word(p)? & 0xffff != 19 {
                    return Err(Fault::Unsupported("invalid KDPC type"));
                }
                let prev = self.deferred.pending.last().map_or(LIST, |q| q + 4);
                mem.validate(prev, 4, true)?;
                mem.write_word(p + 20, a[1])?;
                mem.write_word(p + 24, a[2])?;
                mem.write_word(p + 4, LIST)?;
                mem.write_word(p + 8, prev)?;
                mem.write_word(prev, p + 4)?;
                mem.write_word(LIST + 4, p + 4)?;
                mem.copy_to_guest(p + 2, &[1])?;
                self.deferred.pending.push(p);
                Ok(1)
            }
            137 => {
                let Some(i) = index else {
                    return Ok(0);
                };
                self.deferred.dequeue(mem, i)?;
                Ok(1)
            }
            _ => Err(Fault::Ordinal(n)),
        }
    }
    pub fn start_raised_callback(
        &mut self,
        t: &mut Thread,
        mem: &mut XboxMemory,
    ) -> GuestResult<()> {
        if self.raised_callback() || self.enter_interrupt(t, mem)? || t.irql >= 2 || t.cpu.halted()
        {
            return Ok(());
        }
        let Some(&p) = self.deferred.pending.first() else {
            return Ok(());
        };
        mem.validate(p, 28, false)?;
        let ip = mem.read_word(p + 12)?;
        let frame = [
            CALLBACK_RETURN,
            p,
            mem.read_word(p + 16)?,
            mem.read_word(p + 20)?,
            mem.read_word(p + 24)?,
        ];
        let sp = t.cpu.gpr[ESP]
            .checked_sub(20)
            .ok_or(Fault::Write(t.cpu.gpr[ESP]))?;
        mem.validate(sp, 20, true)?;
        let level = t.cpu.fs_base.wrapping_add(0x24);
        mem.validate(level, 1, true)?;
        // Clear Inserted before transferring control. The callback may
        // enqueue itself again, but it cannot recursively interrupt itself.
        self.deferred.dequeue(mem, 0)?;
        mem.copy_to_guest(sp, frame.map(u32::to_le_bytes).as_flattened())?;
        mem.copy_to_guest(level, &[2])?;
        self.deferred.active = Some(Call {
            id: t.id,
            irql: t.irql,
            cpu: t.cpu.clone(),
        });
        t.irql = 2;
        t.cpu.gpr[ESP] = sp;
        t.cpu.eip = ip;
        Ok(())
    }
    pub fn finish_raised_callback(
        &mut self,
        t: &mut Thread,
        mem: &mut XboxMemory,
    ) -> GuestResult<()> {
        if let Some(sync) = self.deferred.synchronized.last() {
            let caller = &sync.caller;
            if t.id != caller.id || t.irql != sync.level || t.cpu.gpr[ESP] != caller.cpu.gpr[ESP] {
                return Err(Fault::Unsupported("invalid synchronization return frame"));
            }
            mem.copy_to_guest(caller.cpu.fs_base.wrapping_add(0x24), &[caller.irql])?;
            let result = t.cpu.gpr[EAX] & 255;
            let call = self.deferred.synchronized.pop().unwrap().caller;
            t.irql = call.irql;
            t.cpu = call.cpu;
            t.cpu.gpr[EAX] = result;
            return Ok(());
        }
        let call = self
            .deferred
            .active
            .as_ref()
            .ok_or(Fault::Unsupported("unmatched guest callback return"))?;
        if t.id != call.id
            || t.irql != self.deferred.interrupts.level().unwrap_or(2)
            || t.cpu.gpr[ESP] != call.cpu.gpr[ESP]
        {
            return Err(Fault::Unsupported("invalid raised callback return frame"));
        }
        mem.copy_to_guest(call.cpu.fs_base.wrapping_add(0x24), &[call.irql])?;
        self.deferred.interrupts.finish(t.cpu.gpr[EAX] as u8 != 0);
        let call = self.deferred.active.take().unwrap();
        t.irql = call.irql;
        t.cpu = call.cpu;
        Ok(())
    }
}

impl KernelState {
    pub(super) fn critical(
        &mut self,
        n: u16,
        t: &mut Thread,
        mem: &mut XboxMemory,
        p: u32,
    ) -> GuestResult<u32> {
        let thread = t.cpu.fs_base.wrapping_add(0x100);
        let region = t.cpu.fs_base.wrapping_add(DISABLE);
        let region_value = if matches!(n, 101 | 122 | 278 | 295) {
            mem.validate(region, 4, true)?;
            let old = mem.read_word(region)? as i32;
            let new = if n == 101 || n == 278 {
                old.checked_sub(1)
            } else {
                old.checked_add(1)
            };
            Some(
                new.filter(|v| *v <= 0)
                    .ok_or(Fault::Unsupported("unbalanced critical region"))?
                    as u32,
            )
        } else {
            None
        };
        if n == 101 || n == 122 {
            mem.write_word(region, region_value.unwrap())?;
            return Ok(0);
        }
        mem.validate(p, 28, true)?;
        let pa = mem.physical(p)?;
        if n == 291 {
            if self.deferred.blocked.values().any(|x| *x == pa) {
                return Err(Fault::Unsupported("initializing a busy critical section"));
            }
            let words = [0x40001, 0, p + 8, p + 8, u32::MAX, 0, 0];
            mem.copy_to_guest(p, words.map(u32::to_le_bytes).as_flattened())?;
            return Ok(0);
        }
        let mut count = mem.read_word(p + 16)? as i32;
        let mut depth = mem.read_word(p + 20)?;
        let mut owner = mem.read_word(p + 24)?;
        if count < -1
            || (owner == 0) != (depth == 0)
            || (count == -1) != (depth == 0)
            || i64::from(count) + 1 < i64::from(depth)
        {
            return Err(Fault::Unsupported("inconsistent RTL critical section"));
        }
        if matches!(n, 294 | 295) {
            if owner != thread || depth == 0 {
                return Err(Fault::Unsupported("critical section not owned"));
            }
            depth -= 1;
            count -= 1;
            if depth == 0 {
                owner = 0;
                if count >= 0 {
                    let waiter = self
                        .scheduler
                        .queue
                        .iter_mut()
                        .find(|q| self.deferred.blocked.get(&q.id) == Some(&pa))
                        .ok_or(Fault::Unsupported("missing critical section waiter"))?;
                    owner = waiter.cpu.fs_base.wrapping_add(0x100);
                    depth = 1;
                    waiter.wake = 0;
                    self.deferred.blocked.remove(&waiter.id);
                }
            }
        } else {
            if owner != 0 && owner != thread {
                if n == 306 {
                    return Ok(0);
                }
                if t.irql >= 2 {
                    return Err(Fault::Unsupported(
                        "contended critical section at dispatch level",
                    ));
                }
            }
            count = count
                .checked_add(1)
                .ok_or(Fault::Unsupported("critical section count overflow"))?;
            if owner == 0 || owner == thread {
                depth += 1;
                owner = thread;
            } else {
                self.deferred.blocked.insert(t.id, pa);
                t.wake = u64::MAX;
            }
        }
        let fields = [count as u32, depth, owner];
        mem.copy_to_guest(p + 16, fields.map(u32::to_le_bytes).as_flattened())?;
        if let Some(value) = region_value {
            mem.write_word(region, value)?;
        }
        Ok(u32::from(n == 306))
    }
}
