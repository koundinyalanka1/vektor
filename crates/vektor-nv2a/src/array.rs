//! Bounded Kelvin array fetch for DRAW_ARRAYS, ARRAY_ELEMENT and INLINE_ARRAY.
//! A guest address or stride is never used to index RAM before DMA validation.
use super::dma::Region;
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

#[derive(Default)]
pub(super) struct Arrays {
    pub regions: [Option<Region>; 2],
    pub offsets: [u32; 16],
    pub formats: [u32; 16],
    inline: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Attributes {
    pub position: [f32; 4],
    pub diffuse: Option<[u8; 4]>,
    pub texcoord: Option<[f32; 4]>,
}

#[derive(Clone, Copy)]
struct Format {
    kind: u32,
    size: usize,
    step: u32,
}
impl Format {
    fn decode(word: u32) -> GuestResult<Self> {
        let count = ((word >> 4) & 15) as usize;
        let kind = word & 15;
        if count > 4 {
            return Err(Fault::Unsupported("vertex component count"));
        }
        let size = match kind {
            _ if count == 0 => 0,
            0 | 4 if count == 4 => 4,
            1 | 5 => count * 2,
            2 => count * 4,
            6 if count == 1 || count == 3 => 4,
            _ => return Err(Fault::Unsupported("vertex array type")),
        };
        Ok(Self {
            kind,
            size,
            step: word >> 8,
        })
    }
    fn unpack(self, bytes: &[u8]) -> [f32; 4] {
        let mut out = [0., 0., 0., 1.];
        match self.kind {
            0 | 4 => {
                let bytes: [u8; 4] = bytes.try_into().unwrap();
                out = bytes.map(|v| f32::from(v) / 255.);
                if self.kind == 0 {
                    out.swap(0, 2);
                }
            }
            1 | 5 => {
                for (n, word) in bytes.chunks_exact(2).enumerate() {
                    let signed = i16::from_le_bytes(word.try_into().unwrap());
                    out[n] = if self.kind == 1 {
                        (f32::from(signed) / 32767.).max(-1.)
                    } else {
                        f32::from(signed)
                    };
                }
            }
            6 => {
                let word = i32::from_le_bytes(bytes.try_into().unwrap());
                let signed = [word << 21 >> 21, word << 10 >> 21, word >> 22];
                for i in 0..3 {
                    out[i] = (signed[i] as f32 / if i == 2 { 511. } else { 1023. }).max(-1.);
                }
            }
            _ => {
                for (n, word) in bytes.chunks_exact(4).enumerate() {
                    out[n] = f32::from_le_bytes(word.try_into().unwrap());
                }
            }
        }
        out
    }
}
impl Attributes {
    fn set(&mut self, n: usize, value: [f32; 4]) -> GuestResult<()> {
        match n {
            0 => self.position = value,
            3 => {
                let [r, g, b, a] = value.map(|v| (v.clamp(0., 1.) * 255.).round() as u8);
                self.diffuse = Some([b, g, r, a]);
            }
            9 => self.texcoord = Some(value),
            _ => return Err(Fault::Unsupported("unhandled vertex array attribute")),
        }
        Ok(())
    }
}

vektor_common::state_fields!(
    Arrays {
        regions,
        offsets,
        formats,
        inline
    },
    |a| {
        if a.inline.is_empty() {
            true
        } else {
            let bytes = a.formats.iter().try_fold(0, |len, &word| {
                let f = Format::decode(word).ok()?;
                (f.size % 4 == 0).then_some(len + f.size)
            });
            a.check_position().is_ok()
                && a.inline.len() % 4 == 0
                && bytes.is_some_and(|n| n > a.inline.len())
        }
    }
);

impl Arrays {
    pub fn partial(&self) -> bool {
        !self.inline.is_empty()
    }
    fn check_position(&self) -> GuestResult<()> {
        if self.formats[0] & 0xf0 == 0 {
            return Err(Fault::Unsupported("missing position array"));
        }
        Ok(())
    }
    pub fn fetch(&self, index: u32, mem: &XboxMemory) -> GuestResult<Attributes> {
        self.check_position()?;
        let mut attributes = Attributes::default();
        for (n, &word) in self.formats.iter().enumerate() {
            let format = Format::decode(word)?;
            if format.size == 0 {
                continue;
            }
            let offset = self.offsets[n];
            let region =
                self.regions[(offset >> 31) as usize].ok_or(Fault::InvalidPacket(offset))?;
            let relative = index
                .checked_mul(format.step)
                .and_then(|delta| (offset & 0x7fff_ffff).checked_add(delta))
                .ok_or(Fault::InvalidPacket(index))?;
            let base = region.address(relative, format.size, mem.ram().len())? as usize;
            let bytes = &mem.ram()[base..base + format.size];
            attributes.set(n, format.unpack(bytes))?;
        }
        Ok(attributes)
    }
    pub fn append(&mut self, word: u32) -> GuestResult<Option<Attributes>> {
        self.check_position()?;
        let mut size = 0;
        for &word in &self.formats {
            let format = Format::decode(word)?;
            if format.size % 4 != 0 {
                return Err(Fault::Unsupported("unaligned inline attribute"));
            }
            size += format.size;
        }
        self.inline.extend_from_slice(&word.to_le_bytes());
        if self.inline.len() < size {
            return Ok(None);
        }
        let mut bytes = self.inline.as_slice();
        let mut attributes = Attributes::default();
        for (n, &word) in self.formats.iter().enumerate() {
            let format = Format::decode(word)?;
            if format.size == 0 {
                continue;
            }
            let (input, tail) = bytes.split_at(format.size);
            bytes = tail;
            attributes.set(n, format.unpack(input))?;
        }
        self.inline.clear();
        Ok(Some(attributes))
    }
}
