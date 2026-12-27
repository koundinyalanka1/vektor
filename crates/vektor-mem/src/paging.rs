//! Pentium III page walks for a guest that installs a directory with CR3.
//! The BIOS-free initial mapping uses the ordinary HLE read/write/exec tables.
//! With a directory active, read descriptors from physical RAM on each
//! access. INVLPG and directory switches need no separate TLB flush.
use super::*;
use vektor_common::Paging;

const PRESENT: u64 = 1;
const RW_BIT: u64 = 2;
const USER: u64 = 4;
const ACCESSED: u64 = 32;
const DIRTY: u64 = 64;
const PS: u64 = 128;
const PHYS: u64 = 0x000f_ffff_f000;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Access {
    Fetch,
    Read,
    Check,
    Write,
}

struct Walk<'a> {
    ram: &'a mut XboxMemory,
    va: u32,
    bits: u32,
    wide: bool,
    writable: bool,
    user: bool,
}

impl Walk<'_> {
    fn fault(&self, bits: u32) -> Fault {
        Fault::Page {
            address: self.va,
            code: self.bits | bits,
        }
    }
    fn entry(&self, base: u64, index: u32) -> GuestResult<(u32, u64)> {
        let size = if self.wide { 8 } else { 4 };
        let p = base + u64::from(index) * size;
        if p + size > self.ram.ram.len() as u64 {
            return Err(self.fault(0));
        }
        let mut slot = [0; 8];
        slot[..size as usize].copy_from_slice(&self.ram.ram[p as usize..(p + size) as usize]);
        let value = u64::from_le_bytes(slot);
        if value & PRESENT == 0 {
            return Err(self.fault(0));
        }
        if value >> 36 != 0 {
            return Err(self.fault(9));
        }
        Ok((p as u32, value))
    }
    fn mark(&mut self, p: u32, entry: u64, mask: u64) -> GuestResult<()> {
        // These flags live in byte zero. Preserve page-frame and software bits.
        if entry & mask != mask {
            self.ram.write_phys(p, &[(entry | mask) as u8])?;
        }
        Ok(())
    }
    fn record(&mut self, entry: u64) {
        self.writable &= entry & RW_BIT != 0;
        self.user &= entry & USER != 0;
    }
    fn lookup(&mut self, c: Paging, access: Access) -> GuestResult<u32> {
        let (p, de) = if self.wide {
            let (_, pdpt) = self.entry(u64::from(c.cr3 & !31), self.va >> 30)?;
            // A P6 PDPTE is neither a permission level nor a large leaf.
            if pdpt & 0x1e6 != 0 {
                return Err(self.fault(9));
            }
            self.entry(pdpt & PHYS, (self.va >> 21) & 511)?
        } else {
            self.entry(u64::from(c.cr3 & !4095), self.va >> 22)?
        };
        self.record(de);
        let (leaf, entry, physical) = if de & PS != 0 {
            if self.wide {
                if de & 0x1fe000 != 0 {
                    return Err(self.fault(9));
                }
                (
                    p,
                    de,
                    (de & PHYS & !0x1fffff) | u64::from(self.va & 0x1fffff),
                )
            } else {
                if c.cr4 & 16 == 0 || de & 0x3e0000 != 0 {
                    return Err(self.fault(9));
                }
                // PSE-36 encodes physical bits 35..32 in PDE bits 16..13.
                (
                    p,
                    de,
                    (de & 0xffc00000) | ((de & 0x1e000) << 19) | u64::from(self.va & 0x3fffff),
                )
            }
        } else {
            self.mark(p, de, ACCESSED)?;
            let index = (self.va >> 12) & if self.wide { 511 } else { 1023 };
            let (q, te) = self.entry(de & PHYS, index)?;
            self.record(te);
            (q, te, (te & PHYS) | u64::from(self.va & 4095))
        };
        if (c.user && !self.user)
            || (self.bits & 2 != 0 && (c.user || c.write_protect) && !self.writable)
        {
            return Err(self.fault(1));
        }
        let pa = u32::try_from(physical).map_err(|_| self.fault(0))?;
        if pa as usize >= self.ram.ram.len() && (access == Access::Fetch || device(pa).is_none()) {
            return Err(self.fault(0));
        }
        self.mark(
            leaf,
            entry,
            ACCESSED | if access == Access::Write { DIRTY } else { 0 },
        )?;
        if pa.wrapping_sub(PRAMIN) < INSTANCE_SIZE {
            if let Some(base) = self.ram.instance_window() {
                return Ok(base + (pa - PRAMIN));
            }
        }
        Ok(pa)
    }
}
impl XboxMemory {
    /// Read the active guest stack when entering an HLE thunk. Disallow
    /// device-backed stack words, including one side of a split operand.
    pub fn stack_word(&mut self, c: Option<Paging>, va: u32) -> GuestResult<u32> {
        let Some(c) = c else {
            return self.read_word(va);
        };
        let mut result = [0u8; 4];
        let mut written = 0;
        for (pa, n) in self.spans(c, va, 4, Access::Read)? {
            if device(pa).is_some() {
                return Err(Fault::Read(va));
            }
            result[written..written + n].copy_from_slice(&self.ram[pa as usize..pa as usize + n]);
            written += n;
        }
        Ok(u32::from_le_bytes(result))
    }
    pub(super) fn translate(&mut self, c: Paging, va: u32, access: Access) -> GuestResult<u32> {
        if !c.enabled {
            if (va as usize) < self.ram.len() {
                return Ok(va);
            }
            if access != Access::Fetch && device(va).is_some() {
                if va.wrapping_sub(PRAMIN) < INSTANCE_SIZE {
                    if let Some(base) = self.instance_window() {
                        return Ok(base + (va - PRAMIN));
                    }
                }
                return Ok(va);
            }
            return Err(match access {
                Access::Fetch => Fault::Execute(va),
                Access::Read => Fault::Read(va),
                _ => Fault::Write(va),
            });
        }
        let write = matches!(access, Access::Check | Access::Write);
        Walk {
            ram: self,
            va,
            bits: (u32::from(write) << 1) | (u32::from(c.user) << 2),
            wide: c.cr4 & 32 != 0,
            writable: true,
            user: true,
        }
        .lookup(c, access)
    }
    fn spans(
        &mut self,
        c: Paging,
        mut va: u32,
        mut len: usize,
        access: Access,
    ) -> GuestResult<Vec<(u32, usize)>> {
        let mut chunks = Vec::new();
        while len != 0 {
            let pa = self.translate(c, va, access)?;
            let n = len.min(PAGE - (pa as usize % PAGE));
            if device(pa).is_some() && (n != len || !chunks.is_empty()) {
                return Err(Fault::Mmio(pa));
            }
            chunks.push((pa, n));
            va = va.wrapping_add(n as u32);
            len -= n;
        }
        Ok(chunks)
    }
}
impl<D: Mmio> CpuBus<'_, D> {
    pub(super) fn paged_read(&self, c: Paging, va: u32, mut out: &mut [u8]) -> GuestResult<()> {
        let mut mem = self.memory.borrow_mut();
        for (pa, n) in mem.spans(c, va, out.len(), Access::Read)? {
            if let Some(d) = device(pa) {
                return self.devices.read_bytes(d, pa, out);
            }
            out[..n].copy_from_slice(&mem.ram[pa as usize..pa as usize + n]);
            out = &mut out[n..];
        }
        Ok(())
    }
    pub(super) fn paged_write(&mut self, c: Paging, va: u32, mut data: &[u8]) -> GuestResult<()> {
        let mem = self.memory.get_mut();
        // Probe all pages before dirtying a leaf or modifying the first byte.
        let chunks = mem.spans(c, va, data.len(), Access::Check)?;
        let mut address = va;
        for &(_, n) in &chunks {
            mem.translate(c, address, Access::Write)?;
            address = address.wrapping_add(n as u32);
        }
        for (pa, n) in chunks {
            if let Some(d) = device(pa) {
                return self.devices.write_bytes(d, pa, data);
            }
            mem.write_phys(pa, &data[..n])?;
            data = &data[n..];
        }
        Ok(())
    }
    pub(super) fn paged_validate(
        &self,
        c: Paging,
        va: u32,
        len: usize,
        access: Access,
    ) -> GuestResult<()> {
        self.memory
            .borrow_mut()
            .spans(c, va, len, access)
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Ports;
    impl Mmio for Ports {
        fn read(&mut self, d: Device, p: u32) -> GuestResult<u32> {
            assert_eq!((d, p), (Device::Ohci, 0xfed00004));
            Ok(91)
        }
        fn write(&mut self, _: Device, p: u32, _: u32) -> GuestResult<()> {
            Err(Fault::Mmio(p))
        }
    }
    const GUEST: Paging = Paging {
        enabled: true,
        cr3: 0x1000,
        cr4: 0,
        user: true,
        write_protect: true,
    };
    fn map(pairs: &[(u32, u32)]) -> XboxMemory {
        let mut mem = XboxMemory::new(RamSize::Retail);
        for &(p, v) in pairs {
            mem.write_word(KERNEL + p, v).unwrap();
        }
        mem
    }
    #[test]
    fn disabled_paging_bypasses_hle_aliases_and_cr3() {
        let mut mem = map(&[(0, 0x00ff3344)]);
        let mut ports = Ports;
        let mut bus = CpuBus::new(&mut mem, &mut ports);
        assert_eq!(bus.read32(0), Err(Fault::Read(0)));
        bus.set_paging(Some(Paging {
            enabled: false,
            ..GUEST
        }));
        assert_eq!(bus.fetch8(0), Ok(0x44));
        let before = bus.stamp(0).unwrap();
        bus.write32(0, 0xcc).unwrap();
        assert_ne!(bus.stamp(0).unwrap(), before);
        assert_eq!(bus.read32(0xfed00004), Ok(91));
        assert_eq!(bus.read32(KERNEL), Err(Fault::Read(KERNEL)));
        bus.set_paging(None);
        assert_eq!(bus.read32(KERNEL), Ok(0xcc));
    }
    #[test]
    fn split_store_preflights_protection_and_never_dirties_first_page_on_failure() {
        let mut m = map(&[
            (0x1000, 0x2007),
            (0x2000, 0x3007),
            (0x2004, 0x5005),
            (0x3ffc, 0xaaaaaaaa),
        ]);
        let mut port = Ports;
        let mut b = CpuBus::new(&mut m, &mut port);
        b.set_paging(Some(GUEST));
        assert_eq!(
            b.write32(0xffe, 0x12345678),
            Err(Fault::Page {
                address: 4096,
                code: 7
            })
        );
        assert_eq!(b.read32(0xffe), Ok(0xaaaa));
        assert_eq!(b.memory.borrow().read_word(KERNEL + 0x2000), Ok(0x3027));
        b.set_paging(Some(Paging {
            user: false,
            ..GUEST
        }));
        assert_eq!(
            b.write32(0xffe, 1),
            Err(Fault::Page {
                address: 4096,
                code: 3
            })
        );
        b.set_paging(Some(Paging {
            user: false,
            write_protect: false,
            ..GUEST
        }));
        let before = b.stamp(0).unwrap();
        b.write32(0xffe, 0x12345678).unwrap();
        assert_ne!(b.stamp(0).unwrap(), before);
        assert_eq!(b.read32(0xffe), Ok(0x12345678));
        assert_eq!(m.read_word(KERNEL + 0x2000), Ok(0x3067));
        assert_eq!(m.read_word(KERNEL + 0x2004), Ok(0x5065));
        assert_eq!(m.read_word(KERNEL + 0x3ffc), Ok(0x5678aaaa));
        assert_eq!(m.read_word(KERNEL + 0x5000), Ok(0x1234));
    }
    #[test]
    fn directory_permissions_reserved_bits_and_mmio_are_enforced() {
        let mut m = map(&[
            (0x1000, 0x2003),
            (0x2000, 0xfed00007),
            (0x1004, 0x83),
            (0x1008, 0x20087),
        ]);
        let mut port = Ports;
        let mut b = CpuBus::new(&mut m, &mut port);
        b.set_paging(Some(GUEST));
        assert_eq!(
            b.read32(4),
            Err(Fault::Page {
                address: 4,
                code: 5
            })
        );
        b.set_paging(Some(Paging {
            user: false,
            ..GUEST
        }));
        assert_eq!(b.read32(4), Ok(91));
        assert_eq!(
            b.fetch8(4),
            Err(Fault::Page {
                address: 4,
                code: 0
            })
        );
        assert_eq!(
            b.fetch8(0x400000),
            Err(Fault::Page {
                address: 0x400000,
                code: 9
            })
        );
        b.set_paging(Some(Paging { cr4: 16, ..GUEST }));
        assert_eq!(
            b.fetch8(0x800000),
            Err(Fault::Page {
                address: 0x800000,
                code: 13
            })
        );
    }
    #[test]
    fn pae_supports_four_kibibyte_and_large_pages_and_rejects_nx() {
        let mut m = map(&[
            (0x1038, 0x2001),
            (0x2000, 0x3007),
            (0x2008, 0x400087),
            (0x3008, 0x5007),
            (0x3010, 0x6007),
            (0x3014, 0x80000000),
        ]);
        let mut port = Ports;
        let mut b = CpuBus::new(&mut m, &mut port);
        b.set_paging(Some(Paging {
            cr3: 0x1020,
            cr4: 32,
            ..GUEST
        }));
        b.write32(0xc0001004, 0xabcdef12).unwrap();
        b.write32(0xc0212344, 0x12345678).unwrap();
        assert_eq!(
            b.fetch8(0xc0002000),
            Err(Fault::Page {
                address: 0xc0002000,
                code: 13
            })
        );
        assert_eq!(m.read_word(KERNEL + 0x5004), Ok(0xabcdef12));
        assert_eq!(m.read_word(KERNEL + 0x412344), Ok(0x12345678));
        assert_eq!(m.read_word(KERNEL + 0x1038), Ok(0x2001));
        assert_eq!(m.read_word(KERNEL + 0x2000), Ok(0x3027));
        assert_eq!(m.read_word(KERNEL + 0x2008), Ok(0x4000e7));
        assert_eq!(m.read_word(KERNEL + 0x3008), Ok(0x5067));
    }
}
