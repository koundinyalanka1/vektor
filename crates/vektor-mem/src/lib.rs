//! Guest address translation. Only this crate owns the physical RAM allocation.
#![forbid(unsafe_code)]
mod paging;
use paging::Access;
use vektor_common::{Bus, CodeStamp, Fault, GuestResult, Paging, RamSize};

pub const PAGE: usize = 4096;
pub const KERNEL: u32 = 0x8000_0000;
pub const PRAMIN: u32 = 0xfd70_0000;
pub const INSTANCE_SIZE: u32 = 128 * 1024;
const UNMAPPED: u32 = u32::MAX;
const PAGES: usize = 1 << 20;

#[derive(Clone, Copy)]
pub struct Permissions {
    pub write: bool,
    pub execute: bool,
}
pub const RW: Permissions = Permissions {
    write: true,
    execute: false,
};
pub const RO: Permissions = Permissions {
    write: false,
    execute: false,
};

pub struct XboxMemory {
    ram: Box<[u8]>,
    // Page-aligned byte offsets into ram, or UNMAPPED. No pointers escape via Bus.
    read_table: Box<[u32]>,
    write_table: Box<[u32]>,
    exec_table: Box<[u32]>,
    generations: Box<[u64]>,
    mapping: u64,
}
impl XboxMemory {
    pub fn new(size: RamSize) -> Self {
        let table = || vec![UNMAPPED; PAGES].into_boxed_slice();
        let mut mem = Self {
            ram: vec![0; size.bytes()].into_boxed_slice(),
            read_table: table(),
            write_table: table(),
            exec_table: table(),
            generations: vec![0; size.bytes() / PAGE].into_boxed_slice(),
            mapping: 0,
        };
        for i in 0..mem.generations.len() {
            let index = (KERNEL as usize / PAGE) + i;
            mem.read_table[index] = (i * PAGE) as u32;
            mem.write_table[index] = (i * PAGE) as u32;
        }
        mem
    }
    /// Sparse physical pages plus user alias permissions. The kernel alias
    /// is invariant. Mapping and page epochs restart with the empty CPU cache.
    pub fn save_pages(&self, out: &mut Vec<u8>) {
        for (i, page) in self.ram.chunks_exact(PAGE).enumerate() {
            let mut code = u8::from(self.read_table[i] != UNMAPPED)
                | (u8::from(self.write_table[i] != UNMAPPED) << 1)
                | (u8::from(self.exec_table[i] != UNMAPPED) << 2);
            if page.iter().any(|&x| x != 0) {
                code |= 128;
            }
            out.push(code);
            if code & 128 != 0 {
                out.extend_from_slice(page);
            }
        }
    }
    pub fn restore_pages(
        size: RamSize,
        input: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        use vektor_common::snapshot::StateError;
        let mut mem = Self::new(size);
        for i in 0..mem.generations.len() {
            let code = input.read::<u8>()?;
            if !matches!(code & 127, 0 | 1 | 3 | 5 | 7) || i == 0 && code & 127 != 0 {
                return Err(StateError::Corrupt);
            }
            if code & 1 != 0 {
                mem.map_user_page(
                    (i * PAGE) as u32,
                    Some(Permissions {
                        write: code & 2 != 0,
                        execute: code & 4 != 0,
                    }),
                    false,
                )
                .map_err(|_| StateError::Corrupt)?;
            }
            if code & 128 != 0 {
                mem.ram[i * PAGE..(i + 1) * PAGE].copy_from_slice(input.take(PAGE)?);
            }
        }
        Ok(mem)
    }

    /// Kernel guests using MmClaimGpuInstanceMemory reserve the last
    /// 128 KiB before stack placement. Bind PRAMIN to those same pages.
    pub fn map_instances(&mut self) -> GuestResult<()> {
        let base = self.ram.len() - INSTANCE_SIZE as usize;
        if self.read_table[base / PAGE..self.ram.len() / PAGE]
            .iter()
            .any(|&x| x != UNMAPPED)
        {
            return Err(Fault::Write(PRAMIN));
        }
        for off in (0..INSTANCE_SIZE as usize).step_by(PAGE) {
            let i = (PRAMIN as usize + off) / PAGE;
            self.read_table[i] = (base + off) as u32;
            self.write_table[i] = self.read_table[i];
        }
        self.mapping = self.mapping.wrapping_add(1);
        Ok(())
    }
    pub fn instance_window(&self) -> Option<u32> {
        lookup(&self.read_table, PRAMIN)
    }
    fn device_at(&self, addr: u32) -> Option<Device> {
        if addr.wrapping_sub(PRAMIN) < INSTANCE_SIZE && self.instance_window().is_some() {
            None
        } else {
            device(addr)
        }
    }

    pub fn ram(&self) -> &[u8] {
        &self.ram
    }
    /// For the Libretro system RAM descriptor. Access only between core calls.
    pub fn ram_ptr(&mut self) -> *mut u8 {
        self.ram.as_mut_ptr()
    }
    /// Replace an image on reset without moving the frontend's published RAM.
    pub fn reset_from(&mut self, mut other: Self) {
        self.ram.copy_from_slice(&other.ram);
        std::mem::swap(&mut self.ram, &mut other.ram);
        *self = other;
    }
    /// Union permissions for page-sharing XBE sections. Boot mappings are identity.
    pub fn map_image(&mut self, start: u32, size: u32, p: Permissions) -> GuestResult<()> {
        let end = start.checked_add(size).ok_or(Fault::Write(start))? as usize;
        if start < PAGE as u32 || end > self.ram.len() || size == 0 {
            return Err(Fault::Write(start));
        }
        for i in start as usize / PAGE..end.div_ceil(PAGE) {
            self.read_table[i] = (i * PAGE) as u32;
            if p.write {
                self.write_table[i] = self.read_table[i];
            }
            if p.execute {
                self.exec_table[i] = self.read_table[i];
            }
        }
        self.mapping = self.mapping.wrapping_add(1);
        Ok(())
    }
    /// Replace (rather than union) a dynamic identity mapping, leaving the
    /// kernel alias unchanged. This also invalidates cached execution rights.
    pub fn map_user_page(
        &mut self,
        va: u32,
        rights: Option<Permissions>,
        zero: bool,
    ) -> GuestResult<()> {
        let i = va as usize / PAGE;
        if i == 0 || i >= self.generations.len() || va as usize % PAGE != 0 {
            return Err(Fault::Write(va));
        }
        if zero {
            self.ram[i * PAGE..(i + 1) * PAGE].fill(0);
            self.generations[i] = self.generations[i].wrapping_add(1);
        }
        self.read_table[i] = if rights.is_some() { va } else { UNMAPPED };
        self.write_table[i] = if rights.is_some_and(|p| p.write) {
            va
        } else {
            UNMAPPED
        };
        self.exec_table[i] = if rights.is_some_and(|p| p.execute) {
            va
        } else {
            UNMAPPED
        };
        self.mapping = self.mapping.wrapping_add(1);
        Ok(())
    }
    /// NT protection for the current bootstrap mapping. A reservation that
    /// lacks a readable mapping requires the kernel's allocation metadata.
    pub fn protection(&self, va: u32) -> u32 {
        if lookup(&self.read_table, va).is_none() {
            return 0;
        }
        let write = lookup(&self.write_table, va).is_some();
        let exec = lookup(&self.exec_table, va).is_some();
        match (write, exec) {
            (true, true) => 0x40,
            (false, true) => 0x20,
            (true, false) => 4,
            (false, false) => 2,
        }
    }
    pub fn physical(&self, va: u32) -> GuestResult<u32> {
        lookup(&self.read_table, va).ok_or(Fault::Read(va))
    }
    /// Page versions covering a nonempty physical range. A renderer can
    /// reject a deferred submission if another device has written the target.
    pub fn physical_versions(&self, pa: u32, len: usize) -> Option<&[u64]> {
        let start = pa as usize;
        let end = start.checked_add(len)?;
        if end > self.ram().len() || len == 0 {
            return None;
        }
        self.generations.get(start / PAGE..end.div_ceil(PAGE))
    }
    pub fn write_phys(&mut self, pa: u32, data: &[u8]) -> GuestResult<()> {
        self.physical_bytes_mut(pa, data.len())?
            .copy_from_slice(data);
        Ok(())
    }
    /// A fixed-size CPU or GPU store. Check the complete word before writing
    /// and bump each touched page once, even for an unaligned Z or color word.
    #[inline]
    pub fn write_phys_u32(&mut self, pa: u32, value: u32) -> GuestResult<()> {
        let start = pa as usize;
        let word = self
            .ram
            .get_mut(start..)
            .and_then(|tail| tail.first_chunk_mut::<4>())
            .ok_or(Fault::Write(pa))?;
        *word = value.to_le_bytes();
        let first = start / PAGE;
        let last = (start + 3) / PAGE;
        self.generations[first] = self.generations[first].wrapping_add(1);
        if last != first {
            self.generations[last] = self.generations[last].wrapping_add(1);
        }
        Ok(())
    }
    /// Preflight a contiguous DMA write and invalidate every affected page once.
    /// The exclusive borrow prevents instruction fetches until the transfer ends.
    pub fn physical_bytes_mut(&mut self, pa: u32, len: usize) -> GuestResult<&mut [u8]> {
        let start = pa as usize;
        let end = start.checked_add(len).ok_or(Fault::Write(pa))?;
        let bytes = self.ram.get_mut(start..end).ok_or(Fault::Write(pa))?;
        if len != 0 {
            for generation in &mut self.generations[start / PAGE..end.div_ceil(PAGE)] {
                *generation = generation.wrapping_add(1);
            }
        }
        Ok(bytes)
    }
    /// Check every guest page before an HLE call can affect a host resource.
    pub fn validate(&self, va: u32, len: usize, write: bool) -> GuestResult<()> {
        if len == 0 {
            return Ok(());
        }
        let fault = if write { Fault::Write } else { Fault::Read };
        let last = va
            .checked_add(u32::try_from(len - 1).map_err(|_| fault(va))?)
            .ok_or(fault(va))?;
        let map = if write {
            &self.write_table
        } else {
            &self.read_table
        };
        for page in va as usize / PAGE..=last as usize / PAGE {
            if map[page] == UNMAPPED {
                return Err(fault(va.max((page * PAGE) as u32)));
            }
        }
        Ok(())
    }
    pub fn copy_from_guest(&self, mut va: u32, mut out: &mut [u8]) -> GuestResult<()> {
        if !out.is_empty() && out.len() <= PAGE - va as usize % PAGE {
            let start = self.physical(va)? as usize;
            out.copy_from_slice(&self.ram[start..start + out.len()]);
            return Ok(());
        }
        self.validate(va, out.len(), false)?;
        while !out.is_empty() {
            let pa = self.physical(va)? as usize;
            let n = out.len().min(PAGE - pa % PAGE);
            out[..n].copy_from_slice(&self.ram[pa..pa + n]);
            va = va.wrapping_add(n as u32);
            out = &mut out[n..];
        }
        Ok(())
    }
    pub fn copy_to_guest(&mut self, mut va: u32, mut data: &[u8]) -> GuestResult<()> {
        if !data.is_empty() && data.len() <= PAGE - va as usize % PAGE {
            let pa = lookup(&self.write_table, va).ok_or(Fault::Write(va))?;
            return self.write_phys(pa, data);
        }
        self.validate(va, data.len(), true)?;
        while !data.is_empty() {
            let pa = lookup(&self.write_table, va).ok_or(Fault::Write(va))?;
            let n = data.len().min(PAGE - pa as usize % PAGE);
            self.write_phys(pa, &data[..n])?;
            va = va.wrapping_add(n as u32);
            data = &data[n..];
        }
        Ok(())
    }
    pub fn read_word(&self, va: u32) -> GuestResult<u32> {
        let pa = self.physical(va)? as usize;
        if pa % PAGE <= PAGE - 4 {
            return Ok(u32::from_le_bytes(self.ram[pa..pa + 4].try_into().unwrap()));
        }
        let mut bytes = [0; 4];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = self.ram[self.physical(va.wrapping_add(i as u32))? as usize];
        }
        Ok(u32::from_le_bytes(bytes))
    }
    pub fn write_word(&mut self, va: u32, value: u32) -> GuestResult<()> {
        let pa = lookup(&self.write_table, va).ok_or(Fault::Write(va))?;
        if pa as usize % PAGE <= PAGE - 4 {
            return self.write_phys_u32(pa, value);
        }
        // Validate both fragments before committing either one.
        let bytes = value.to_le_bytes();
        let n = PAGE - pa as usize % PAGE;
        let next = va.wrapping_add(n as u32);
        let tail = lookup(&self.write_table, next).ok_or(Fault::Write(next))?;
        self.write_phys(pa, &bytes[..n])?;
        self.write_phys(tail, &bytes[n..])
    }
}
#[inline]
fn lookup(table: &[u32], va: u32) -> Option<u32> {
    let base = table[va as usize / PAGE];
    (base != UNMAPPED).then_some(base | (va & 0xfff))
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Device {
    Nv2a,
    Apu,
    Aci,
    Ohci,
}
fn device(va: u32) -> Option<Device> {
    match va {
        0xfd00_0000..=0xfdff_ffff => Some(Device::Nv2a),
        0xfe80_0000..=0xfe87_ffff => Some(Device::Apu),
        0xfec0_0000..=0xfec0_0fff => Some(Device::Aci),
        0xfed0_0000..=0xfed0_0fff => Some(Device::Ohci),
        _ => None,
    }
}
pub trait Mmio {
    fn io_read(&mut self, port: u16, _bytes: usize) -> GuestResult<u32> {
        Err(Fault::Port(port))
    }
    fn io_write(&mut self, port: u16, _bytes: usize, _value: u32) -> GuestResult<()> {
        Err(Fault::Port(port))
    }
    fn pending_irq(&self) -> Option<u8> {
        None
    }
    fn acknowledge_irq(&mut self) {}
    fn device_work(&self) -> bool {
        false
    }
    // ACI packs independent 8- and 16-bit registers into each dword. Device
    // writes must preserve untouched lanes, especially write-one-to-clear bits.
    fn read_bytes(&self, _device: Device, va: u32, _out: &mut [u8]) -> GuestResult<()> {
        Err(Fault::Mmio(va))
    }
    fn write_bytes(&mut self, _device: Device, va: u32, _data: &[u8]) -> GuestResult<()> {
        Err(Fault::Mmio(va))
    }
    fn read(&mut self, device: Device, va: u32) -> GuestResult<u32>;
    fn write(&mut self, device: Device, va: u32, value: u32) -> GuestResult<()>;
}
pub struct CpuBus<'a, D> {
    // Page walks on instruction fetches may set the descriptor accessed bit.
    memory: std::cell::RefCell<&'a mut XboxMemory>,
    devices: &'a mut D,
    paging: Option<Paging>,
}
impl<'a, D> CpuBus<'a, D> {
    pub fn new(memory: &'a mut XboxMemory, devices: &'a mut D) -> Self {
        Self {
            memory: std::cell::RefCell::new(memory),
            devices,
            paging: None,
        }
    }
}
impl<D: Mmio> Bus for CpuBus<'_, D> {
    fn set_paging(&mut self, paging: Option<Paging>) {
        self.paging = paging;
    }
    fn page_present(&self, va: u32) -> bool {
        device(va).is_some() || lookup(&self.memory.borrow().read_table, va).is_some()
    }
    fn io_read(&mut self, port: u16, bytes: usize) -> GuestResult<u32> {
        self.devices.io_read(port, bytes)
    }
    fn io_write(&mut self, port: u16, bytes: usize, value: u32) -> GuestResult<()> {
        self.devices.io_write(port, bytes, value)
    }
    fn pending_irq(&self) -> Option<u8> {
        self.devices.pending_irq()
    }
    fn acknowledge_irq(&mut self) {
        self.devices.acknowledge_irq()
    }
    fn device_work(&self) -> bool {
        self.devices.device_work()
    }
    fn fetch8(&self, va: u32) -> GuestResult<u8> {
        let mut mem = self.memory.borrow_mut();
        let pa = if let Some(c) = self.paging {
            mem.translate(c, va, Access::Fetch)?
        } else {
            lookup(&mem.exec_table, va).ok_or(Fault::Execute(va))?
        };
        Ok(mem.ram[pa as usize])
    }
    fn stamp(&self, va: u32) -> GuestResult<CodeStamp> {
        let mut mem = self.memory.borrow_mut();
        let pa = if let Some(c) = self.paging {
            mem.translate(c, va, Access::Fetch)?
        } else {
            lookup(&mem.exec_table, va).ok_or(Fault::Execute(va))?
        };
        let page = pa / PAGE as u32;
        Ok(CodeStamp {
            mapping: mem.mapping,
            page,
            generation: mem.generations[page as usize],
        })
    }
    fn read_system(&self, va: u32, out: &mut [u8]) -> GuestResult<()> {
        if let Some(c) = self.paging {
            return self.paged_read(Paging { user: false, ..c }, va, out);
        }
        self.memory.borrow().copy_from_guest(va, out)
    }
    fn read_bytes(&self, va: u32, out: &mut [u8]) -> GuestResult<()> {
        if let Some(c) = self.paging {
            return self.paged_read(c, va, out);
        }
        if let Some(d) = self.memory.borrow().device_at(va) {
            return self.devices.read_bytes(d, va, out);
        }
        self.memory.borrow().copy_from_guest(va, out)
    }
    fn write_bytes(&mut self, va: u32, data: &[u8]) -> GuestResult<()> {
        if let Some(c) = self.paging {
            return self.paged_write(c, va, data);
        }
        if let Some(d) = self.memory.borrow().device_at(va) {
            return self.devices.write_bytes(d, va, data);
        }
        self.memory.get_mut().copy_to_guest(va, data)
    }
    fn validate_read(&self, va: u32, len: usize) -> GuestResult<()> {
        if let Some(c) = self.paging {
            return self.paged_validate(c, va, len, paging::Access::Read);
        }
        if device(va).is_some() {
            return Ok(());
        }
        self.memory.borrow().validate(va, len, false)
    }
    fn validate_write(&self, va: u32, len: usize) -> GuestResult<()> {
        if let Some(c) = self.paging {
            return self.paged_validate(c, va, len, paging::Access::Check);
        }
        self.memory.borrow().validate(va, len, true)
    }
    fn read32(&mut self, va: u32) -> GuestResult<u32> {
        let addr = if let Some(c) = self.paging {
            if va & 4095 > 4092 {
                let mut bytes = [0; 4];
                self.paged_read(c, va, &mut bytes)?;
                return Ok(u32::from_le_bytes(bytes));
            }
            let pa = self.memory.get_mut().translate(c, va, Access::Read)?;
            if pa < KERNEL { pa | KERNEL } else { pa }
        } else {
            va
        };
        if let Some(d) = self.memory.get_mut().device_at(addr) {
            return self.devices.read(d, addr);
        }
        self.memory.get_mut().read_word(addr)
    }
    fn write32(&mut self, va: u32, value: u32) -> GuestResult<()> {
        let addr = if let Some(c) = self.paging {
            if va & 4095 > 4092 {
                return self.paged_write(c, va, &value.to_le_bytes());
            }
            let pa = self.memory.get_mut().translate(c, va, Access::Write)?;
            if pa < KERNEL { pa | KERNEL } else { pa }
        } else {
            va
        };
        if let Some(d) = self.memory.get_mut().device_at(addr) {
            return self.devices.write(d, addr, value);
        }
        self.memory.get_mut().write_word(addr, value)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Port;
    impl Mmio for Port {
        fn read(&mut self, d: Device, _: u32) -> GuestResult<u32> {
            assert_eq!(d, Device::Ohci);
            Ok(42)
        }
        fn write(&mut self, _: Device, va: u32, _: u32) -> GuestResult<()> {
            Err(Fault::Mmio(va))
        }
    }
    #[test]
    fn dma_invalidates_only_covered_pages_after_validation() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let before = mem.generations[..4].to_vec();
        assert!(mem.physical_bytes_mut(0xfff, usize::MAX).is_err());
        mem.physical_bytes_mut(1, 0).unwrap();
        assert_eq!(&mem.generations[..4], before);
        mem.physical_bytes_mut(0xfff, 0x1001).unwrap().fill(3);
        assert_eq!(
            &mem.generations[..4],
            &[before[0] + 1, before[1] + 1, before[2], before[3]]
        );
        assert_eq!(mem.ram()[0x1fff], 3);
    }
    #[test]
    fn word_stores_match_dma_at_every_page_offset_and_reject_partial_writes() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        // Mirror the reference writes two pages higher in the same arena.
        mem.generations[..4].fill(u64::MAX);
        for offset in 0..PAGE as u32 {
            let value = offset.wrapping_mul(0x9e37_79b9);
            mem.write_phys_u32(offset, value).unwrap();
            let reference = offset + 2 * PAGE as u32;
            mem.write_phys(reference, &value.to_le_bytes()).unwrap();
            assert_eq!(mem.generations[..2], mem.generations[2..4]);
        }
        assert_eq!(mem.ram()[..2 * PAGE], mem.ram()[2 * PAGE..4 * PAGE]);

        let end = mem.ram().len() as u32;
        mem.write_phys_u32(end - 4, 0x1234_5678).unwrap();
        let version = *mem.generations.last().unwrap();
        for pa in [end - 3, end - 2, end - 1, end, u32::MAX] {
            assert_eq!(mem.write_phys_u32(pa, 0), Err(Fault::Write(pa)));
        }
        assert_eq!(*mem.generations.last().unwrap(), version);
        assert_eq!(&mem.ram()[end as usize - 4..], &[0x78, 0x56, 0x34, 0x12]);
    }
    #[test]
    fn byte_copies_respect_page_boundaries_permissions_and_versions() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        mem.map_user_page(0x1000, Some(RW), false).unwrap();
        mem.map_user_page(0x2000, Some(RO), false).unwrap();
        mem.copy_from_guest(0, &mut []).unwrap();
        mem.copy_to_guest(0, &[]).unwrap();
        for len in [1, 2, 4, 8, 16, PAGE] {
            let start = 0x2000 - len as u32;
            let data = vec![len as u8; len];
            let version = mem.generations[1];
            mem.copy_to_guest(start, &data).unwrap();
            assert_eq!(mem.generations[1], version + 1);
            let mut read = vec![0; len];
            mem.copy_from_guest(KERNEL + start, &mut read).unwrap();
            assert_eq!(read, data);
            let denied = vec![0xaa; len + 1];
            assert_eq!(mem.copy_to_guest(start, &denied), Err(Fault::Write(0x2000)));
            assert_eq!(mem.generations[1], version + 1);
            assert_eq!(&mem.ram()[start as usize..0x2000], &data);
        }
        mem.map_user_page(0x2000, None, false).unwrap();
        let mut read = [0xab; 4];
        assert_eq!(
            mem.copy_from_guest(0x1ffd, &mut read),
            Err(Fault::Read(0x2000))
        );
        assert_eq!(read, [0xab; 4]);
    }
    #[test]
    fn mixed_protection_and_alias() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        mem.map_image(
            0x1000,
            4096,
            Permissions {
                write: true,
                execute: true,
            },
        )
        .unwrap();
        mem.map_image(0x2000, 4096, RO).unwrap();
        let mut port = Port;
        let mut b = CpuBus::new(&mut mem, &mut port);
        let stamp = b.stamp(0x1000).unwrap();
        b.write32(KERNEL + 0x1fff, 0x12345678).unwrap();
        assert_ne!(b.stamp(0x1000).unwrap(), stamp);
        assert_eq!(b.fetch8(0x1fff), Ok(0x78));
        assert!(b.write32(0x1fff, 42).is_err());
        assert_eq!(b.read32(0x1fff), Ok(0x12345678));
        assert!(b.fetch8(0x2000).is_err());
        assert!(b.read32(0).is_err());
        assert_eq!(b.read32(0xfed00000), Ok(42));
        assert_eq!(b.write32(0xfd000008, 0), Err(Fault::Mmio(0xfd000008)));
    }
}
