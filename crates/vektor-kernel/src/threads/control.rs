//! Thread references hold the guest KTHREAD and TLS beyond handle close.
//! The worker stack is released on exit. Thread addresses are never host pointers.
use super::*;

const CURRENT: u32 = u32::MAX - 1;
const TYPE_MISMATCH: u32 = 0xc0000024;
const SUSPEND_LIMIT: u32 = 0xc000004a;
const NORMAL: i32 = 8;
const PRIORITY: u32 = 0x32;
const BASE: u32 = 0x70;
const NO_BOOST: u32 = 0x73;
const SUSPEND: u32 = 0x75;

fn address(fs: u32) -> Result<u32, u32> {
    if fs == 0 || fs > u32::MAX - 0x1ff {
        return Err(INVALID_HANDLE);
    }
    Ok(fs + 0x100)
}

impl KernelState {
    pub(super) fn release_retired(&mut self, id: u32) {
        if self.objects.entries.contains_key(&id) || self.objects.references.contains_key(&id) {
            return;
        }
        if let Some(fs) = self.objects.retired.remove(&id) {
            self.memory.free_private(fs);
        }
    }

    fn thread_id(&self, h: u32, current: &Thread) -> Result<u32, u32> {
        if h == CURRENT {
            return Ok(current.id);
        }
        match self.objects.entries.get(&h) {
            Some(Object::Thread { id, .. }) => Ok(*id),
            Some(_) => Err(TYPE_MISMATCH),
            None => Err(INVALID_HANDLE),
        }
    }

    pub(super) fn thread_reference(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        current: &Thread,
    ) -> Result<u32, u32> {
        if matches!(n, 246 | 248) && a[1] != 0 && a[1] != THREAD_TYPE {
            return Err(TYPE_MISMATCH);
        }
        let active = || {
            std::iter::once(current)
                .chain(&self.scheduler.queue)
                .map(|t| (t.id, t.cpu.fs_base))
                .chain(self.objects.retired.iter().map(|(&id, &fs)| (id, fs)))
        };
        let (id, fs) = if n == 246 {
            let id = self.thread_id(a[0], current)?;
            active().find(|(i, _)| *i == id)
        } else {
            active().find(|(_, fs)| address(*fs) == Ok(a[0]))
        }
        .ok_or(INVALID_HANDLE)?;
        let ptr = address(fs)?;
        if !self.memory.private_at(fs) {
            return Err(INVALID_HANDLE);
        }
        if n == 250 {
            let count = self.objects.references.get_mut(&id).ok_or(INVALID_HANDLE)?;
            *count -= 1;
            if *count == 0 {
                self.objects.references.remove(&id);
                self.release_retired(id);
            }
        } else {
            let count = self
                .objects
                .references
                .get(&id)
                .copied()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or(NO_MEMORY)?;
            if n == 246 {
                mem.validate(a[2], 4, true).map_err(|_| ACCESS)?;
                mem.write_word(a[2], ptr).map_err(|_| ACCESS)?;
            }
            self.objects.references.insert(id, count);
        }
        Ok(0)
    }

    pub(super) fn thread_control(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        current: &mut Thread,
    ) -> Result<u32, u32> {
        let by_handle = matches!(n, 224 | 231);
        let id = if by_handle {
            Some(self.thread_id(a[0], current)?)
        } else {
            None
        };
        let thread = std::iter::once(current)
            .chain(&mut self.scheduler.queue)
            .find(|t| {
                if let Some(id) = id {
                    t.id == id
                } else {
                    address(t.cpu.fs_base) == Ok(a[0])
                }
            })
            .ok_or(INVALID_HANDLE)?;
        let p = address(thread.cpu.fs_base)?;
        if !self.memory.private_at(thread.cpu.fs_base) {
            return Err(INVALID_HANDLE);
        }
        let byte = |offset: u32| -> Result<u8, u32> {
            let mut b = [0];
            mem.copy_from_guest(p + offset, &mut b)
                .map_err(|_| ACCESS)?;
            Ok(b[0])
        };
        match n {
            124 | 143 => {
                // Legacy checkpoints have zero in BasePriority.
                let base = match byte(BASE)? {
                    v @ 1..=31 => i32::from(v),
                    _ => i32::from(thread.priority),
                };
                if n == 143 {
                    let next = NORMAL.saturating_add(a[1] as i32).clamp(1, 15) as u8;
                    mem.validate(p + PRIORITY, 1, true).map_err(|_| ACCESS)?;
                    mem.copy_to_guest(p + BASE, &[next]).map_err(|_| ACCESS)?;
                    mem.copy_to_guest(p + PRIORITY, &[next])
                        .map_err(|_| ACCESS)?;
                    thread.priority = next;
                }
                Ok((base - NORMAL) as u32)
            }
            144 => {
                let previous = byte(NO_BOOST)?;
                mem.copy_to_guest(p + NO_BOOST, &[u8::from(a[1] as u8 != 0)])
                    .map_err(|_| ACCESS)?;
                Ok(u32::from(previous))
            }
            148 => {
                let old = thread.priority;
                if a[1] > 31 {
                    return Err(INVALID);
                }
                mem.copy_to_guest(p + PRIORITY, &[a[1] as u8])
                    .map_err(|_| ACCESS)?;
                thread.priority = a[1] as u8;
                Ok(u32::from(old))
            }
            140 | 152 | 224 | 231 => {
                let old = thread.suspend_count;
                let count = if matches!(n, 152 | 231) {
                    if thread.irql >= 2 {
                        return Err(NOT_SUPPORTED);
                    }
                    if old == 127 {
                        return Err(SUSPEND_LIMIT);
                    }
                    old + 1
                } else {
                    old.saturating_sub(1)
                };
                mem.validate(p + SUSPEND, 1, true).map_err(|_| ACCESS)?;
                if by_handle && a[1] != 0 {
                    mem.validate(a[1], 4, true).map_err(|_| ACCESS)?;
                    mem.write_word(a[1], u32::from(old)).map_err(|_| ACCESS)?;
                }
                mem.copy_to_guest(p + SUSPEND, &[count])
                    .map_err(|_| ACCESS)?;
                thread.suspend_count = count;
                Ok(if by_handle { 0 } else { u32::from(old) })
            }
            _ => Err(NOT_SUPPORTED),
        }
    }
}
