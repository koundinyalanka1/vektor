//! Pending, guest-observable I/O. Guest time selects the completion order.
//! File access stays on the emulator thread and uses the same bounded paths
//! and permission checks as immediate transfers.
use super::*;
use crate::{
    KernelState, Thread, ThreadScheduler,
    threads::{Object, Objects},
};
use vektor_common::{
    CPU_HZ, Fault, GuestResult,
    snapshot::{Decoder, StateError, StateResult},
};

const MAX_PENDING: usize = 64;
const PENDING: u32 = 0x103;
const CANCELLED: u32 = 0xc0000120;

pub(super) struct Request {
    args: [u32; 7], // file, event, routine, context, status, buffer, length
    pos: u64,       // capture the caller's offset before returning
    write: bool,
    owner: u32,
    due: u64,
}
vektor_common::state_fields!(
    Request {
        args,
        pos,
        write,
        owner,
        due
    },
    |r| r.args[6] as usize <= MAX_IO && (r.args[1] != 0 || r.args[2] != 0)
);

impl Storage {
    pub(crate) fn reserved(&self, id: u32) -> usize {
        self.pending
            .iter()
            .filter(|r| r.owner == id && r.args[2] != 0)
            .count()
    }
    pub(crate) fn busy(&self, h: u32) -> bool {
        self.pending
            .iter()
            .any(|r| r.args[0] == h || r.args[1] == h)
    }
    pub(super) fn restore_requests(&mut self, d: &mut Decoder<'_>) -> StateResult<()> {
        for _ in 0..d.count(MAX_PENDING)? {
            let r: Request = d.read()?;
            let file = self.files.get(&r.args[0]).ok_or(StateError::Corrupt)?;
            if matches!(file.data, Data::Volume)
                || file.synchronous
                || file.rights & if r.write { 2 } else { 1 } == 0
                || self.pending.back().is_some_and(|last| last.due > r.due)
            {
                return Err(StateError::Corrupt);
            }
            self.pending.push_back(r);
        }
        Ok(())
    }
    pub(crate) fn valid_requests(&self, s: &ThreadScheduler, objects: &Objects) -> bool {
        self.pending.iter().all(|r| {
            (r.args[1] == 0
                || matches!(objects.entries.get(&r.args[1]), Some(Object::Event { .. })))
                && (r.args[2] == 0
                    || s.queue
                        .iter()
                        .find(|t| t.id == r.owner)
                        .is_none_or(|t| t.apc.room(self.reserved(r.owner) - 1)))
        })
    }
}

impl KernelState {
    pub(crate) fn submit_io(
        &mut self,
        t: &Thread,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
    ) -> Nt<u32> {
        let [file, event, routine, context, iosb, buffer, length] =
            [a[0], a[1], a[2], a[3], a[4], a[5], a[6]];
        let write = n == 236;
        let pos = self.storage.position(mem, a, write)?;
        mem.validate(iosb, 8, true).map_err(|_| ACCESS)?;
        if event != 0 && !matches!(self.objects.entries.get(&event), Some(Object::Event { .. })) {
            return Err(INVALID_HANDLE);
        }
        let synchronous = self.storage.files[&file].synchronous;
        if routine != 0 && synchronous {
            return Err(INVALID);
        }
        if !synchronous
            && (self.storage.pending.len() >= MAX_PENDING
                || (routine != 0 && !t.apc.room(self.storage.reserved(t.id))))
        {
            return Err(NO_MEMORY);
        }
        if event != 0 {
            self.signal_sync(186, &[event], mem, t.id)?;
        }
        if synchronous {
            let result = self.storage.transfer(mem, a, write, pos);
            let status = Storage::publish(mem, iosb, result);
            self.signal_sync(225, &[event, 0], mem, t.id)?;
            return Ok(status);
        }
        // A fixed one-millisecond latency is deterministic, not a disc model.
        self.storage.pending.push_back(Request {
            args: [file, event, routine, context, iosb, buffer, length],
            pos,
            write,
            owner: t.id,
            due: self.cycles.saturating_add(CPU_HZ / 1000),
        });
        Ok(Storage::publish(mem, iosb, Err(PENDING)))
    }
    pub fn io_deadline(&self) -> Option<u64> {
        self.storage.pending.front().map(|r| r.due)
    }

    /// Call only with the full scheduler queue present, between CPU slices.
    pub fn service_io(&mut self, mem: &mut XboxMemory) -> GuestResult<()> {
        while self.io_deadline().is_some_and(|d| d <= self.cycles) {
            let r = self.storage.pending.pop_front().unwrap();
            let [_, event, routine, context, iosb, buffer, length] = r.args;
            let owner = self.scheduler.queue.iter().position(|t| t.id == r.owner);
            let status_ok = mem.validate(iosb, 8, true).is_ok();
            let result = if owner.is_none() {
                Err(CANCELLED)
            } else if !status_ok || mem.validate(buffer, length as usize, !r.write).is_err() {
                Err(ACCESS)
            } else {
                self.storage.transfer(mem, &r.args, r.write, r.pos)
            };
            if status_ok {
                Storage::publish(mem, iosb, result);
            }
            // Publish result before either notification. A waiter on the same
            // event consumes it first and can pick up its APC on a later wait.
            if event != 0 {
                self.signal_sync(225, &[event, 0], mem, r.owner)
                    .map_err(|_| Fault::Unsupported("missing completion event"))?;
            }
            if let Some(i) = owner.filter(|_| routine != 0 && status_ok) {
                self.scheduler.queue[i]
                    .post_user_apc(routine, [context, iosb, 0], self.cycles, 0)
                    .map_err(|_| Fault::Unsupported("missing reserved I/O APC slot"))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NOT_SUPPORTED;
    use vektor_common::RamSize;
    use vektor_cpu::X86Cpu;
    use vektor_mem::{KERNEL, RW};
    const WORDS: u32 = KERNEL + 0x5000;
    fn setup(synchronous: bool) -> (KernelState, XboxMemory, Thread, [u32; 8]) {
        let mut k = KernelState::boot(X86Cpu::default(), 0x10000, 0x40000);
        let mut t = k.scheduler.next(0).unwrap();
        let mut mem = XboxMemory::new(RamSize::Retail);
        mem.map_user_page(0x4000, Some(RW), true).unwrap();
        k.storage.cache.insert("u/file".into(), vec![1, 2, 3, 4]);
        let h = k.new_handle().unwrap();
        k.storage.files.insert(
            h,
            OpenFile {
                key: "u/file".into(),
                data: Data::Save,
                rights: 3,
                share: 0,
                cursor: 0,
                synchronous,
            },
        );
        k.object_call(189, &[WORDS, 0, 1, 1], &mut mem, &mut t)
            .unwrap();
        let event = mem.read_word(WORDS).unwrap();
        (
            k,
            mem,
            t,
            [h, event, 0, 0, WORDS + 8, 0x4000, 4, WORDS + 16],
        )
    }
    #[test]
    fn pending_io_revalidates_memory_and_guards_completion_handles() {
        let (mut k, mut mem, mut t, a) = setup(false);
        assert_eq!(k.submit_io(&t, 236, &a, &mut mem), Ok(PENDING));
        for h in &a[..2] {
            assert_eq!(
                k.object_call(187, &[*h], &mut mem, &mut t),
                Err(NOT_SUPPORTED)
            );
        }
        k.scheduler.enqueue(t);
        mem.map_user_page(0x4000, None, false).unwrap();
        k.cycles = k.io_deadline().unwrap() - 1;
        k.service_io(&mut mem).unwrap();
        assert_eq!(mem.read_word(WORDS + 8), Ok(PENDING));
        k.cycles += 1;
        k.service_io(&mut mem).unwrap();
        assert_eq!(mem.read_word(WORDS + 8), Ok(ACCESS));
        assert_eq!(k.storage.files[&a[0]].cursor, 0);
        assert_eq!(&k.storage.cache["u/file"], &[1, 2, 3, 4]);
        let mut t = k.scheduler.next(k.cycles).unwrap();
        assert_eq!(
            k.object_call(233, &[a[1], 0, WORDS + 16], &mut mem, &mut t),
            Ok(0)
        );
        assert_eq!(k.object_call(187, &[a[0]], &mut mem, &mut t), Ok(0));
    }
    #[test]
    fn submit_captures_offset_and_rejects_a_non_event_before_io() {
        let (mut k, mut mem, t, mut a) = setup(false);
        let event = a[1];
        a[1] = a[0];
        assert_eq!(k.submit_io(&t, 219, &a, &mut mem), Err(INVALID_HANDLE));
        assert_eq!(k.io_deadline(), None);
        a[1] = event;
        assert_eq!(k.submit_io(&t, 219, &a, &mut mem), Ok(PENDING));
        mem.write_word(WORDS + 16, 42).unwrap();
        k.scheduler.enqueue(t);
        k.cycles = k.io_deadline().unwrap();
        k.service_io(&mut mem).unwrap();
        assert_eq!(mem.read_word(a[5]), Ok(0x04030201));
        assert_eq!(mem.read_word(WORDS + 12), Ok(4));
    }
    #[test]
    fn synchronous_handle_completes_before_return_and_sets_event() {
        let (mut k, mut mem, mut t, a) = setup(true);
        k.object_call(186, &[a[1]], &mut mem, &mut t).unwrap();
        assert_eq!(k.submit_io(&t, 219, &a, &mut mem), Ok(0));
        assert_eq!(mem.read_word(a[5]), Ok(0x04030201));
        assert_eq!(k.io_deadline(), None);
        assert_eq!(
            k.object_call(233, &[a[1], 0, WORDS + 16], &mut mem, &mut t),
            Ok(0)
        );
    }
}
