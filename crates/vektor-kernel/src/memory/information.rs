//! Derive guest memory and process accounting from the same region lists
//! that back reservations, allocations, stacks and loaded XBE pages.
use super::*;
use crate::KernelState;
const FREE: u32 = 0x10000;
const PRIVATE: u32 = 0x20000;
const IMAGE: u32 = 0x1000000;
const LENGTH_MISMATCH: u32 = 0xc0000004;

fn write_words<const N: usize>(mem: &mut XboxMemory, p: u32, words: [u32; N]) -> Result<u32, u32> {
    mem.copy_to_guest(p, words.map(u32::to_le_bytes).as_flattened())
        .map_err(|_| ACCESS)?;
    Ok(0)
}
impl MemoryManager {
    pub(crate) fn system(
        &mut self,
        n: u32,
        protect: u32,
        stack: bool,
        mem: &mut XboxMemory,
    ) -> u32 {
        if !matches!(protect, 4 | 0x204 | 0x404) {
            return 0;
        }
        let Some(base) = self.claim(n, 0, u32::MAX, STEP, Kind::System { protect, stack }) else {
            return 0;
        };
        let size = self.used[&base].size;
        let Ok(data) = mem.physical_bytes_mut(base, size as usize) else {
            self.release(base);
            return 0;
        };
        data.fill(0);
        KERNEL + base + if stack { size } else { 0 }
    }
    pub(crate) fn release_system(&mut self, addr: u32, extent: u32, stack: bool) -> u32 {
        let Some(base) = addr.checked_sub(KERNEL) else {
            return 0;
        };
        let Some(r) = self.used.get(&base) else {
            return 0;
        };
        if !matches!(r.kind,Kind::System{stack:s,..} if stack==s) {
            return 0;
        }
        let size = r.size;
        if stack {
            if addr + size != extent {
                return 0;
            }
        } else if extent != 0 && extent.checked_next_multiple_of(STEP) != Some(size) {
            return 0;
        }
        self.release(base);
        size / STEP
    }
    fn basic(&self, addr: u32, mem: &XboxMemory, image_base: u32) -> Result<[u32; 7], u32> {
        if addr >= KERNEL {
            return Err(INVALID);
        }
        let start = addr & !(STEP - 1);
        if let Some((&base, region)) = self.used.range(..=start).next_back() {
            if let Kind::Virtual(allocation, pages) = &region.kind {
                let i = ((start - base) / STEP) as usize;
                if let Some(&p) = pages.get(i) {
                    let count = pages[i..].iter().take_while(|&&v| v == p).count() as u32;
                    return Ok([
                        start,
                        base,
                        *allocation,
                        count * STEP,
                        if p == 0 { RESERVE } else { COMMIT },
                        p,
                        PRIVATE,
                    ]);
                }
            }
        }
        let top = mem.ram().len() as u32;
        let protect = mem.protection(start);
        let mapped = protect != 0;
        let image = start >= image_base && start < self.initial.0;
        let stack = start > self.initial.1 && start < top;
        let mut end = if image {
            self.initial.0.next_multiple_of(STEP)
        } else if stack {
            top
        } else if start < image_base {
            image_base
        } else {
            KERNEL
        };
        if let Some((&next, _)) = self
            .used
            .range(start..)
            .find(|(_, r)| matches!(r.kind, Kind::Virtual(..)))
        {
            end = end.min(next);
        }
        let mut next = start + STEP;
        while next < end && next < top && mem.protection(next) == protect {
            next += STEP;
        }
        let bytes = if next >= top && !mapped {
            end - start
        } else {
            next - start
        };
        Ok(if image {
            [
                start,
                image_base,
                0x20,
                bytes,
                if mapped { COMMIT } else { RESERVE },
                protect,
                IMAGE,
            ]
        } else if mapped {
            [
                start,
                self.initial.1 + STEP,
                4,
                bytes,
                COMMIT,
                protect,
                PRIVATE,
            ]
        } else {
            [start, 0, 0, bytes, FREE, 0, 0]
        })
    }
    fn statistics(
        &self,
        mem: &XboxMemory,
        image_base: u32,
        workers: impl Iterator<Item = u32>,
    ) -> [u32; 9] {
        let total = mem.ram().len() as u32 / STEP;
        let free = self.free.iter().map(|(from, to)| (to - from) / STEP).sum();
        let image = (image_base..self.initial.0)
            .step_by(PAGE)
            .filter(|&p| mem.protection(p) != 0)
            .count() as u32;
        let mut stack = total.saturating_sub(self.initial.1 / STEP + 1);
        for base in workers {
            if let Some(r) = self.used.get(&(base - KERNEL)) {
                stack += r.size / STEP;
            }
        }
        let (mut committed, mut reserved, mut pool) = (0, 0, 0);
        for r in self.used.values() {
            match &r.kind {
                Kind::Virtual(_, pages) => {
                    reserved += r.size;
                    committed += pages.iter().filter(|&&p| p != 0).count() as u32 * STEP;
                }
                Kind::System { stack: true, .. } => stack += r.size / STEP,
                Kind::Pool { .. } => pool += r.size / STEP,
                _ => (),
            }
        }
        [36, total, free, committed, reserved, 0, pool, stack, image]
    }
}
impl KernelState {
    pub(crate) fn memory_information(
        &self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
    ) -> Result<u32, u32> {
        let image_base = self.sections.base();
        if n == 217 {
            return write_words(mem, a[1], self.memory.basic(a[0], mem, image_base)?);
        }
        let expected = if n == 181 { 36 } else { 12 };
        if mem.read_word(a[0]).map_err(|_| ACCESS)? != expected {
            return Err(LENGTH_MISMATCH);
        }
        if n == 181 {
            let workers = self.objects.allocations.values().map(|&(stack, _)| stack);
            let words = self.memory.statistics(mem, image_base, workers);
            write_words(mem, a[0], words)
        } else {
            // During dispatch the current thread is outside the ready queue.
            let live = self.scheduler.queue.len() + 1;
            let handles = self.storage.count() + self.objects.entries.len();
            write_words(mem, a[0], [12, live as u32, handles as u32])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::{RamSize, snapshot::Decoder};
    #[test]
    fn query_tracks_reservations_protection_splits_and_unmapped_space() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut m = MemoryManager::new(0x13000, 0x3fef000);
        let p = KERNEL + 0x5000;
        mem.write_word(p, 0x20000).unwrap();
        mem.write_word(p + 4, 0x5000).unwrap();
        m.virtual_call(184, &[p, 0, p + 4, RESERVE, 0x40], &mut mem)
            .unwrap();
        assert_eq!(
            m.basic(0x1f123, &mem, 0x10000),
            Ok([0x1f000, 0, 0, STEP, FREE, 0, 0])
        );
        assert_eq!(
            m.basic(0x21123, &mem, 0x10000),
            Ok([0x21000, 0x20000, 0x40, 4 * STEP, RESERVE, 0, PRIVATE])
        );
        mem.write_word(p + 4, 3 * STEP).unwrap();
        m.virtual_call(184, &[p, 0, p + 4, COMMIT, 4], &mut mem)
            .unwrap();
        mem.write_word(p, 0x22000).unwrap();
        mem.write_word(p + 4, STEP).unwrap();
        m.virtual_call(204, &[p, p + 4, 2, p + 8], &mut mem)
            .unwrap();
        let mut out = vec![];
        m.save(&mut out);
        let m = m.restore(&mut Decoder::new(&out)).unwrap();
        assert_eq!(
            m.basic(0x20080, &mem, 0x10000),
            Ok([0x20000, 0x20000, 0x40, 2 * STEP, COMMIT, 4, PRIVATE])
        );
        assert_eq!(
            m.basic(0x22010, &mem, 0x10000),
            Ok([0x22000, 0x20000, 0x40, STEP, COMMIT, 2, PRIVATE])
        );
        assert_eq!(
            m.basic(0x7fffffff, &mem, 0x10000),
            Ok([0x7ffff000, 0, 0, STEP, FREE, 0, 0])
        );
        assert_eq!(m.basic(KERNEL, &mem, 0x10000), Err(INVALID));
        assert_eq!(mem.protection(0x22000), 2);
        assert_eq!(mem.protection(0x23000), 0);
        let counts = m.statistics(&mem, 0x10000, std::iter::empty());
        assert_eq!(&counts[3..5], &[3 * STEP, 5 * STEP]);
    }
    #[test]
    fn system_and_stack_allocations_are_typed_and_reclaimed() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut m = MemoryManager::new(0x14000, 0x3fef000);
        let free = m.statistics(&mem, 0x10000, std::iter::empty())[2];
        let data = m.system(4097, 0x204, false, &mut mem);
        let top = m.system(8192, 4, true, &mut mem);
        assert_eq!(top, data + 4 * STEP);
        assert_eq!(m.query(data + 1024, false), 0x204);
        assert_eq!(m.query(top - 4, true), 8192);
        mem.write_word(data, 37).unwrap();
        let mut out = vec![];
        m.save(&mut out);
        let mut m = m.restore(&mut Decoder::new(&out)).unwrap();
        let counts = m.statistics(&mem, 0x10000, std::iter::empty());
        assert_eq!((counts[2], counts[7]), (free - 4, 18));
        m.free_contiguous(data);
        assert_eq!(m.release_system(data, STEP, false), 0);
        assert_eq!(m.release_system(top - 8192, 0, false), 0);
        assert_eq!(m.release_system(data, 4097, false), 2);
        assert_eq!(m.release_system(top - 8192, top, true), 2);
        assert_eq!(m.statistics(&mem, 0x10000, std::iter::empty())[2], free);
        assert_eq!(m.system(4096, 4, false, &mut mem), data);
        assert_eq!(mem.read_word(data), Ok(0));
    }
}
