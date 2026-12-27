//! NV_USER_DAC byte ports. Direct-color scanout looks up each channel
//! independently. A write or read advances the index after the blue byte.
use super::Nv2aState;
use std::cell::Cell;
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};

const MASK: u32 = 0xfd6813c6;
const READ: u32 = MASK + 1;
const WRITE: u32 = MASK + 2;
const DATA: u32 = MASK + 3;

pub(super) struct Ramp {
    values: [u8; 768],
    write: u16,
    read: Cell<u16>,
    reading: bool,
    mask: u8,
    changed: u16,
}
impl Default for Ramp {
    fn default() -> Self {
        Self {
            values: std::array::from_fn(|i| (i / 3) as u8),
            write: 0,
            read: Cell::new(0),
            reading: false,
            mask: 255,
            changed: 0,
        }
    }
}
impl Snapshot for Ramp {
    fn encode(&self, out: &mut Vec<u8>) {
        self.values.encode(out);
        self.write.encode(out);
        self.read.get().encode(out);
        self.reading.encode(out);
        self.mask.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        if input.version() < 29 {
            return Ok(Self::default());
        }
        let values: [u8; 768] = input.read()?;
        let changed = values
            .iter()
            .enumerate()
            .filter(|(i, x)| **x != (*i / 3) as u8)
            .count() as u16;
        let write = input.read()?;
        let read = input.read()?;
        if write >= 768 || read >= 768 {
            return Err(StateError::Corrupt);
        }
        Ok(Self {
            values,
            write,
            read: Cell::new(read),
            reading: input.read()?,
            mask: input.read()?,
            changed,
        })
    }
}
impl Ramp {
    pub fn identity(&self) -> bool {
        self.changed == 0
    }
    pub fn apply(&self, pixels: &mut [u32]) {
        if self.identity() {
            return;
        }
        for pixel in pixels {
            let [b, g, r, _] = pixel.to_le_bytes();
            *pixel = u32::from_le_bytes([
                self.values[b as usize * 3 + 2],
                self.values[g as usize * 3 + 1],
                self.values[r as usize * 3],
                0,
            ]);
        }
    }
}
impl Nv2aState {
    pub fn write_bytes(&mut self, va: u32, data: &[u8]) -> GuestResult<()> {
        let &[value] = data else {
            return Err(Fault::Mmio(va));
        };
        let ramp = &mut self.ramp;
        match va {
            0xfd60_13d4 => self.setup.index = value,
            0xfd60_13d5 => self.setup.crtc[self.setup.index as usize] = value,
            MASK => ramp.mask = value,
            READ => {
                ramp.read.set(u16::from(value) * 3);
                ramp.reading = true;
            }
            WRITE => {
                ramp.write = u16::from(value) * 3;
                ramp.reading = false;
            }
            DATA => {
                let i = ramp.write as usize;
                let original = (i / 3) as u8;
                ramp.changed -= u16::from(ramp.values[i] != original);
                ramp.values[i] = value;
                ramp.changed += u16::from(value != original);
                ramp.write = (ramp.write + 1) % 768;
            }
            _ => return Err(Fault::Mmio(va)),
        }
        Ok(())
    }
    pub fn read_bytes(&self, va: u32, out: &mut [u8]) -> GuestResult<()> {
        let [value] = out else {
            return Err(Fault::Mmio(va));
        };
        let ramp = &self.ramp;
        *value = match va {
            0xfd00_2080 | 0xfd00_2500 | 0xfd00_3220 | 0xfd00_8100 | 0xfd00_3214 | 0xfd00_2400
            | 0xfd40_0700 => self.read(va)? as u8,
            0xfd60_13d4 => self.setup.index,
            0xfd60_13d5 => self.setup.crtc[self.setup.index as usize],
            MASK => ramp.mask,
            READ => {
                if ramp.reading {
                    3
                } else {
                    0
                }
            }
            WRITE => (ramp.write / 3) as u8,
            DATA => {
                let i = ramp.read.get();
                ramp.read.set((i + 1) % 768);
                ramp.values[i as usize]
            }
            _ => return Err(Fault::Mmio(va)),
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;
    use vektor_mem::XboxMemory;
    fn read(g: &Nv2aState, p: u32) -> u8 {
        let mut x = [0];
        g.read_bytes(p, &mut x).unwrap();
        x[0]
    }
    #[test]
    fn palette_wrap_and_mid_entry_checkpoint() {
        let mut g = Nv2aState::default();
        g.write_bytes(WRITE, &[255]).unwrap();
        g.write_bytes(DATA, &[9]).unwrap();
        g.write_bytes(READ, &[255]).unwrap();
        assert_eq!(read(&g, DATA), 9);
        assert_eq!(read(&g, READ), 3);
        let mut bytes = vec![];
        g.encode(&mut bytes);
        let mut g = Nv2aState::decode(&mut Decoder::new(&bytes)).unwrap();
        for x in [8, 7, 6] {
            g.write_bytes(DATA, &[x]).unwrap();
        }
        assert_eq!(read(&g, WRITE), 0);
        assert_eq!([read(&g, DATA), read(&g, DATA), read(&g, DATA)], [8, 7, 6]);
        assert_eq!(g.write_bytes(WRITE, &[3, 4]), Err(Fault::Mmio(WRITE)));
        let mut bytes = vec![];
        g.ramp.encode(&mut bytes);
        bytes[768..770].copy_from_slice(&768u16.to_le_bytes());
        assert!(matches!(
            Ramp::decode(&mut Decoder::new(&bytes)),
            Err(StateError::Corrupt)
        ));
    }
    #[test]
    fn independent_channels_correct_scanout_without_touching_video_memory() {
        let mut g = Nv2aState::default();
        let mut m = XboxMemory::new(RamSize::Retail);
        m.write_phys(0, &[1, 2, 3, 4]).unwrap();
        g.configure(crate::LIN_X8R8G8B8, 2560, 0).unwrap();
        let mut pixels = vec![0; 640 * 480];
        g.write_bytes(WRITE, &[1]).unwrap();
        for n in 10..19 {
            g.write_bytes(DATA, &[n]).unwrap();
        }
        g.scanout(&m, &mut pixels).unwrap();
        assert_eq!((pixels[0], pixels[1]), (0x100e0c, 0));
        assert_eq!(&m.ram()[..4], &[1, 2, 3, 4]);
        g.write_bytes(WRITE, &[1]).unwrap();
        for n in 1..=3 {
            for _ in 0..3 {
                g.write_bytes(DATA, &[n]).unwrap();
            }
        }
        assert!(g.ramp.identity());
        g.scanout(&m, &mut pixels).unwrap();
        assert_eq!(pixels[0], 0x030201);
    }
}
