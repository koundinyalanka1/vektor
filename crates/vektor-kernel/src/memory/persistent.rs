//! Page-granular ownership across a requested quick reboot. Persistent
//! pages remain in the same physical allocation until a replacement boots.
use super::*;
use crate::KernelState;
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};

#[derive(Default)]
pub(super) struct Persistence {
    pub(super) pages: BTreeSet<u32>,
    pub(super) quick: bool,
}

impl MemoryManager {
    pub(crate) fn request_reboot(&mut self, quick: bool) {
        self.persistence.quick = quick;
    }
    fn physical_region(&self, base: u32, last: u32) -> Option<(u32, u32)> {
        let (&pa, r) = self.used.range(..=base).next_back()?;
        if let Kind::Physical(protect) = r.kind {
            if last < pa + r.size {
                return Some((pa, protect));
            }
        }
        None
    }

    pub(crate) fn persist(&mut self, ptr: u32, len: u32, persist: bool) -> GuestResult<()> {
        if len == 0 {
            return Ok(());
        }
        let first = ptr.checked_sub(KERNEL).ok_or(Fault::Write(ptr))?;
        let last = first.checked_add(len - 1).ok_or(Fault::Write(ptr))?;
        self.physical_region(first, last).ok_or(Fault::Write(ptr))?;
        for page in ((first & !(STEP - 1))..=last).step_by(PAGE) {
            if persist {
                self.persistence.pages.insert(page);
            } else {
                self.persistence.pages.remove(&page);
            }
        }
        Ok(())
    }
    pub(super) fn save_persistence(&self, out: &mut Vec<u8>) {
        self.persistence.quick.encode(out);
        (self.persistence.pages.len() as u32).encode(out);
        for p in &self.persistence.pages {
            p.encode(out);
        }
    }
    pub(super) fn restore_persistence(&mut self, input: &mut Decoder<'_>) -> StateResult<()> {
        if input.version() >= 36 {
            self.persistence.quick = input.read()?;
            for _ in 0..input.count(self.initial.1 as usize / PAGE)? {
                let p: u32 = input.read()?;
                if p % STEP != 0
                    || self.physical_region(p, p).is_none()
                    || !self.persistence.pages.insert(p)
                {
                    return Err(StateError::Corrupt);
                }
            }
        }
        Ok(())
    }
    fn retained(&self, ptr: u32) -> bool {
        ptr.checked_sub(KERNEL)
            .is_some_and(|pa| self.persistence.pages.contains(&(pa & !(STEP - 1))))
    }

    fn inherit(&mut self, old: &Self, mem: &mut XboxMemory, src: &XboxMemory) -> GuestResult<()> {
        // Adjacent allocations must stay independently freeable. Split an
        // original run if the title cleared persistence on individual pages.
        let mut pages = old.persistence.pages.iter().copied().peekable();
        while let Some(first) = pages.next() {
            let (base, protect) = old
                .physical_region(first, first)
                .ok_or(Fault::Read(first))?;
            let mut end = first + STEP;
            while pages.peek() == Some(&end)
                && old.physical_region(end, end) == Some((base, protect))
            {
                pages.next();
                end += STEP;
            }
            if self.claim(end - first, first, end - 1, STEP, Kind::Physical(protect)) != Some(first)
            {
                return Err(Fault::Unsupported(
                    "persistent RAM overlaps new boot layout",
                ));
            }
            mem.write_phys(first, &src.ram()[first as usize..end as usize])?;
        }
        self.persistence.pages.clone_from(&old.persistence.pages);
        Ok(())
    }
}
impl KernelState {
    pub fn quick_reboot_requested(&self) -> bool {
        self.memory.persistence.quick
    }
    /// Called on a disposable, cold replacement before the frontend swaps
    /// machines. A failed claim leaves the previous machine untouched.
    pub fn inherit_persistent(
        &mut self,
        old: &Self,
        mem: &mut XboxMemory,
        src: &XboxMemory,
    ) -> GuestResult<()> {
        if !old.quick_reboot_requested() {
            return Ok(());
        }
        self.memory.inherit(&old.memory, mem, src)?;
        let launch = src.read_word(KERNEL + crate::LAUNCH_PA)?;
        if launch % STEP == 0 && self.memory.retained(launch) {
            mem.write_word(KERNEL + crate::LAUNCH_PA, launch)?;
        }
        if self.memory.retained(old.console.saved) {
            self.console.saved = old.console.saved;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_ranges_and_freed_pages_never_change_ownership() {
        let mut m = MemoryManager::new(0x10000, 0x80000);
        let a = m.contiguous(8192, 0, u32::MAX, 0, 4);
        let b = m.contiguous(4096, 0, u32::MAX, 0, 0x404);
        assert_eq!(b, a + 8192);
        assert!(m.persist(a + 1, 8192, true).is_err());
        assert!(m.persist(b, u32::MAX, true).is_err());
        assert!(m.persistence.pages.is_empty());
        m.persist(a + 4095, 2, true).unwrap();
        m.persist(b, 1, true).unwrap();
        assert_eq!(m.persistence.pages.len(), 3);
        m.free_contiguous(a);
        assert_eq!(m.persistence.pages.len(), 1);
        assert_eq!(m.contiguous(8192, 0, u32::MAX, 0, 4), a);
        assert!(!m.retained(a));
        let mut dest = MemoryManager::new(0x10000, 0x80000);
        let src = XboxMemory::new(vektor_common::RamSize::Retail);
        let mut dst = XboxMemory::new(vektor_common::RamSize::Retail);
        dest.inherit(&m, &mut dst, &src).unwrap();
        assert_eq!(dest.query(b, false), 0x404);
        assert_eq!(dest.query(b, true), 4096);
        assert_eq!(dest.query(a, true), 0);
    }
}
