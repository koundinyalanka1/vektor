//! One physical inventory for contiguous regions, private thread data and
//! identity-mapped user reservations. Endpoints in the free map are exclusive.
mod information;
mod persistent;
use super::{ACCESS, INVALID, NO_MEMORY, NOT_SUPPORTED};
use std::collections::{BTreeMap, BTreeSet};
use vektor_mem::{KERNEL, PAGE, Permissions, XboxMemory};
const STEP: u32 = PAGE as u32;
const RESERVE: u32 = 0x2000;
const COMMIT: u32 = 0x1000;
const RELEASE: u32 = 0x8000;
const DECOMMIT: u32 = 0x4000;
const CONFLICT: u32 = 0xc0000018;
const UNCOMMITTED: u32 = 0xc000002d;
enum Kind {
    Internal,
    Pool { stride: u32, tags: Vec<Option<u32>> },
    Physical(u32),
    Virtual(u32, Vec<u32>),
    System { protect: u32, stack: bool },
}
struct Region {
    size: u32,
    kind: Kind,
}
pub(super) struct MemoryManager {
    initial: (u32, u32),
    free: BTreeMap<u32, u32>,
    used: BTreeMap<u32, Region>,
    available: BTreeSet<(u32, u32)>,
    persistence: persistent::Persistence,
}
fn permissions(protect: u32) -> Result<Option<Permissions>, u32> {
    if protect & !0x6ff != 0 {
        return Err(NOT_SUPPORTED);
    }
    match protect & 255 {
        0 | 1 => Ok(None),
        2 | 4 | 0x10 | 0x20 | 0x40 => Ok(Some(Permissions {
            write: matches!(protect & 255, 4 | 0x40),
            execute: protect & 0x70 != 0,
        })),
        _ => Err(NOT_SUPPORTED),
    }
}
impl MemoryManager {
    pub fn new(start: u32, limit: u32) -> Self {
        let mut free = BTreeMap::new();
        let end = limit & !(STEP - 1);
        if let Some(base) = start.max(STEP).checked_next_multiple_of(STEP) {
            if base < end {
                free.insert(base, end);
            }
        }
        Self {
            initial: (start, limit),
            free,
            used: BTreeMap::new(),
            available: BTreeSet::new(),
            persistence: Default::default(),
        }
    }
    fn claim(&mut self, n: u32, low: u32, high: u32, alignment: u32, kind: Kind) -> Option<u32> {
        if n == 0 || (alignment != 0 && !alignment.is_power_of_two()) {
            return None;
        }
        let size = n.checked_next_multiple_of(STEP)?;
        let (from, to, base, end) = self.free.iter().find_map(|(&from, &to)| {
            let base = from
                .max(low)
                .checked_next_multiple_of(alignment.max(STEP))?;
            let end = base.checked_add(size)?;
            (end <= to && end - 1 <= high).then_some((from, to, base, end))
        })?;
        self.free.remove(&from);
        if from < base {
            self.free.insert(from, base);
        }
        if end < to {
            self.free.insert(end, to);
        }
        self.used.insert(base, Region { size, kind });
        Some(base)
    }
    fn release(&mut self, base: u32) {
        let Some(r) = self.used.remove(&base) else {
            return;
        };
        let mut end = base + r.size;
        let mut start = base;
        if let Some((&prev, &last)) = self.free.range(..base).next_back() {
            if last == base {
                start = prev;
                self.free.remove(&prev);
            }
        }
        if let Some(next) = self.free.remove(&end) {
            end = next
        }
        self.free.insert(start, end);
    }
    // Small blocks share a size-class page, large blocks own an entire
    // contiguous run. Host metadata cannot be forged by guest writes.
    pub fn pool(&mut self, bytes: u32, tag: u32) -> Option<u32> {
        let stride = if bytes <= STEP {
            bytes.max(32).next_power_of_two()
        } else {
            bytes.checked_next_multiple_of(STEP)?
        };
        if let Some(&(size, base)) = self.available.range((stride, 0)..).next() {
            if size == stride {
                let Kind::Pool { tags, .. } = &mut self.used.get_mut(&base)?.kind else {
                    return None;
                };
                let i = tags.iter().position(Option::is_none)?;
                tags[i] = Some(tag);
                if tags.iter().all(Option::is_some) {
                    self.available.remove(&(size, base));
                }
                return Some(KERNEL + base + stride * i as u32);
            }
        }
        let count = STEP.max(stride) / stride;
        let mut tags = vec![None; count as usize];
        tags[0] = Some(tag);
        let base = self.claim(stride, 0, u32::MAX, STEP, Kind::Pool { stride, tags })?;
        if count > 1 {
            self.available.insert((stride, base));
        }
        Some(KERNEL + base)
    }
    pub fn pool_size(&self, addr: u32) -> Option<u32> {
        let pa = addr.checked_sub(KERNEL)?;
        let (&base, r) = self.used.range(..=pa).next_back()?;
        let Kind::Pool { stride, tags } = &r.kind else {
            return None;
        };
        let offset = pa - base;
        if offset % stride != 0 {
            return None;
        }
        tags.get((offset / stride) as usize)?.map(|_| *stride)
    }
    pub fn free_pool(&mut self, addr: u32) -> bool {
        let Some(stride) = self.pool_size(addr) else {
            return false;
        };
        let pa = addr - KERNEL;
        let base = pa & !(STEP - 1);
        let Some(Region {
            kind: Kind::Pool { tags, .. },
            ..
        }) = self.used.get_mut(&base)
        else {
            return false;
        };
        tags[((pa - base) / stride) as usize] = None;
        if tags.iter().all(Option::is_none) {
            self.available.remove(&(stride, base));
            self.release(base);
        } else {
            self.available.insert((stride, base));
        }
        true
    }
    pub fn private(&mut self, n: u32) -> Option<u32> {
        self.claim(n, 0, u32::MAX, STEP, Kind::Internal)
            .map(|pa| pa + KERNEL)
    }
    pub fn free_private(&mut self, ptr: u32) {
        if let Some(pa) = ptr.checked_sub(KERNEL) {
            if matches!(self.used.get(&pa).map(|r| &r.kind), Some(Kind::Internal)) {
                self.release(pa)
            }
        }
    }
    pub fn contiguous(&mut self, n: u32, low: u32, high: u32, align: u32, protect: u32) -> u32 {
        if !matches!(protect, 4 | 0x204 | 0x404) {
            return 0;
        }
        self.claim(n, low, high, align, Kind::Physical(protect))
            .map_or(0, |pa| pa + KERNEL)
    }
    pub fn free_contiguous(&mut self, ptr: u32) {
        if let Some(pa) = ptr.checked_sub(KERNEL) {
            if let Some(Region {
                size,
                kind: Kind::Physical(_),
            }) = self.used.get(&pa)
            {
                for p in (pa..pa + *size).step_by(PAGE) {
                    self.persistence.pages.remove(&p);
                }
                self.release(pa)
            }
        }
    }
    pub fn query(&self, va: u32, size: bool) -> u32 {
        let address = va & !KERNEL;
        let Some((&base, r)) = self.used.range(..=address).next_back() else {
            return 0;
        };
        if address - base >= r.size {
            return 0;
        }
        match &r.kind {
            Kind::Physical(p) | Kind::System { protect: p, .. } if va >= KERNEL => {
                if size {
                    r.size
                } else {
                    *p
                }
            }
            Kind::Virtual(_, p) if va < KERNEL => {
                if size {
                    r.size
                } else {
                    p[((address - base) / STEP) as usize]
                }
            }
            _ => 0,
        }
    }
    pub fn virtual_call(&mut self, n: u16, a: &[u32], mem: &mut XboxMemory) -> Result<u32, u32> {
        let pbase = a[0];
        let plen = if n == 184 { a[2] } else { a[1] };
        let mut outputs = vec![pbase, plen];
        if n == 204 {
            outputs.push(a[3])
        }
        for &ptr in &outputs {
            mem.validate(ptr, 4, true).map_err(|_| ACCESS)?
        }
        let requested = mem.read_word(pbase).map_err(|_| ACCESS)?;
        let mut base = requested & !(STEP - 1);
        let bytes = mem.read_word(plen).map_err(|_| ACCESS)?;
        let mut size = bytes
            .checked_add(requested - base)
            .and_then(|v| v.checked_next_multiple_of(STEP))
            .ok_or(INVALID)?;
        let (flags, protect) = match n {
            184 if a[1] == 0 && matches!(a[3], COMMIT | RESERVE | 0x3000) => (a[3], a[4]),
            199 if matches!(a[2], RELEASE | DECOMMIT) => (a[2], 0),
            204 => (0, a[2]),
            _ => return Err(NOT_SUPPORTED),
        };
        if n != 199 && protect & 255 == 0 {
            return Err(INVALID);
        }
        let rights = permissions(protect)?;
        if size == 0 && flags != RELEASE {
            return Err(INVALID);
        }
        if flags == RELEASE && (bytes != 0 || requested != base) {
            return Err(INVALID);
        }
        let reserve = n == 184 && (flags & RESERVE != 0 || requested == 0);
        if reserve {
            if size as usize > mem.ram().len() {
                return Err(NO_MEMORY);
            }
            let high = if requested == 0 {
                u32::MAX
            } else {
                base.checked_add(size - 1).ok_or(INVALID)?
            };
            base = self
                .claim(
                    size,
                    base,
                    high,
                    STEP,
                    Kind::Virtual(protect, vec![0; (size / STEP) as usize]),
                )
                .ok_or(CONFLICT)?;
        }
        let (&start, r) = self.used.range_mut(..=base).next_back().ok_or(CONFLICT)?;
        let Kind::Virtual(_, pages) = &mut r.kind else {
            return Err(CONFLICT);
        };
        if flags == RELEASE {
            if start != base {
                return Err(INVALID);
            }
            size = r.size;
        }
        if base - start >= r.size || size > r.size - (base - start) {
            return Err(CONFLICT);
        }
        if n != 184
            && outputs
                .iter()
                .any(|&ptr| ptr < base + size && ptr + 3 >= base)
        {
            return Err(INVALID);
        }
        let first = ((base - start) / STEP) as usize;
        let span = &mut pages[first..first + (size / STEP) as usize];
        if n == 204 {
            if span.contains(&0) {
                return Err(UNCOMMITTED);
            }
            mem.write_word(a[3], span[0]).map_err(|_| ACCESS)?;
        }
        if flags != RESERVE {
            for (idx, old) in span.iter_mut().enumerate() {
                if n == 184 && *old != 0 {
                    continue;
                }
                mem.map_user_page(base + idx as u32 * STEP, rights, n == 184)
                    .map_err(|_| ACCESS)?;
                *old = protect;
            }
        }
        if flags == RELEASE {
            self.release(base)
        }
        mem.write_word(pbase, base).map_err(|_| ACCESS)?;
        mem.write_word(plen, size).map_err(|_| ACCESS)?;
        Ok(0)
    }
}

impl MemoryManager {
    pub(super) fn save(&self, out: &mut Vec<u8>) {
        use vektor_common::snapshot::Snapshot;
        (self.used.len() as u32).encode(out);
        for (&base, r) in &self.used {
            base.encode(out);
            r.size.encode(out);
            match &r.kind {
                Kind::Internal => out.push(0),
                Kind::Pool { stride, tags } => {
                    out.push(3);
                    stride.encode(out);
                    for tag in tags {
                        tag.encode(out);
                    }
                }
                Kind::Physical(protect) => {
                    out.push(1);
                    protect.encode(out);
                }
                Kind::System { protect, stack } => {
                    out.push(4);
                    protect.encode(out);
                    stack.encode(out);
                }
                Kind::Virtual(allocation, pages) => {
                    out.push(2);
                    allocation.encode(out);
                    for p in pages {
                        p.encode(out);
                    }
                }
            }
        }
        self.save_persistence(out);
    }
    pub(super) fn private_at(&self, addr: u32) -> bool {
        addr.checked_sub(KERNEL)
            .is_some_and(|pa| matches!(self.used.get(&pa).map(|r| &r.kind), Some(Kind::Internal)))
    }
    pub(super) fn restore(
        &self,
        input: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        use vektor_common::snapshot::StateError::Corrupt;
        // Rebuild holes from immutable boot limits. Replaying aligned claims
        // rejects regions that overlap one another, the XBE or main stack.
        let mut result = Self::new(self.initial.0, self.initial.1);
        let mut previous = 0;
        for _ in 0..input.count(self.initial.1 as usize / PAGE)? {
            let base = input.read::<u32>()?;
            let size = input.read::<u32>()?;
            let end = base.checked_add(size).ok_or(Corrupt)?;
            if base < previous || end > self.initial.1 || size == 0 || (size | base) % STEP != 0 {
                return Err(Corrupt);
            }
            previous = end;
            let kind = match input.read::<u8>()? {
                0 => Kind::Internal,
                1 => {
                    let p = input.read()?;
                    if !matches!(p, 4 | 0x204 | 0x404) {
                        return Err(Corrupt);
                    }
                    Kind::Physical(p)
                }
                4 if input.version() >= 26 => {
                    let protect = input.read()?;
                    let stack = input.read()?;
                    if !matches!(protect, 4 | 0x204 | 0x404) || (stack && protect != 4) {
                        return Err(Corrupt);
                    }
                    Kind::System { protect, stack }
                }
                2 => {
                    let allocation = if input.version() >= 26 {
                        input.read()?
                    } else {
                        4
                    };
                    if allocation & 255 == 0 || permissions(allocation).is_err() {
                        return Err(Corrupt);
                    }
                    let mut pages = Vec::new();
                    for _ in 0..size / STEP {
                        let p = input.read()?;
                        permissions(p).map_err(|_| Corrupt)?;
                        pages.push(p);
                    }
                    Kind::Virtual(allocation, pages)
                }
                3 if input.version() >= 12 => {
                    let stride = input.read::<u32>()?;
                    if stride < 32
                        || stride.max(STEP) != size
                        || (stride < STEP && !stride.is_power_of_two())
                    {
                        return Err(Corrupt);
                    }
                    let mut tags = Vec::new();
                    for _ in 0..size / stride {
                        tags.push(input.read::<Option<u32>>()?);
                    }
                    if tags.iter().all(Option::is_none) {
                        return Err(Corrupt);
                    }
                    if tags.iter().any(Option::is_none) {
                        result.available.insert((stride, base));
                    }
                    Kind::Pool { stride, tags }
                }
                _ => return Err(Corrupt),
            };
            if result.claim(size, base, end - 1, STEP, kind) != Some(base) {
                return Err(Corrupt);
            }
        }
        result.restore_persistence(input)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gaps_are_reusable_and_internal_pages_cannot_be_freed_by_guest() {
        let mut m = MemoryManager::new(0x8000, 0xe000);
        let p = m.contiguous(0x1001, 0x9000, 0xbfff, 0x2000, 4);
        assert_eq!(p, KERNEL + 0xa000);
        assert_eq!(m.query(p + 4, true), 0x2000);
        let stack = m.private(0x2000).unwrap();
        assert_eq!(stack, KERNEL + 0x8000);
        m.free_contiguous(stack);
        assert_eq!(m.contiguous(0x3000, 0, u32::MAX, 0, 4), 0);
        m.free_private(stack);
        m.free_contiguous(p);
        assert_eq!(m.contiguous(0x6000, 0, u32::MAX, 0, 4), KERNEL + 0x8000);
    }
    #[test]
    fn reserve_commit_protect_decommit_and_release() {
        let mut ram = XboxMemory::new(vektor_common::RamSize::Retail);
        let mut m = MemoryManager::new(0x20000, 0x24000);
        let p = KERNEL + 0x4000;
        let len = p + 4;
        ram.write_word(len, 0x1500).unwrap();
        let call = |m: &mut MemoryManager, ram: &mut XboxMemory, flags| {
            m.virtual_call(184, &[p, 0, len, flags, 4], ram)
        };
        assert_eq!(call(&mut m, &mut ram, RESERVE), Ok(0));
        let base = ram.read_word(p).unwrap();
        assert_eq!((base, ram.read_word(len).unwrap()), (0x20000, 0x2000));
        assert!(ram.read_word(base).is_err());
        assert_eq!(call(&mut m, &mut ram, COMMIT), Ok(0));
        ram.write_word(base + 4094, 0x12345678).unwrap();
        m.virtual_call(204, &[p, len, 2, p + 8], &mut ram).unwrap();
        assert_eq!(ram.read_word(p + 8), Ok(4));
        assert!(ram.write_word(base, 1).is_err());
        assert_eq!(ram.read_word(base + 4094), Ok(0x12345678));
        m.virtual_call(199, &[p, len, DECOMMIT], &mut ram).unwrap();
        assert!(ram.read_word(base).is_err());
        call(&mut m, &mut ram, COMMIT).unwrap();
        assert_eq!(ram.read_word(base + 4094), Ok(0));
        ram.write_word(len, 0).unwrap();
        m.virtual_call(199, &[p, len, RELEASE], &mut ram).unwrap();
        assert_eq!(m.contiguous(0x4000, 0, u32::MAX, 0, 4), KERNEL + base);
    }
}

#[test]
fn tagged_pool_reclaims_partial_pages_and_survives_restore() {
    use vektor_common::snapshot::Decoder;
    let mut m = MemoryManager::new(0x3000, 0x6000);
    let a = m.pool(21, 0x12345678).unwrap();
    let b = m.pool(32, 0).unwrap();
    assert_eq!(b, a + 32);
    let big = m.pool(4097, 1).unwrap();
    assert_eq!(m.pool_size(big), Some(8192));
    assert_eq!(m.pool(1024, 1), None);
    m.free_contiguous(a);
    assert_eq!(m.pool_size(a), Some(32));
    assert!(!m.free_pool(b + 4));
    assert!(m.free_pool(a));
    assert!(!m.free_pool(a));
    let mut state = Vec::new();
    m.save(&mut state);
    let mut restored = m.restore(&mut Decoder::new(&state)).unwrap();
    assert_eq!(restored.pool(1, 0), Some(a));
    assert!(!restored.free_pool(big + 4096));
    for p in [b, big, a] {
        assert!(restored.free_pool(p));
    }
    assert_eq!(restored.contiguous(12288, 0, u32::MAX, 0, 4), a);
}
