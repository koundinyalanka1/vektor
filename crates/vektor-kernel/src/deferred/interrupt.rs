//! Guest KINTERRUPT objects. A service routine is always guest code.
//! Only the connection order, masks and in-flight dispatch are host-owned.
use super::*;

const VECTOR: u32 = 0x30;
const LIMIT: usize = 64;
const SIZE: usize = 112;

#[derive(Clone, Copy)]
struct Entry {
    ptr: u32,
    line: u8,
    irql: u8,
    share: bool,
    edge: bool,
}
vektor_common::state_fields!(
    Entry {
        ptr,
        line,
        irql,
        share,
        edge
    },
    |e| e.ptr != 0 && e.ptr <= u32::MAX - 111 && e.line < 16 && (3..=31).contains(&e.irql)
);

#[derive(Default)]
pub(super) struct Interrupts {
    entries: Vec<Entry>,
    enabled: u16,
    asserted: u16,
    pending: u16,
    // Shared lines try each handler in connection order until claimed.
    cursor: [u8; 16],
    running: Option<u32>,
}
impl Snapshot for Interrupts {
    fn encode(&self, out: &mut Vec<u8>) {
        (self.entries.len() as u32).encode(out);
        for e in &self.entries {
            e.encode(out)
        }
        self.enabled.encode(out);
        self.asserted.encode(out);
        self.pending.encode(out);
        self.cursor.encode(out);
        self.running.encode(out);
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 31 {
            return Ok(Self::default());
        }
        let mut s = Self::default();
        for _ in 0..d.count(LIMIT)? {
            let entry = d.read()?;
            if !s.compatible(entry) {
                return Err(StateError::Corrupt);
            }
            s.entries.push(entry);
        }
        s.enabled = d.read()?;
        s.asserted = d.read()?;
        s.pending = d.read()?;
        s.cursor = d.read()?;
        s.running = d.read()?;
        for (line, &cursor) in s.cursor.iter().enumerate() {
            let mut chain = s.entries.iter().filter(|e| e.line as usize == line);
            let pending = s.pending & (1 << line) != 0;
            if (!pending && cursor != 0) || (pending && chain.nth(cursor as usize).is_none()) {
                return Err(StateError::Corrupt);
            }
        }
        if s.running.is_some()
            && !s.active().is_some_and(|e| {
                s.pending & (1 << e.line) != 0
                    && s.entries
                        .iter()
                        .filter(|x| x.line == e.line)
                        .nth(s.cursor[e.line as usize] as usize)
                        .is_some_and(|x| x.ptr == e.ptr)
            })
        {
            return Err(StateError::Corrupt);
        }
        Ok(s)
    }
}

impl Interrupts {
    fn compatible(&self, e: Entry) -> bool {
        self.entries.len() < LIMIT
            && self.entries.iter().all(|old| {
                old.ptr != e.ptr
                    && (old.line != e.line
                        || old.share && e.share && old.irql == e.irql && old.edge == e.edge)
            })
    }
    fn active(&self) -> Option<Entry> {
        let p = self.running?;
        self.entries.iter().find(|e| e.ptr == p).copied()
    }
    pub(super) fn level(&self) -> Option<u8> {
        self.active().map(|e| e.irql)
    }
    pub(super) fn ready(&self) -> bool {
        self.pending & self.enabled != 0 && self.running.is_none()
    }
    fn choose(&self) -> Option<Entry> {
        let mut skip = self.cursor;
        self.entries
            .iter()
            .filter(|e| {
                let slot = e.line as usize;
                if self.pending & self.enabled & (1 << slot) == 0 {
                    return false;
                }
                if skip[slot] != 0 {
                    skip[slot] -= 1;
                    false
                } else {
                    true
                }
            })
            .enumerate()
            .max_by_key(|(index, e)| (e.irql, std::cmp::Reverse(*index)))
            .map(|(_, e)| *e)
    }
    pub(super) fn finish(&mut self, handled: bool) {
        let Some(e) = self.active() else { return };
        self.running = None;
        let slot = e.line as usize;
        self.cursor[slot] += 1;
        let last =
            self.cursor[slot] as usize >= self.entries.iter().filter(|x| x.line == e.line).count();
        if handled || last {
            self.cursor[slot] = 0;
            self.pending &= !(1 << slot);
        }
    }
}

impl KernelState {
    pub fn sample_interrupts(&mut self, lines: u16) {
        let s = &mut self.deferred.interrupts;
        if s.entries.is_empty() {
            return;
        }
        let active = s.active().map(|e| e.line);
        for e in &s.entries {
            let mask = 1u16 << e.line;
            if lines & mask == 0 {
                if !e.edge && active != Some(e.line) {
                    s.pending &= !mask;
                    s.cursor[e.line as usize] = 0;
                }
            } else if !e.edge || s.asserted & mask == 0 {
                s.pending |= mask;
            }
        }
        s.asserted = lines;
    }
    pub(crate) fn interrupt_call(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
    ) -> GuestResult<u32> {
        let p = a[0];
        let s = &mut self.deferred.interrupts;
        match n {
            39 | 43 => {
                if p < 16 {
                    if n == 39 {
                        s.enabled &= !(1 << p);
                    } else {
                        s.enabled |= 1 << p;
                    }
                }
            }
            44 => {
                let (vector, level) = if p < 16 {
                    (VECTOR + p, 26 - p as u8)
                } else {
                    (0, 0)
                };
                mem.copy_to_guest(a[1], &[level])?;
                return Ok(vector);
            }
            109 => {
                if s.entries.iter().any(|e| e.ptr == p) {
                    return Err(Fault::Unsupported("reinitializing connected KINTERRUPT"));
                }
                let mut record = [0u32; 28];
                record[0] = a[1];
                record[1] = a[2];
                record[2] = a[3].wrapping_sub(VECTOR);
                record[3] = a[4] & 255;
                record[4] = (u32::from(a[6] as u8 != 0) << 8) | ((a[5] & 255) << 16);
                mem.copy_to_guest(p, record.map(u32::to_le_bytes).as_flattened())?;
            }
            98 => {
                mem.validate(p, SIZE, false)?;
                let line = mem.read_word(p + 8)?;
                let level = mem.read_word(p + 12)?;
                let flags = mem.read_word(p + 16)?;
                if p == 0
                    || mem.read_word(p)? == 0
                    || line >= 16
                    || !(3..=31).contains(&level)
                    || flags & 255 != 0
                    || flags >> 16 & 255 > 1
                {
                    return Ok(0);
                }
                let e = Entry {
                    ptr: p,
                    line: line as u8,
                    irql: level as u8,
                    share: flags & 0xff00 != 0,
                    edge: flags & 0xff0000 != 0,
                };
                if !s.compatible(e) {
                    return Ok(0);
                }
                mem.copy_to_guest(p + 16, &[1])?;
                s.entries.push(e);
                s.enabled |= 1 << line;
                return Ok(1);
            }
            100 => {
                let Some(i) = s.entries.iter().position(|e| e.ptr == p) else {
                    return Ok(0);
                };
                let line = s.entries[i].line;
                if s.active().is_some_and(|e| e.line == line) {
                    return Ok(0);
                }
                mem.copy_to_guest(p + 16, &[0])?;
                s.entries.remove(i);
                s.cursor[line as usize] = 0;
                if !s.entries.iter().any(|e| e.line == line) {
                    let mask = !(1 << line);
                    s.enabled &= mask;
                    s.pending &= mask;
                    s.asserted &= mask;
                }
                return Ok(1);
            }
            _ => return Err(Fault::Ordinal(n)),
        }
        Ok(0)
    }
    /// On the single Xbox CPU, holding the device IRQL excludes its ISR.
    /// Keep the surrounding DPC or ISR intact while the guest calls back.
    pub(crate) fn synchronize_interrupt(
        &mut self,
        t: &mut Thread,
        mem: &mut XboxMemory,
        a: &[u32],
        ret: u32,
        new_sp: u32,
    ) -> GuestResult<Effect> {
        let ptr = a[0];
        mem.validate(ptr, SIZE, false)?;
        let level = self
            .deferred
            .interrupts
            .entries
            .iter()
            .find(|e| e.ptr == ptr)
            .map_or_else(|| mem.read_word(ptr + 12), |e| Ok(u32::from(e.irql)))?;
        if ptr == 0
            || a[1] == 0
            || !(3..=31).contains(&level)
            || level < u32::from(t.irql)
            || self.deferred.synchronized.len() >= SYNC_LIMIT
        {
            return Err(Fault::Unsupported("invalid interrupt synchronization"));
        }
        let level = level as u8;
        let sp = new_sp.checked_sub(8).ok_or(Fault::Write(new_sp))?;
        let irql = t.cpu.fs_base.wrapping_add(0x24);
        mem.validate(irql, 1, true)?;
        mem.copy_to_guest(
            sp,
            [CALLBACK_RETURN, a[2]].map(u32::to_le_bytes).as_flattened(),
        )?;
        mem.copy_to_guest(irql, &[level])?;
        let mut cpu = t.cpu.clone();
        cpu.gpr[ESP] = new_sp;
        cpu.eip = ret;
        self.deferred.synchronized.push(Synchronized {
            caller: Call {
                id: t.id,
                irql: t.irql,
                cpu,
            },
            level,
        });
        t.irql = level;
        t.cpu.gpr[ESP] = sp;
        t.cpu.eip = a[1];
        Ok(Effect::Continue)
    }
    pub(super) fn enter_interrupt(
        &mut self,
        t: &mut Thread,
        mem: &mut XboxMemory,
    ) -> GuestResult<bool> {
        let s = &mut self.deferred.interrupts;
        if !s.ready() {
            return Ok(false);
        }
        let Some(e) = s.choose().filter(|e| e.irql > t.irql) else {
            return Ok(false);
        };
        let ip = mem.read_word(e.ptr)?;
        let frame = [CALLBACK_RETURN, e.ptr, mem.read_word(e.ptr + 4)?];
        let sp = t.cpu.gpr[ESP]
            .checked_sub(12)
            .ok_or(Fault::Write(t.cpu.gpr[ESP]))?;
        let level = t.cpu.fs_base.wrapping_add(0x24);
        mem.validate(sp, 12, true)?;
        mem.validate(level, 1, true)?;
        let count = mem.read_word(e.ptr + 20)?;
        mem.write_word(e.ptr + 20, count.wrapping_add(1))?;
        mem.copy_to_guest(sp, frame.map(u32::to_le_bytes).as_flattened())?;
        mem.copy_to_guest(level, &[e.irql])?;
        t.cpu.wake_from_halt();
        self.deferred.active = Some(Call {
            id: t.id,
            irql: t.irql,
            cpu: t.cpu.clone(),
        });
        s.running = Some(e.ptr);
        t.irql = e.irql;
        t.cpu.gpr[ESP] = sp;
        t.cpu.eip = ip;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_edge_is_delivered_in_order_across_restore() {
        let mut mem = XboxMemory::new(vektor_common::RamSize::Retail);
        let mut k = KernelState::boot(X86Cpu::new(0, KERNEL + 0x4000), 0x10000, 0x40000);
        k.prepare_main(&mut mem, None, 0x41000, 0x50000).unwrap();
        for (n, share) in [1, 1, 0].into_iter().enumerate() {
            let ptr = KERNEL + 0x1000 + n as u32 * 128;
            k.interrupt_call(109, &[ptr, ptr + 64, 9, 0x33, 23, 1, share], &mut mem)
                .unwrap();
            assert_eq!(k.interrupt_call(98, &[ptr], &mut mem).unwrap(), share);
        }
        let (mut t, borrowed) = k.next_slice().unwrap();
        k.interrupt_call(39, &[3], &mut mem).unwrap();
        k.sample_interrupts(8);
        k.sample_interrupts(0);
        k.start_raised_callback(&mut t, &mut mem).unwrap();
        assert_eq!(t.cpu.eip, 0);
        k.interrupt_call(43, &[3, 1], &mut mem).unwrap();
        for (n, claimed) in [0, 1].into_iter().enumerate() {
            k.start_raised_callback(&mut t, &mut mem).unwrap();
            let ptr = KERNEL + 0x1000 + n as u32 * 128;
            assert_eq!((t.cpu.eip, t.irql), (ptr + 64, 23));
            assert_eq!(k.interrupt_call(100, &[ptr], &mut mem).unwrap(), 0);
            k.end_slice(t, borrowed);
            let mut bytes = vec![];
            k.save(&mut bytes);
            k = k.restore(&mut Decoder::new(&bytes)).unwrap();
            (t, _) = k.next_slice().unwrap();
            t.cpu.gpr[ESP] += 12;
            t.cpu.gpr[EAX] = claimed;
            k.finish_raised_callback(&mut t, &mut mem).unwrap();
        }
        assert!(!k.deferred.interrupts.ready());
        assert_eq!(t.cpu.eip, 0);
        for p in [KERNEL + 0x1000, KERNEL + 0x1080] {
            assert_eq!(k.interrupt_call(100, &[p], &mut mem).unwrap(), 1);
            assert_eq!(mem.read_word(p + 20).unwrap(), 1);
        }
        k.sample_interrupts(8);
        assert!(!k.deferred.interrupts.ready());
    }
}
