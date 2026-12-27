//! Xbox port I/O. PCI IDs, class codes and BAR placements follow the public
//! DVT4 register tables at https://xboxdevwiki.net/PCI. No host port access.
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateResult},
};
use vektor_mem::XboxMemory;

// Bus/device/function keys in mechanism #1 order. An absent device returns
// all ones, while unimplemented registers of a present device read as zero.
const KEYS: [u16; 13] = [0, 3, 8, 9, 16, 24, 32, 40, 48, 64, 72, 240, 256];
const IDS: [u16; 13] = [
    0x2a5, 0x2a6, 0x1b2, 0x1b4, 0x1c2, 0x1c2, 0x1c3, 0x1b0, 0x1b1, 0x1b8, 0x1bc, 0x1b7, 0x2a0,
];
const CLASS: [u32; 13] = [
    0x060000a1, 0x050000a1, 0x060100b2, 0x0c0500b1, 0x0c0310b1, 0x0c0310b1, 0x020000b1, 0x040100b1,
    0x040100b1, 0x060400b1, 0x01018ab1, 0x060400a1, 0x030000a1,
];
const IRQ: [u32; 13] = [
    0, 0, 0, 0x01030100, 0x01030101, 0x01030109, 0x14010104, 0x0c010105, 0x05020106, 0, 0x01030000,
    0, 0x01050103,
];
fn fixed(index: usize, reg: usize) -> u32 {
    match (index, reg) {
        (_, 0) => u32::from(IDS[index]) << 16 | 0x10de,
        (_, 8) => CLASS[index],
        (0..=3 | 8, 12) => 0x00800000,
        (9 | 11, 12) => 0x10000,
        (0, 16) => 0x40000008,
        // Northbridge FSB PLL. Multiply 16 2/3 MHz by eight.
        (1, 0x6c) => 0x01230801,
        (2, 16) => 0x8001,
        (3, 16) => 1,
        (3, 20) => 0xc001,
        (3, 24) => 0xc201,
        (4, 16) => 0xfed00000,
        (5, 16) => 0xfed08000,
        (6, 16) => 0xfef00000,
        (6, 20) => 0xe001,
        (7, 16) => 0xfe800000,
        (8, 16) => 0xd001,
        (8, 20) => 0xd201,
        (8, 24) => 0xfec00000,
        (10, 32) => 0xff61,
        (11, 24) => 0x00010100,
        (11, 32) => 0xfe70fd00,
        (12, 4) => 0x02b00000,
        (12, 0x34) => 0x60,
        (12, 0x44) => 0x00200002,
        (12, 0x48) => 0x1f000017,
        (12, 0x54) => 1,
        (12, 0x58) => 0x0023d6ce,
        (12, 0x5c) => 15,
        (12, 0x60) => 0x00024401,
        (12, 16) => 0xfd000000,
        (12, 20) => 0xf0000008,
        (12, 24) => 8,
        (_, 60) => IRQ[index],
        _ => 0,
    }
}

#[derive(Default)]
struct Pci {
    address: u32,
    command: [u16; 13],
    line: [u8; 13],
    latency: u8,
    agp: u32,
}
impl Snapshot for Pci {
    fn encode(&self, out: &mut Vec<u8>) {
        self.address.encode(out);
        self.command.encode(out);
        self.line.encode(out);
        self.latency.encode(out);
        self.agp.encode(out);
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        let mut pci = Self {
            address: d.read()?,
            command: d.read()?,
            line: d.read()?,
            ..Self::boot()
        };
        if d.version() >= 30 {
            pci.latency = d.read()?;
            pci.agp = d.read()?;
        }
        Ok(pci)
    }
}
impl Pci {
    fn boot() -> Self {
        Self {
            address: 0,
            command: [6, 0, 15, 1, 6, 6, 7, 6, 7, 0, 5, 7, 7],
            line: IRQ.map(|v| v as u8),
            latency: 0xf8,
            agp: 0x1f000114,
        }
    }
    fn read(&self, key: u16, reg: usize) -> u8 {
        let Ok(i) = KEYS.binary_search(&key) else {
            return 255;
        };
        match reg {
            4 | 5 => self.command[i].to_le_bytes()[reg - 4],
            13 if key == 256 => self.latency,
            0x4c..=0x4f if key == 256 => self.agp.to_le_bytes()[reg - 0x4c],
            60 => self.line[i],
            _ => fixed(i, reg & !3).to_le_bytes()[reg & 3],
        }
    }
    fn write(&mut self, key: u16, reg: usize, value: u8) {
        let Ok(i) = KEYS.binary_search(&key) else {
            return;
        };
        match reg {
            4 | 5 => {
                let mut b = self.command[i].to_le_bytes();
                b[reg - 4] = value;
                self.command[i] = u16::from_le_bytes(b) & 0x3ff;
            }
            13 if key == 256 => self.latency = value & 0xf8,
            0x4c..=0x4f if key == 256 => {
                let mut bytes = self.agp.to_le_bytes();
                bytes[reg - 0x4c] = value;
                self.agp = u32::from_le_bytes(bytes) & 0x1f000317;
            }
            60 => self.line[i] = value,
            _ => {}
        }
    }
    fn data(&self, port: u16) -> (u16, usize) {
        (
            (self.address >> 8) as u16,
            (self.address & 252) as usize + usize::from(port & 3),
        )
    }
}

// Cascaded 8259A priority and in-service masks. Devices assert level lines
// until their own status is acknowledged. IRQ2 carries the slave output.
#[derive(Clone, Copy)]
struct Pic {
    base: u8,
    mask: u8,
    service: u8,
    init: u8,
    isr: bool,
    auto: bool,
}
vektor_common::state_fields!(
    Pic {
        base,
        mask,
        service,
        init,
        isr,
        auto
    },
    |s| s.base & 7 == 0 && s.init <= 3
);
impl Pic {
    fn new(base: u8) -> Self {
        Self {
            base,
            mask: 255,
            service: 0,
            init: 0,
            isr: false,
            auto: false,
        }
    }
    fn pending(&self, lines: u8) -> Option<u8> {
        let bit = (lines & !self.mask).trailing_zeros();
        (self.init == 0 && bit < self.service.trailing_zeros()).then_some(bit as u8)
    }
    fn accept(&mut self, line: u8) {
        if !self.auto {
            self.service |= 1 << line
        }
    }
    fn write(&mut self, data: bool, v: u8) {
        if data {
            match self.init {
                1 => {
                    self.base = v & !7;
                    self.init = 2;
                }
                2 => self.init = 3,
                3 => {
                    self.auto = v & 2 != 0;
                    self.init = 0;
                }
                _ => self.mask = v,
            }
        } else if v & 16 != 0 {
            *self = Self::new(self.base);
            self.init = 1;
            self.mask = 0;
        } else if v & 8 != 0 {
            if v & 2 != 0 {
                self.isr = v & 1 != 0;
            }
        } else if v & 0x20 != 0 {
            if v & 0x40 != 0 {
                self.service &= !(1 << (v & 7))
            } else {
                self.service &= self.service.wrapping_sub(1)
            }
        }
    }
}

pub(super) struct Ports {
    pci: Pci,
    pic: [Pic; 2],
}
impl Default for Ports {
    fn default() -> Self {
        Self {
            pci: Pci::boot(),
            pic: [Pic::new(0x20), Pic::new(0x28)],
        }
    }
}
impl Snapshot for Ports {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pci.encode(out);
        self.pic.encode(out)
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 10 {
            return Ok(Self::default());
        }
        Ok(Self {
            pci: d.read()?,
            pic: d.read()?,
        })
    }
}
pub const GPU_START: u32 = 0xfd001800;
pub const GPU_END: u32 = GPU_START + 255;

impl Ports {
    pub fn gpu_read(&self, va: u32, out: &mut [u8]) -> GuestResult<()> {
        let reg = (va - GPU_START) as usize;
        if !matches!(out.len(), 1 | 2 | 4) || reg + out.len() > 256 {
            return Err(Fault::Mmio(va));
        }
        for (i, b) in out.iter_mut().enumerate() {
            *b = self.pci.read(256, reg + i);
        }
        Ok(())
    }
    pub fn gpu_write(&mut self, va: u32, bytes: &[u8]) -> GuestResult<()> {
        let reg = (va - GPU_START) as usize;
        if !matches!(bytes.len(), 1 | 2 | 4) || reg + bytes.len() > 256 {
            return Err(Fault::Mmio(va));
        }
        for (i, &b) in bytes.iter().enumerate() {
            self.pci.write(256, reg + i, b);
        }
        Ok(())
    }
    pub(super) fn hal(&mut self, mem: &mut XboxMemory, args: [u32; 6]) -> GuestResult<()> {
        let [bus, slot, reg, buffer, count, write] = args;
        if bus > 255 || slot > 255 || reg > 256 || count > 256 - reg {
            return Err(Fault::Unsupported("PCI config range"));
        }
        // PCI_SLOT_NUMBER packs DeviceNumber in bits 4:0, FunctionNumber in 7:5.
        let key = ((bus << 8) | ((slot & 31) << 3) | (slot >> 5)) as u16;
        let mut bytes = [0u8; 256];
        let data = &mut bytes[..count as usize];
        if write != 0 {
            mem.copy_from_guest(buffer, data)?;
            for (i, &value) in data.iter().enumerate() {
                self.pci.write(key, reg as usize + i, value)
            }
        } else {
            for (i, byte) in data.iter_mut().enumerate() {
                *byte = self.pci.read(key, reg as usize + i);
            }
            mem.copy_to_guest(buffer, data)?;
        }
        Ok(())
    }
    fn master(&self, lines: u16) -> u8 {
        lines as u8
            | if self.pic[1].pending((lines >> 8) as u8).is_some() {
                4
            } else {
                0
            }
    }
    fn pending(&self, lines: u16) -> Option<(usize, u8)> {
        let irq = self.pic[0].pending(self.master(lines))?;
        if irq == 2 {
            Some((1, self.pic[1].pending((lines >> 8) as u8)?))
        } else {
            Some((0, irq))
        }
    }
    pub(super) fn vector(&self, lines: u16) -> Option<u8> {
        let (i, irq) = self.pending(lines)?;
        Some(self.pic[i].base | irq)
    }
    pub(super) fn acknowledge(&mut self, lines: u16) {
        if let Some((i, irq)) = self.pending(lines) {
            if i == 1 {
                self.pic[0].accept(2);
            }
            self.pic[i].accept(irq);
        }
    }
    pub(super) fn read(&self, port: u16, n: usize, lines: u16) -> GuestResult<u32> {
        let mut bytes = [0; 4];
        match (port, n) {
            (0xcf8, 4) => return Ok(self.pci.address),
            (0xcfc..=0xcff, 1 | 2 | 4) if usize::from(port & 3) + n <= 4 => {
                let (key, addr) = self.pci.data(port);
                for (i, b) in bytes[..n].iter_mut().enumerate() {
                    *b = if self.pci.address >> 31 != 0 {
                        self.pci.read(key, addr + i)
                    } else {
                        255
                    };
                }
            }
            (0x20 | 0x21 | 0xa0 | 0xa1, 1) => {
                let pic = &self.pic[usize::from(port >> 7)];
                bytes[0] = if port & 1 != 0 {
                    pic.mask
                } else if pic.isr {
                    pic.service
                } else if port < 128 {
                    self.master(lines)
                } else {
                    (lines >> 8) as u8
                };
            }
            (0x80, 1) => bytes[0] = 255,
            _ => return Err(Fault::Port(port)),
        }
        Ok(u32::from_le_bytes(bytes))
    }
    pub(super) fn write(&mut self, port: u16, n: usize, value: u32) -> GuestResult<()> {
        match (port, n) {
            (0xcf8, 4) => self.pci.address = value & 0x80ff_fffc,
            (0xcfc..=0xcff, 1 | 2 | 4) if usize::from(port & 3) + n <= 4 => {
                if self.pci.address >> 31 != 0 {
                    let (key, addr) = self.pci.data(port);
                    for (i, &b) in value.to_le_bytes()[..n].iter().enumerate() {
                        self.pci.write(key, addr + i, b)
                    }
                }
            }
            (0x20 | 0x21 | 0xa0 | 0xa1, 1) => {
                self.pic[usize::from(port >> 7)].write(port & 1 != 0, value as u8)
            }
            (0x80, 1) => {}
            _ => return Err(Fault::Port(port)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remap_cascade_mask_priority_and_eoi() {
        let mut p = Ports::default();
        for (base, vector, chain) in [(0x20, 0x40, 4), (0xa0, 0x48, 2)] {
            p.write(base, 1, 0x11).unwrap();
            for data in [vector, chain, 1, 0] {
                p.write(base + 1, 1, data).unwrap();
            }
        }
        let lines = (1 << 3) | (1 << 9);
        assert_eq!(p.vector(lines), Some(0x49));
        p.acknowledge(lines);
        assert_eq!(p.vector(lines), None);
        assert_eq!(p.vector(lines | 2), Some(0x41));
        p.write(0xa0, 1, 0x61).unwrap();
        assert_eq!(p.vector(8), None);
        p.write(0x20, 1, 0x20).unwrap();
        assert_eq!(p.vector(8), Some(0x43));
    }
    #[test]
    fn gpu_config_aperture_and_x86_ports_share_command_and_agp_state() {
        let mut p = Ports::default();
        p.gpu_write(GPU_START + 4, &[3, 0]).unwrap();
        p.write(0xcf8, 4, 0x80010004).unwrap();
        assert_eq!(p.read(0xcfc, 4, 0), Ok(0x02b00003));
        p.write(0xcf8, 4, 0x8001004c).unwrap();
        p.write(0xcfc, 4, 0x04000201).unwrap();
        let mut data = vec![];
        p.encode(&mut data);
        let restored = Ports::decode(&mut Decoder::new(&data)).unwrap();
        let mut bytes = [0; 4];
        restored.gpu_read(GPU_START + 0x4c, &mut bytes).unwrap();
        assert_eq!(u32::from_le_bytes(bytes), 0x04000201);
        assert!(p.gpu_write(GPU_END, &[0, 0]).is_err());
    }
    #[test]
    fn fsb_pll_exposes_retail_bus_ratio() {
        let mut p = Ports::default();
        p.write(0xcf8, 4, 0x8000036c).unwrap();
        assert_eq!(p.read(0xcfc, 4, 0), Ok(0x01230801));
    }
    #[test]
    fn disabled_config_and_unknown_function_float_high() {
        let mut p = Ports::default();
        assert_eq!(p.read(0xcfc, 4, 0), Ok(u32::MAX));
        p.write(0xcf8, 4, 0x8000f900).unwrap();
        assert_eq!(p.read(0xcfe, 2, 0), Ok(65535));
        assert_eq!(p.read(0xcff, 2, 0), Err(Fault::Port(0xcff)));
    }
}
