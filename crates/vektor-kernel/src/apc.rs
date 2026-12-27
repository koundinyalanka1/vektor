//! User-mode asynchronous procedure calls. Delivery is a transition out of
//! an alertable wait, never a host callback or a separate host thread.
mod exception;
use super::*;
use vektor_common::{
    CALLBACK_RETURN,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};

pub(super) const USER_APC: u32 = 0xc0;
const PENDING_LIMIT: usize = 256;
const NESTING_LIMIT: usize = 8;

#[derive(Debug, Clone, Copy)]
struct Job {
    routine: u32,
    args: [u32; 3],
}
vektor_common::state_fields!(Job { routine, args }, |j| j.routine != 0);

#[derive(Debug, Clone, Default)]
pub(super) struct Apcs {
    pending: VecDeque<Job>,
    active: Vec<X86Cpu>,
    exceptions: Vec<exception::Dispatch>,
    deliver: bool,
    pub(super) alertable: bool,
}

impl Snapshot for Apcs {
    fn encode(&self, out: &mut Vec<u8>) {
        self.alertable.encode(out);
        self.deliver.encode(out);
        (self.pending.len() as u32).encode(out);
        for job in &self.pending {
            job.encode(out)
        }
        (self.active.len() as u32).encode(out);
        for cpu in &self.active {
            cpu.encode(out)
        }
        (self.exceptions.len() as u32).encode(out);
        for d in &self.exceptions {
            d.encode(out)
        }
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 16 {
            return Ok(Self::default());
        }
        let alertable = d.read()?;
        let deliver = d.read()?;
        let pending = (0..d.count(PENDING_LIMIT)?)
            .map(|_| d.read())
            .collect::<StateResult<VecDeque<_>>>()?;
        let active = (0..d.count(NESTING_LIMIT)?)
            .map(|_| d.read())
            .collect::<StateResult<Vec<_>>>()?;
        if (deliver && (pending.is_empty() || active.len() >= NESTING_LIMIT))
            || (alertable && !pending.is_empty())
        {
            return Err(StateError::Corrupt);
        }
        let mut exceptions = Vec::new();
        if d.version() >= 37 {
            for _ in 0..d.count(NESTING_LIMIT)? {
                let item: exception::Dispatch = d.read()?;
                if usize::from(item.apc_depth) > active.len() {
                    return Err(StateError::Corrupt);
                }
                exceptions.push(item);
            }
        }
        Ok(Self {
            exceptions,
            pending,
            active,
            deliver,
            alertable,
        })
    }
}

impl Apcs {
    pub(super) fn room(&self, reserved: usize) -> bool {
        self.pending.len() + reserved < PENDING_LIMIT
    }
    pub(super) fn arm(&mut self, deadline: u64, now: u64) -> bool {
        if self.active.len() == NESTING_LIMIT {
            return false;
        }
        self.deliver = !self.pending.is_empty();
        self.alertable = !self.deliver && deadline > now;
        self.deliver
    }
}

impl Thread {
    pub(super) fn post_user_apc(
        &mut self,
        routine: u32,
        args: [u32; 3],
        now: u64,
        reserved: usize,
    ) -> Result<u32, u32> {
        let job = Job { routine, args };
        if !self.apc.room(reserved) {
            return Err(NO_MEMORY);
        }
        self.apc.pending.push_back(job);
        // A completed wait owns its result even if the scheduler has not run
        // the thread yet. Preserve the APC for its next alertable wait.
        if std::mem::take(&mut self.apc.alertable) && self.wake > now {
            self.apc.deliver = true;
            self.wake = 0;
            self.wait = None;
            self.cpu.gpr[EAX] = USER_APC;
        }
        Ok(0)
    }
}

impl KernelState {
    pub(super) fn queue_apc(&mut self, t: &mut Thread, a: &[u32]) -> Result<u32, u32> {
        if a[1] == 0 {
            return Err(INVALID);
        }
        let args = [a[2], a[3], a[4]];
        let id = if a[0] == u32::MAX - 1 {
            t.id
        } else {
            match self.objects.entries.get(&a[0]) {
                Some(threads::Object::Thread { id, done: false }) => *id,
                _ => return Err(INVALID_HANDLE),
            }
        };
        if id == t.id {
            return t.post_user_apc(a[1], args, self.cycles, self.storage.reserved(id));
        }
        let target = self
            .scheduler
            .queue
            .iter_mut()
            .find(|q| q.id == id)
            .ok_or(INVALID_HANDLE)?;
        target.post_user_apc(a[1], args, self.cycles, self.storage.reserved(id))
    }
    pub fn start_apc(&self, t: &mut Thread, mem: &mut XboxMemory) -> GuestResult<()> {
        if t.irql != 0 || !t.apc.deliver {
            return Ok(());
        }
        let Some(&job) = t.apc.pending.front() else {
            return Err(Fault::Unsupported("empty APC dispatch"));
        };
        if t.apc.active.len() >= NESTING_LIMIT {
            return Err(Fault::Unsupported("APC nesting limit"));
        }
        let old = t.cpu.gpr[ESP];
        let sp = old.checked_sub(16).ok_or(Fault::Write(old))?;
        let [a, b, c] = job.args;
        mem.copy_to_guest(
            sp,
            [CALLBACK_RETURN, a, b, c]
                .map(u32::to_le_bytes)
                .as_flattened(),
        )?;
        t.apc.active.push(t.cpu.clone());
        t.apc.pending.pop_front();
        t.apc.deliver = false;
        t.cpu.gpr[ESP] = sp;
        t.cpu.eip = job.routine;
        Ok(())
    }
    pub fn finish_callback(&mut self, t: &mut Thread, mem: &mut XboxMemory) -> GuestResult<()> {
        if self.raised_callback() {
            return self.finish_raised_callback(t, mem);
        }
        if t.apc
            .exceptions
            .last()
            .is_some_and(|d| usize::from(d.apc_depth) == t.apc.active.len())
        {
            return t.finish_exception(mem);
        }
        let Some(saved) = t.apc.active.last() else {
            return Err(Fault::Unsupported("unmatched guest callback return"));
        };
        if t.irql != 0 || t.cpu.gpr[ESP] != saved.gpr[ESP] {
            return Err(Fault::Unsupported("invalid APC return frame"));
        }
        t.cpu = t.apc.active.pop().unwrap();
        t.apc.deliver = !t.apc.pending.is_empty();
        Ok(())
    }
}
