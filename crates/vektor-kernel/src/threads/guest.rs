//! Ke dispatcher calls use guest pointers. Index waits by the kernel alias of
//! physical RAM, but leave signal counts and KTHREAD pointers visible in RAM.
use super::*;
use waits::{MAX_HANDLES, MUTANT_NOT_OWNED, SEMAPHORE_LIMIT};

pub(super) const LIMIT: usize = 4096;
pub(super) fn valid_key(p: u32) -> bool {
    (KERNEL..KERNEL + 128 * 1024 * 1024).contains(&p) && p & 3 == 0
}
fn key(mem: &XboxMemory, p: u32, len: usize) -> Result<u32, u32> {
    if p & 3 != 0 {
        return Err(INVALID);
    }
    mem.validate(p, len, true).map_err(|_| ACCESS)?;
    Ok(KERNEL | mem.physical(p).map_err(|_| ACCESS)?)
}
fn word(mem: &XboxMemory, p: u32) -> Result<u32, u32> {
    mem.read_word(p).map_err(|_| ACCESS)
}
fn put(mem: &mut XboxMemory, p: u32, v: u32) -> Result<(), u32> {
    mem.write_word(p, v).map_err(|_| ACCESS)
}
fn size(kind: u8) -> Result<usize, u32> {
    match kind {
        0 | 1 => Ok(16),
        2 => Ok(32),
        5 => Ok(20),
        8 | 9 => Ok(40),
        _ => Err(INVALID),
    }
}
fn header(mem: &XboxMemory, p: u32) -> Result<(u32, u8, u32), u32> {
    let bits = word(mem, p)?;
    let kind = bits as u8;
    let len = size(kind)?;
    if (bits >> 16) as u8 != (len / 4) as u8 {
        return Err(INVALID);
    }
    let addr = key(mem, p, len)?;
    Ok((addr, kind, word(mem, p + 4)?))
}
fn kthread(t: &Thread) -> u32 {
    t.cpu.fs_base.wrapping_add(0x100)
}

impl Objects {
    fn initialize(
        &mut self,
        mem: &mut XboxMemory,
        t: &Thread,
        n: u16,
        a: &[u32],
    ) -> Result<u32, u32> {
        let p = a[0];
        let (kind, signal) = match n {
            108 if a[1] <= 1 => (a[1] as u8, u32::from(a[2] as u8 != 0)),
            110 => (2, u32::from(a[1] as u8 == 0)),
            112 if a[1] <= a[2] && (a[2] as i32) > 0 => (5, a[1]),
            113 if a[1] <= 1 => (8 + a[1] as u8, 0),
            _ => return Err(INVALID),
        };
        let len = size(kind)?;
        let addr = key(mem, p, len)?;
        let mut words = [0u32; 10];
        words[0] = u32::from(kind) | (len as u32 / 4) << 16;
        words[1] = signal;
        words[2] = p + 8;
        words[3] = p + 8;
        if kind == 5 {
            words[4] = a[2];
        }
        if kind == 2 && signal == 0 {
            if self.guest_owners.len() >= LIMIT && !self.guest_owners.contains_key(&addr) {
                return Err(NO_MEMORY);
            }
            words[6] = kthread(t);
            self.guest_owners.insert(addr, t.id);
        } else {
            self.guest_owners.remove(&addr);
        }
        self.guest_timers.retain(|&(_, k)| k != addr);
        mem.copy_to_guest(p, &words.map(u32::to_le_bytes).as_flattened()[..len])
            .map_err(|_| ACCESS)?;
        Ok(0)
    }

    // Stage all operands before acquiring anything. Both families of waits
    // use the same atomic wait-all and first-ready wait-any implementation.
    fn acquire_guest(
        &mut self,
        mem: &mut XboxMemory,
        t: &Thread,
        wait: &Wait,
    ) -> Result<Option<u32>, u32> {
        let mut staged = Objects::default();
        for &p in &wait.handles {
            let (_, kind, signal) = header(mem, p)?;
            let obj = match kind {
                0 | 1 | 8 | 9 if signal <= 1 => Object::Event {
                    manual: kind & 1 == 0,
                    set: signal == 1,
                },
                5 => {
                    let limit = word(mem, p + 16)?;
                    if (limit as i32) <= 0 || signal > limit {
                        return Err(INVALID);
                    }
                    Object::Semaphore {
                        count: signal,
                        limit,
                    }
                }
                2 if (signal as i32) <= 1 => {
                    let owner = word(mem, p + 24)?;
                    let abandoned = word(mem, p + 28)? as u8 != 0;
                    if (owner == 0) != (signal == 1) || (owner != 0 && abandoned) {
                        return Err(INVALID);
                    }
                    Object::Mutant {
                        owner,
                        depth: 1u32.wrapping_sub(signal),
                        abandoned,
                    }
                }
                _ => return Err(INVALID),
            };
            staged.entries.insert(p, obj);
        }
        let owner = kthread(t);
        let Some(status) = wait.acquire(&mut staged, owner)? else {
            return Ok(None);
        };
        let acquired = |p: u32| wait.all || wait.handles[(status & 63) as usize] == p;
        let new = staged
            .entries
            .iter()
            .filter(|(p, o)| {
                acquired(**p)
                    && matches!(o, Object::Mutant { .. })
                    && !self.guest_owners.contains_key(p)
            })
            .count();
        if self.guest_owners.len() + new > LIMIT {
            return Err(NO_MEMORY);
        }
        for (p, obj) in staged.entries {
            if !acquired(p) {
                continue;
            }
            let signal = match obj {
                Object::Event { manual: true, .. } => continue,
                Object::Event { .. } => 0,
                Object::Semaphore { count, .. } => count,
                Object::Mutant { depth, .. } => {
                    put(mem, p + 24, owner)?;
                    mem.copy_to_guest(p + 28, &[0]).map_err(|_| ACCESS)?;
                    self.guest_owners.insert(p, t.id);
                    1u32.wrapping_sub(depth)
                }
                _ => return Err(INVALID),
            };
            put(mem, p + 4, signal)?;
        }
        Ok(Some(status))
    }
}

impl KernelState {
    fn wake_guest(&mut self, mem: &mut XboxMemory, key: u32) {
        for t in &mut self.scheduler.queue {
            let Some(wait) = &t.wait else { continue };
            if !wait.guest || !wait.handles.contains(&key) || t.wake <= self.cycles {
                continue;
            }
            let result = match self.objects.acquire_guest(mem, t, wait) {
                Ok(None) => continue,
                Ok(Some(v)) | Err(v) => v,
            };
            t.wait = None;
            t.wake = 0;
            t.apc.alertable = false;
            t.cpu.gpr[EAX] = result;
        }
    }

    fn wait_guest(
        &mut self,
        t: &mut Thread,
        mem: &mut XboxMemory,
        n: u16,
        a: &[u32],
    ) -> Result<u32, u32> {
        let (handles, all, mode, alert, timeout) = if n == 159 {
            (vec![header(mem, a[0])?.0], false, a[2], a[3], a[4])
        } else {
            if !(1..=MAX_HANDLES).contains(&(a[0] as usize)) || a[2] > 1 {
                return Err(INVALID);
            }
            let mut bytes = [0u8; MAX_HANDLES * 4];
            let data = &mut bytes[..a[0] as usize * 4];
            mem.copy_from_guest(a[1], data).map_err(|_| ACCESS)?;
            let mut handles = Vec::with_capacity(a[0] as usize);
            for chunk in data.chunks_exact(4) {
                let p = u32::from_le_bytes(chunk.try_into().unwrap());
                handles.push(header(mem, p)?.0);
            }
            (handles, a[2] == 0, a[4], a[5], a[6])
        };
        let wait = Wait {
            handles,
            all,
            guest: true,
        };
        wait.validate(&self.objects)?;
        let wake = if timeout == 0 {
            u64::MAX
        } else {
            self.delay(mem, timeout)?
        };
        if t.irql > 2 || (t.irql == 2 && wake > self.cycles) {
            return Err(NOT_SUPPORTED);
        }
        if let Some(status) = self.objects.acquire_guest(mem, t, &wait)? {
            return Ok(status);
        }
        Ok(self.block_on(t, wait, wake, alert as u8 != 0 && mode as u8 == 1))
    }

    pub(crate) fn abandon_guest_mutants(
        &mut self,
        t: &Thread,
        mem: &mut XboxMemory,
    ) -> GuestResult<()> {
        let owned: Vec<_> = self
            .objects
            .guest_owners
            .iter()
            .filter_map(|(&p, &id)| (id == t.id).then_some(p))
            .collect();
        for p in owned {
            self.objects.guest_owners.remove(&p);
            if matches!(header(mem, p), Ok((_, 2, _))) && mem.read_word(p + 24)? == kthread(t) {
                mem.write_word(p + 24, 0)?;
                mem.copy_to_guest(p + 28, &[1])?;
                mem.write_word(p + 4, 1)?;
                self.wake_guest(mem, p);
            }
        }
        Ok(())
    }

    pub(crate) fn guest_dispatch(
        &mut self,
        n: u16,
        t: &mut Thread,
        mem: &mut XboxMemory,
        a: &[u32],
    ) -> Result<u32, u32> {
        match n {
            108 | 110 | 112 | 113 => return self.objects.initialize(mem, t, n, a),
            158 | 159 => return self.wait_guest(t, mem, n, a),
            _ => (),
        }
        let (p, kind, old) = header(mem, a[0])?;
        let signal = match (n, kind) {
            (97 | 149 | 150, 8 | 9) => return self.guest_timer(n, p, mem, a),
            (123 | 138 | 145, 0 | 1) if old <= 1 => u32::from(n != 138),
            (132, 5) => {
                let limit = word(mem, p + 16)?;
                if (limit as i32) <= 0 || old > limit || (a[2] as i32) <= 0 {
                    return Err(INVALID);
                }
                if a[2] > limit - old {
                    return Err(SEMAPHORE_LIMIT);
                }
                old + a[2]
            }
            (131, 2) => {
                let abandon = a[2] as u8 != 0;
                if (old as i32) > 0 || (!abandon && word(mem, p + 24)? != kthread(t)) {
                    return Err(MUTANT_NOT_OWNED);
                }
                if old != 0 && !abandon {
                    put(mem, p + 4, old.wrapping_add(1))?;
                    return Ok(old);
                }
                self.objects.guest_owners.remove(&p);
                put(mem, p + 24, 0)?;
                mem.copy_to_guest(p + 28, &[abandon as u8])
                    .map_err(|_| ACCESS)?;
                1
            }
            _ => return Err(INVALID),
        };
        put(mem, p + 4, signal)?;
        if signal > 0 {
            self.wake_guest(mem, p);
        }
        if n == 123 {
            put(mem, p + 4, 0)?;
        }
        Ok(old)
    }
}

impl KernelState {
    fn guest_timer(&mut self, n: u16, p: u32, mem: &mut XboxMemory, a: &[u32]) -> Result<u32, u32> {
        let old = self
            .objects
            .guest_timers
            .iter()
            .copied()
            .find(|&(_, addr)| addr == p);
        if n == 97 {
            if let Some(entry) = old {
                self.objects.guest_timers.remove(&entry);
            }
            mem.copy_to_guest(p + 3, &[0]).map_err(|_| ACCESS)?;
            return Ok(u32::from(old.is_some()));
        }
        let due = (u64::from(a[1]) | u64::from(a[2]) << 32) as i64;
        let deadline = self.deadline_for(due);
        let (period, dpc) = if n == 150 { (a[3], a[4]) } else { (0, a[3]) };
        if (period as i32) < 0 {
            return Err(INVALID);
        }
        if dpc != 0 {
            let address = key(mem, dpc, 28)?;
            if (address < p + 40 && address + 28 > p) || word(mem, dpc)? & 0xffff != 19 {
                return Err(INVALID);
            }
        }
        if let Some(entry) = old {
            self.objects.guest_timers.remove(&entry);
        } else if self.objects.guest_timers.len() >= LIMIT {
            return Err(NO_MEMORY);
        }
        mem.copy_to_guest(p + 1, &[u8::from(due >= 0), 10, 1])
            .map_err(|_| ACCESS)?;
        put(mem, p + 4, 0)?;
        mem.copy_to_guest(p + 16, &ticks(deadline).to_le_bytes())
            .map_err(|_| ACCESS)?;
        put(mem, p + 32, dpc)?;
        put(mem, p + 36, period)?;
        self.objects.guest_timers.insert((deadline, p));
        self.expire_guest_timers(mem).map_err(|_| ACCESS)?;
        Ok(u32::from(old.is_some()))
    }

    pub(crate) fn expire_guest_timers(&mut self, mem: &mut XboxMemory) -> GuestResult<()> {
        while let Some(&(due, p)) = self.objects.guest_timers.first() {
            if due > self.cycles {
                break;
            }
            self.objects.guest_timers.pop_first();
            if !matches!(header(mem, p), Ok((_, 8 | 9, _))) || mem.read_word(p)? >> 24 == 0 {
                continue;
            }
            let dpc = mem.read_word(p + 32)?;
            let period = u64::from((mem.read_word(p + 36)? as i32).max(0) as u32) * (CPU_HZ / 1000);
            let next = if period > 0 {
                self.cycles
                    .checked_add(period - (self.cycles - due) % period)
            } else {
                None
            };
            if let Some(deadline) = next {
                self.objects.guest_timers.insert((deadline, p));
                mem.copy_to_guest(p + 16, &ticks(deadline).to_le_bytes())?;
                mem.copy_to_guest(p + 1, &[0])?;
            } else {
                mem.copy_to_guest(p + 3, &[0])?;
            }
            mem.write_word(p + 4, 1)?;
            self.wake_guest(mem, p);
            if dpc != 0 {
                let now = BOOT_TIME + ticks(self.cycles);
                self.dpc(119, mem, &[dpc, now as u32, (now >> 32) as u32])?;
            }
        }
        Ok(())
    }
}
