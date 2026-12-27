//! Secondary NV2A configuration ports. PFIFO's active DMA registers and
//! Kelvin methods live in their own engines. Keep independent PFB, PGRAPH
//! and RDI copies of tile descriptors, as the guest programs all three.
use std::{cell::Cell, collections::BTreeMap};
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};

const INDEX: u32 = 0xfd40_0750;
const DATA: u32 = INDEX + 4;
const MASK: u32 = 0x01ff_1ffc;
const REG_LIMIT: usize = 256;
const RDI_LIMIT: usize = 16384;
const FIFO: u32 = 0xfd40_0720;

fn config(addr: u32) -> bool {
    addr & 3 == 0
        && matches!(addr,
        // PFIFO arbitration, RAMFC, runout, cache pointers and semaphores.
        0xfd00_2040|0xfd00_2044|0xfd00_204c|0xfd00_2080|0xfd00_2214|
        0xfd00_2410|0xfd00_2420|0xfd00_2500|0xfd00_2508|0xfd00_250c|
        0xfd00_3000|0xfd00_3050|0xfd00_3058|0xfd00_3210|0xfd00_3230|
        0xfd00_3254|0xfd00_3258|0xfd00_3260..=0xfd00_3270|0xfd00_3280|
        // PVIDEO scalers and overlay color controls.
        0xfd00_8088|0xfd00_808c|0xfd00_8910..=0xfd00_8944|
        // PFB NVM, tiles, compression and write-combine control.
        0xfd10_0214|0xfd10_0240..=0xfd10_02bc|0xfd10_0300..=0xfd10_037c|
        0xfd10_0410|
        // PGRAPH context, traps, debug, tiles and compression.
        0xfd40_0080..=0xfd40_009c|0xfd40_0108|0xfd40_0144..=0xfd40_0158|
        0xfd40_0704..=0xfd40_070c|0xfd40_071c|FIFO|0xfd40_0764|
        0xfd40_0780..=0xfd40_0788|0xfd40_0880|0xfd40_0900..=0xfd40_09fc|
        0xfd40_0b80..=0xfd40_0b88|0xfd40_186c|0xfd40_1a88|
        0xfd60_0804)
}

pub(super) struct Setup {
    regs: BTreeMap<u32, u32>,
    address: Cell<u32>,
    rdi: BTreeMap<u32, u32>,
    pub index: u8,
    pub crtc: [u8; 256],
    // Store guest-programmed defaults separately from draw-time Kelvin state.
    auxiliary: [u32; 2048],
    pub notify: [u32; 8],
}
impl Default for Setup {
    fn default() -> Self {
        Self {
            regs: BTreeMap::new(),
            address: Cell::new(0),
            rdi: BTreeMap::new(),
            index: 0,
            crtc: [0; 256],
            auxiliary: [0; 2048],
            notify: [0; 8],
        }
    }
}
impl Setup {
    pub fn handles(va: u32) -> bool {
        matches!(va, INDEX | DATA | 0xfd00_2400) || config(va)
    }
    pub fn trap(&mut self, channel: u32, m: crate::Method) -> GuestResult<()> {
        self.write(0xfd40_0108, 2)?; // DATA_ERROR for nonzero NOP
        self.write(0xfd40_014c, (self.read(0xfd40_014c) & !255) | 0x97)?;
        self.write(
            0xfd40_0704,
            (channel << 20) | (u32::from(m.subchannel) << 16) | u32::from(m.offset),
        )?;
        self.write(0xfd40_0708, m.data)?;
        self.write(0xfd40_070c, 0)
    }
    pub fn fifo_enabled(&self) -> bool {
        self.regs.get(&FIFO).is_none_or(|x| x & 1 != 0)
    }
    fn increment(&mut self, offset: usize) {
        let slot = offset / 4;
        let modulo = self.auxiliary[0x128 / 4].max(1);
        self.auxiliary[slot] = self.auxiliary[slot].wrapping_add(1) % modulo;
    }
    /// Methods that control secondary state. Refuse enables for stages
    /// that the rasterizer cannot execute, even if setup writes are valid.
    pub fn kelvin(
        &mut self,
        m: crate::Method,
        dma: &crate::dma::Dma,
        mem: &mut vektor_mem::XboxMemory,
    ) -> GuestResult<bool> {
        let value = m.data;
        match m.offset {
            0x120 | 0x124 | 0x128 if value <= 7 => {}
            0x12c => self.increment(0x124),
            0x190 | 0x1a4 | 0x1a8 => {
                if value != 0 {
                    dma.context(mem, value)?;
                }
            }
            0x1d6c if value & 3 == 0 => {}
            0x1d70 => {
                let region = dma.context(mem, self.auxiliary[0x1a4 / 4])?;
                let address = region.address(self.auxiliary[0x1d6c / 4], 4, mem.ram().len())?;
                mem.write_phys(address, &value.to_le_bytes())?;
            }
            // Disabling fog, smoothing, skinning, polygon offset,
            // automatic texture coordinates and extra texture stages.
            0x2a4
            | 0x2b4
            | 0x310
            | 0x320
            | 0x324
            | 0x328
            | 0x330..=0x338
            | 0x3c0..=0x3fc
            | 0x1b4c
            | 0x1b8c
            | 0x1bcc
            | 0x1d80
                if value == 0 => {}
            0x37c if value == 0x1d01 => {}         // smooth
            0x380 if value == 8 => {}              // one pixel
            0x38c | 0x390 if value == 0x1b02 => {} // fill
            0x1d7c if value >> 16 & 1 != 0 => {}   // center sample enabled
            0x2a8
            | 0x2c0..=0x2fc
            | 0x384
            | 0x388
            | 0x394
            | 0x398
            | 0x840..=0x93c
            | 0x9d0..=0x9dc
            | 0x9f8
            | 0x9fc
            | 0xa50..=0xa5c
            | 0xae0..=0xaec
            | 0x16bc
            | 0x1b24
            | 0x1b64..=0x1b7c
            | 0x1ba4..=0x1bbc
            | 0x1be4..=0x1bfc
            | 0x1d78
            | 0x1d84
            | 0x1e68
            | 0x1e6c
            | 0x1e78 => {}
            _ => return Ok(false),
        }
        self.auxiliary[usize::from(m.offset) / 4] = value;
        Ok(true)
    }
    fn next(&self) -> u32 {
        let i = self.address.get();
        self.address.set((i + 4) & MASK);
        i
    }
    pub fn read(&self, va: u32) -> u32 {
        match va {
            INDEX => self.address.get(),
            DATA => self.rdi.get(&self.next()).copied().unwrap_or(0),
            FIFO => u32::from(self.fifo_enabled()),
            // Bounded synchronous pusher never spills to the runout area.
            0xfd00_2400 => 0x10,
            _ => self.regs.get(&va).copied().unwrap_or(0),
        }
    }
    pub fn write(&mut self, va: u32, v: u32) -> GuestResult<()> {
        match va {
            INDEX => self.address.set(v & MASK),
            DATA => {
                let i = self.address.get();
                if v == 0 {
                    self.rdi.remove(&i);
                } else if self.rdi.len() >= RDI_LIMIT && !self.rdi.contains_key(&i) {
                    return Err(Fault::Unsupported("PGRAPH RDI storage limit"));
                } else {
                    self.rdi.insert(i, v);
                }
                self.next();
            }
            0xfd40_071c if v & 2 != 0 => self.increment(0x120),
            0xfd00_2400 => return Err(Fault::Mmio(va)),
            _ => {
                let v = match va {
                    // Physical writes already publish to every consumer.
                    0xfd10_0410 => v & !0x10000,
                    0xfd00_2500 => v & 1,
                    0xfd40_0780 | 0xfd40_0784 => v & 0xffff,
                    0xfd40_0788 => v & 3,
                    FIFO => v & 1,
                    _ => v,
                };
                self.regs.insert(va, v);
            }
        }
        Ok(())
    }
}

impl Snapshot for Setup {
    fn encode(&self, out: &mut Vec<u8>) {
        self.auxiliary.encode(out);
        self.notify.encode(out);
        self.index.encode(out);
        self.crtc.encode(out);
        self.address.get().encode(out);
        for m in [&self.regs, &self.rdi] {
            (m.len() as u32).encode(out);
            for (k, v) in m {
                k.encode(out);
                v.encode(out);
            }
        }
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 32 {
            return Ok(Self::default());
        }
        let mut s = Self {
            auxiliary: d.read()?,
            notify: d.read()?,
            index: d.read()?,
            crtc: d.read()?,
            address: Cell::new(d.read()?),
            ..Default::default()
        };
        if s.address.get() & !MASK != 0 {
            return Err(StateError::Corrupt);
        }
        for _ in 0..d.count(REG_LIMIT)? {
            let k = d.read()?;
            if !config(k) || s.regs.insert(k, d.read()?).is_some() {
                return Err(StateError::Corrupt);
            }
        }
        for _ in 0..d.count(RDI_LIMIT)? {
            let k: u32 = d.read()?;
            if k & !MASK != 0 || s.rdi.insert(k, d.read()?).is_some() {
                return Err(StateError::Corrupt);
            }
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Nv2aState;

    #[test]
    fn indexed_registers_survive_restore_without_aliasing() {
        let mut gpu = Nv2aState::default();
        gpu.write_bytes(0xfd6013d4, &[31]).unwrap();
        gpu.write_bytes(0xfd6013d5, &[87]).unwrap();
        gpu.write_bytes(0xfd6013d4, &[82]).unwrap();
        gpu.write_bytes(0xfd6013d5, &[4]).unwrap();
        gpu.write(INDEX, 0xea1ffc).unwrap();
        gpu.write(DATA, 17).unwrap();
        gpu.write(DATA, 19).unwrap();
        gpu.write(0xfd100410, 0x10001).unwrap();
        gpu.write(0xfd100240, 0x2345).unwrap();
        gpu.write(0xfd400900, 0x1234).unwrap();
        gpu.write(INDEX, 0xea1ffc).unwrap();
        assert_eq!(gpu.read(DATA), Ok(17));
        let mut state = Vec::new();
        gpu.encode(&mut state);
        let mut gpu = Nv2aState::decode(&mut Decoder::new(&state)).unwrap();
        assert_eq!(gpu.read(INDEX), Ok(0xea0000));
        assert_eq!(gpu.read(DATA), Ok(19));
        let mut v = [0];
        gpu.read_bytes(0xfd6013d5, &mut v).unwrap();
        assert_eq!(v, [4]);
        gpu.write_bytes(0xfd6013d4, &[31]).unwrap();
        gpu.read_bytes(0xfd6013d5, &mut v).unwrap();
        assert_eq!(v, [87]);
        assert_eq!(gpu.read(0xfd100410), Ok(1));
        assert_eq!(gpu.read(0xfd100240), Ok(0x2345));
        assert_eq!(gpu.read(0xfd400900), Ok(0x1234));
        assert_eq!(gpu.read(0xfd400901), Err(Fault::Mmio(0xfd400901)));
    }
}
