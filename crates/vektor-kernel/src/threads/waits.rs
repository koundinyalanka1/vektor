//! Handle-based dispatcher waits. Only the CPU owning the current guest
//! instruction may consume signal state, including ownership transfers.
use super::*;
use vektor_common::snapshot::{Decoder, Snapshot, StateError, StateResult};

const ABANDONED: u32 = 0x80;
pub(super) const SEMAPHORE_LIMIT: u32 = 0xc0000047;
pub(super) const MUTANT_NOT_OWNED: u32 = 0xc0000046;
const MUTANT_LIMIT: u32 = 0xc0000191;
pub(super) const MAX_HANDLES: usize = 64;

#[derive(Clone, Debug)]
pub struct Wait {
    pub(super) handles: Vec<u32>,
    pub(super) all: bool,
    pub(super) guest: bool,
}
impl Wait {
    pub(super) fn single(h: u32) -> Self {
        Self {
            guest: false,
            handles: vec![h],
            all: false,
        }
    }
    pub(super) fn contains(&self, h: u32) -> bool {
        !self.guest && self.handles.contains(&h)
    }
    pub(super) fn validate(&self, objects: &Objects) -> Result<(), u32> {
        for (i, h) in self.handles.iter().enumerate() {
            if self.guest {
                if !guest::valid_key(*h) {
                    return Err(INVALID);
                }
            } else if !objects.entries.contains_key(h) {
                return Err(INVALID_HANDLE);
            }
            if self.all && self.handles[..i].contains(h) {
                return Err(INVALID);
            }
        }
        Ok(())
    }

    pub(super) fn acquire(&self, objects: &mut Objects, id: u32) -> Result<Option<u32>, u32> {
        // Probe all operands before modifying any. A failed wait-all must
        // leave semaphores, auto-reset events and abandoned mutants intact.
        if self.all {
            for h in &self.handles {
                if !objects.entries[h].ready(id)? {
                    return Ok(None);
                }
            }
            let mut status = 0;
            for h in &self.handles {
                status |= objects.entries.get_mut(h).unwrap().take(id);
            }
            Ok(Some(status))
        } else {
            for (index, h) in self.handles.iter().enumerate() {
                let obj = objects.entries.get_mut(h).ok_or(INVALID_HANDLE)?;
                if obj.ready(id)? {
                    return Ok(Some(index as u32 + obj.take(id)));
                }
            }
            Ok(None)
        }
    }
}

impl Snapshot for Wait {
    fn encode(&self, out: &mut Vec<u8>) {
        // Preserve the original single-handle encoding. Zero cannot be a
        // valid object handle and introduces a bounded wait list in v3.
        if self.guest {
            u32::MAX.encode(out);
            self.all.encode(out);
            self.handles.encode(out);
        } else if self.handles.len() == 1 {
            self.handles[0].encode(out);
        } else {
            0u32.encode(out);
            self.all.encode(out);
            self.handles.encode(out);
        }
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        let first = input.read()?;
        let guest = input.version() >= 20 && first == u32::MAX;
        if !guest && first != 0 {
            return Ok(Self::single(first));
        }
        let all = input.read()?;
        let n = input.count(MAX_HANDLES)?;
        if n < (if guest { 1 } else { 2 }) {
            return Err(StateError::Corrupt);
        }
        let handles = (0..n).map(|_| input.read()).collect::<StateResult<_>>()?;
        Ok(Self {
            handles,
            all,
            guest,
        })
    }
}
impl Object {
    fn ready(&self, id: u32) -> Result<bool, u32> {
        Ok(match self {
            Self::Event { set, .. } | Self::Timer { set, .. } => *set,
            Self::Thread { done, .. } => *done,
            Self::Semaphore { count, .. } => *count > 0,
            Self::Mutant { owner, depth, .. } => {
                if *owner == id && *depth == 0x8000_0001 {
                    return Err(MUTANT_LIMIT);
                }
                *owner == 0 || *owner == id
            }
        })
    }
    fn take(&mut self, id: u32) -> u32 {
        match self {
            Self::Event { set, manual } | Self::Timer { set, manual, .. } => *set = *manual,
            Self::Thread { .. } => (),
            Self::Semaphore { count, .. } => *count -= 1,
            Self::Mutant {
                owner,
                depth,
                abandoned,
            } => {
                *owner = id;
                *depth += 1;
                if std::mem::take(abandoned) {
                    return ABANDONED;
                }
            }
        }
        0
    }
}

fn previous(mem: &mut XboxMemory, ptr: u32, value: u32) -> Result<(), u32> {
    if ptr != 0 {
        mem.write_word(ptr, value).map_err(|_| ACCESS)?;
    }
    Ok(())
}
impl KernelState {
    pub(super) fn wake_waiters(&mut self, handle: u32) {
        for thread in &mut self.scheduler.queue {
            let Some(wait) = &thread.wait else {
                continue;
            };
            if thread.wake <= self.cycles || !wait.contains(handle) {
                continue;
            }
            let result = match wait.acquire(&mut self.objects, thread.id) {
                Ok(None) => continue,
                Ok(Some(value)) | Err(value) => value,
            };
            thread.cpu.gpr[EAX] = result;
            thread.wait = None;
            thread.apc.alertable = false;
            thread.wake = 0;
        }
    }
    pub(super) fn create_sync(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        id: u32,
    ) -> Result<u32, u32> {
        if a[1] != 0 {
            return Err(NOT_SUPPORTED);
        }
        let obj = match n {
            189 if a[2] <= 1 => Object::Event {
                manual: a[2] == 0,
                set: a[3] as u8 != 0,
            },
            192 => {
                let owned = a[2] as u8 != 0;
                Object::Mutant {
                    owner: if owned { id } else { 0 },
                    depth: u32::from(owned),
                    abandoned: false,
                }
            }
            193 if a[3] > 0 && a[3] <= i32::MAX as u32 && a[2] <= a[3] => Object::Semaphore {
                count: a[2],
                limit: a[3],
            },
            194 if a[2] <= 1 => Object::Timer {
                manual: a[2] == 0,
                set: false,
                due: None,
                period: 0,
            },
            _ => return Err(INVALID),
        };
        mem.validate(a[0], 4, true).map_err(|_| ACCESS)?;
        let handle = self.new_handle()?;
        mem.write_word(a[0], handle).map_err(|_| ACCESS)?;
        self.objects.entries.insert(handle, obj);
        Ok(0)
    }
    pub(super) fn query_sync(
        &self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        id: u32,
    ) -> Result<u32, u32> {
        let (first, second) = match (n, self.objects.entries.get(&a[0])) {
            (209, Some(Object::Event { manual, set })) => (u32::from(!*manual), u32::from(*set)),
            (
                213,
                Some(Object::Mutant {
                    owner,
                    depth,
                    abandoned,
                }),
            ) => (
                1u32.wrapping_sub(*depth),
                u32::from(*owner == id) | u32::from(*abandoned) << 8,
            ),
            (214, Some(Object::Semaphore { count, limit })) => (*count, *limit),
            _ => return Err(INVALID_HANDLE),
        };
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&first.to_le_bytes());
        bytes[4..].copy_from_slice(&second.to_le_bytes());
        mem.copy_to_guest(a[1], &bytes).map_err(|_| ACCESS)?;
        Ok(0)
    }
    pub(crate) fn signal_sync(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        id: u32,
    ) -> Result<u32, u32> {
        let h = a[0];
        let obj = self.objects.entries.get_mut(&h).ok_or(INVALID_HANDLE)?;
        let combined = n == 230;
        match obj {
            Object::Event { set, .. } if matches!(n, 186 | 205 | 225 | 230) => {
                if n == 186 {
                    *set = false;
                    return Ok(0);
                }
                if !combined {
                    previous(mem, a[1], u32::from(*set))?;
                }
                *set = true;
            }
            Object::Semaphore { count, limit } if matches!(n, 222 | 230) => {
                let amount = if combined { 1 } else { a[1] };
                if (amount as i32) <= 0 {
                    return Err(INVALID);
                }
                if amount > *limit - *count {
                    return Err(SEMAPHORE_LIMIT);
                }
                if !combined {
                    previous(mem, a[2], *count)?;
                }
                *count += amount;
            }
            Object::Mutant { owner, depth, .. } if matches!(n, 221 | 230) => {
                if *owner != id {
                    return Err(MUTANT_NOT_OWNED);
                }
                if !combined {
                    previous(mem, a[1], 1u32.wrapping_sub(*depth))?;
                }
                *depth -= 1;
                if *depth > 0 {
                    return Ok(0);
                }
                *owner = 0;
            }
            _ => return Err(INVALID_HANDLE),
        }
        self.wake_waiters(h);
        if n == 205 {
            if let Some(Object::Event { set, .. }) = self.objects.entries.get_mut(&h) {
                *set = false;
            }
        }
        Ok(0)
    }
    pub(super) fn wait_sync(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        t: &mut Thread,
    ) -> Result<u32, u32> {
        let (wait, alert, timeout) = match n {
            230 => (Wait::single(a[1]), a[3], a[4]),
            233 => (Wait::single(a[0]), a[1], a[2]),
            234 => (Wait::single(a[0]), a[2], a[3]),
            235 => {
                if !(1..=MAX_HANDLES).contains(&(a[0] as usize)) || a[2] > 1 {
                    return Err(INVALID);
                }
                let mut bytes = [0; MAX_HANDLES * 4];
                let data = &mut bytes[..a[0] as usize * 4];
                mem.copy_from_guest(a[1], data).map_err(|_| ACCESS)?;
                let handles = data
                    .chunks_exact(4)
                    .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                    .collect();
                (
                    Wait {
                        handles,
                        guest: false,
                        all: a[2] == 0,
                    },
                    a[4],
                    a[5],
                )
            }
            _ => return Err(INVALID),
        };
        let user_mode = match n {
            230 => a[2],
            233 => 1,
            234 => a[1],
            235 => a[3],
            _ => 0,
        } as u8
            == 1;
        wait.validate(&self.objects)?;
        let wake = if timeout == 0 {
            u64::MAX
        } else {
            self.delay(mem, timeout)?
        };
        if t.irql > 2 || (t.irql == 2 && wake > self.cycles) {
            return Err(NOT_SUPPORTED);
        }
        if n == 230 {
            self.signal_sync(n, a, mem, t.id)?;
        }
        if let Some(result) = wait.acquire(&mut self.objects, t.id)? {
            return Ok(result);
        }
        Ok(self.block_on(t, wait, wake, alert as u8 != 0 && user_mode))
    }
    pub(super) fn block_on(&self, t: &mut Thread, wait: Wait, wake: u64, alertable: bool) -> u32 {
        if alertable && t.irql == 0 && t.apc.arm(wake, self.cycles) {
            return apc::USER_APC;
        }
        if wake > self.cycles {
            t.wait = Some(wait);
            t.wake = wake;
        }
        TIMEOUT
    }
}
