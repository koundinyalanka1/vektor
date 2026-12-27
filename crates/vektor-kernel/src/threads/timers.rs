//! Kernel timers use guest cycles. The ordered deadline index is derived
//! from object state and rebuilt on restore.
use super::*;

impl KernelState {
    pub fn timer_deadline(&self) -> Option<u64> {
        self.objects
            .timers
            .first()
            .into_iter()
            .chain(self.objects.guest_timers.first())
            .min()
            .map(|(due, _)| *due)
    }

    pub(in crate::threads) fn timer_call(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
    ) -> Result<u32, u32> {
        let h = a[0];
        let arm = if n == 229 {
            if a[2] != 0 || a[5] as u8 != 0 {
                return Err(NOT_SUPPORTED);
            }
            if (a[6] as i32) < 0 {
                return Err(INVALID);
            }
            Some((self.delay(mem, a[1])?, u64::from(a[6]) * (CPU_HZ / 1000)))
        } else {
            None
        };
        let Some(Object::Timer {
            set, due, period, ..
        }) = self.objects.entries.get_mut(&h)
        else {
            return Err(INVALID_HANDLE);
        };
        if n == 216 {
            let mut bytes = [0; 16];
            let remaining = due.map_or(0, |d| ticks(d.saturating_sub(self.cycles)));
            bytes[..8].copy_from_slice(&remaining.to_le_bytes());
            bytes[8] = u8::from(*set);
            mem.copy_to_guest(a[1], &bytes).map_err(|_| ACCESS)?;
            return Ok(0);
        }
        let prev = if n == 229 { a[7] } else { a[1] };
        if prev != 0 {
            mem.copy_to_guest(prev, &[u8::from(*set)])
                .map_err(|_| ACCESS)?;
        }
        if let Some(old) = due.take() {
            self.objects.timers.remove(&(old, h));
        }
        *period = 0;
        if let Some((deadline, interval)) = arm {
            *set = false;
            *due = Some(deadline);
            *period = interval;
            self.objects.timers.insert((deadline, h));
            self.expire_timers();
        }
        Ok(0)
    }

    pub(crate) fn expire_timers(&mut self) {
        while let Some(&(deadline, h)) = self.objects.timers.first() {
            if deadline > self.cycles {
                break;
            }
            self.objects.timers.pop_first();
            let Some(Object::Timer {
                set, due, period, ..
            }) = self.objects.entries.get_mut(&h)
            else {
                continue;
            };
            *set = true;
            // Keep the original phase if an HLE call crossed a deadline.
            // Multiple missed periods coalesce into one signal.
            *due = if *period == 0 {
                None
            } else {
                let delta = *period - (self.cycles - deadline) % *period;
                self.cycles.checked_add(delta)
            };
            if let Some(next) = *due {
                self.objects.timers.insert((next, h));
            }
            self.wake_waiters(h);
        }
    }
}
