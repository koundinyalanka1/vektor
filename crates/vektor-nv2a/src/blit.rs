//! PFIFO copy engines, isolated by PRAMIN instance. Method offsets follow
//! the NV03 memory-to-memory and NV04/NV10 surface and image-blit classes.
//! Both engines see the CPU's RAM, including page generations.
use super::{
    Method,
    dma::{Dma, Region},
};
use std::collections::BTreeMap;
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};
use vektor_mem::XboxMemory;

#[derive(Default)]
pub(super) struct Engines {
    bindings: [u16; 8],
    objects: BTreeMap<u16, Registers>,
}
#[derive(Default)]
struct Registers {
    class: u8,
    regions: [Option<Region>; 2],
    surface: Option<u16>,
    operation: u32,
    // Methods 0300..0328 have different meanings for each class.
    data: [u32; 11],
}
vektor_common::state_fields!(
    Registers {
        class,
        regions,
        surface,
        operation,
        data
    },
    |r| matches!(r.class, 0x39 | 0x42 | 0x62 | 0x5f | 0x9f)
);
impl Snapshot for Engines {
    fn encode(&self, out: &mut Vec<u8>) {
        self.bindings.encode(out);
        (self.objects.len() as u32).encode(out);
        for (k, r) in &self.objects {
            k.encode(out);
            r.encode(out);
        }
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 14 {
            return Ok(Self::default());
        }
        let bindings = d.read()?;
        let mut objects = BTreeMap::new();
        for _ in 0..d.count(65536)? {
            if objects.insert(d.read()?, d.read()?).is_some() {
                return Err(StateError::Corrupt);
            }
        }
        Ok(Self { bindings, objects })
    }
}
impl Engines {
    pub fn bind(&mut self, index: usize, instance: u16, class: u8) {
        self.bindings[index] = instance;
        if matches!(class, 0x39 | 0x42 | 0x62 | 0x5f | 0x9f)
            && self.objects.get(&instance).is_none_or(|r| r.class != class)
        {
            self.objects.insert(
                instance,
                Registers {
                    class,
                    ..Registers::default()
                },
            );
        }
    }
    pub fn method(
        &mut self,
        method: Method,
        dma: &Dma,
        mem: &mut XboxMemory,
        budget: &mut usize,
    ) -> GuestResult<()> {
        let Method {
            subchannel,
            offset,
            data,
        } = method;
        let id = self.bindings[subchannel as usize];
        let r = self
            .objects
            .get_mut(&id)
            .ok_or(Fault::InvalidPacket(data))?;
        let i = usize::from(offset.saturating_sub(0x300)) / 4;
        match (r.class, offset) {
            (_, 0x100) => {}
            (0x39 | 0x42 | 0x62, 0x184 | 0x188) => {
                r.regions[((offset - 0x184) / 4) as usize] = Some(dma.context(mem, data)?)
            }
            (0x42 | 0x62, 0x300..=0x30c) | (0x39, 0x30c..=0x324) | (0x5f | 0x9f, 0x300 | 0x304) => {
                r.data[i] = data
            }
            (0x39, 0x328) => {
                if data != 0 {
                    return Err(Fault::Unsupported("memory transfer notifier"));
                }
                let regs = &r.data;
                if regs[9] != 0x101 {
                    return Err(Fault::Unsupported("memory transfer stride format"));
                }
                let [src, dst] = r.regions;
                let plane = |n: usize, region: Option<Region>| -> GuestResult<Plane> {
                    Ok(Plane {
                        region: region.ok_or(Fault::InvalidPacket(data))?,
                        offset: i64::from(regs[3 + n]),
                        pitch: i64::from(regs[5 + n] as i32),
                    })
                };
                transfer(
                    [plane(0, src)?, plane(1, dst)?],
                    regs[7],
                    regs[8],
                    mem,
                    budget,
                )?;
            }
            (0x5f | 0x9f, 0x19c) => r.surface = Some(dma.copy_instance(mem, data)?),
            (0x5f | 0x9f, 0x2fc) => r.operation = data,
            (0x5f | 0x9f, 0x308) => {
                if r.operation != 3 {
                    return Err(Fault::Unsupported("image blit operation"));
                }
                let [x, y] = [r.data[0], r.data[1]];
                let index = r.surface.ok_or(Fault::InvalidPacket(data))?;
                let surface = self
                    .objects
                    .get(&index)
                    .filter(|s| matches!(s.class, 0x42 | 0x62))
                    .ok_or(Fault::InvalidPacket(index.into()))?;
                let format = surface.data[0];
                if !matches!((format >> 8) & 255, 0 | 1) {
                    return Err(Fault::Unsupported("nonlinear blit surface"));
                }
                let size = match format & 255 {
                    1 => 1,
                    2..=5 => 2,
                    6..=11 => 4,
                    _ => return Err(Fault::Unsupported("blit pixel format")),
                };
                let width = (data & 65535) * size;
                let plane = |n: usize, pos: u32| -> GuestResult<Plane> {
                    let x = (pos & 65535) * size;
                    let pitch = (surface.data[1] >> (n * 16)) & 65535;
                    if x + width > pitch {
                        return Err(Fault::InvalidPacket(data));
                    }
                    let offset = i64::from(surface.data[n + 2])
                        + i64::from(pos >> 16) * i64::from(pitch)
                        + i64::from(x);
                    Ok(Plane {
                        region: surface.regions[n].ok_or(Fault::InvalidPacket(data))?,
                        offset,
                        pitch: i64::from(pitch),
                    })
                };
                transfer([plane(0, x)?, plane(1, y)?], width, data >> 16, mem, budget)?;
            }
            _ => return Err(Fault::Unsupported("unimplemented copy method")),
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
struct Plane {
    region: Region,
    offset: i64,
    pitch: i64,
}
impl Plane {
    fn row(self, y: u32, n: usize, len: usize) -> GuestResult<u32> {
        let address = self.offset + i64::from(y) * self.pitch;
        let offset = u32::try_from(address).map_err(|_| Fault::InvalidPacket(address as u32))?;
        self.region.address(offset, n, len)
    }
}

fn transfer(
    planes: [Plane; 2],
    width: u32,
    height: u32,
    mem: &mut XboxMemory,
    budget: &mut usize,
) -> GuestResult<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    let pixels = width
        .div_ceil(4)
        .checked_mul(height)
        .filter(|&v| height <= 65536 && v as usize <= *budget)
        .ok_or(Fault::Unsupported("copy frame limit"))?;
    let len = mem.ram().len();
    let n = width as usize;
    let total = n
        .checked_mul(height as usize)
        .filter(|&size| size <= len)
        .ok_or(Fault::InvalidPacket(width))?;
    // Constant signed pitch makes every intermediate start lie between
    // these two endpoints. Validate both planes before any allocation/write.
    for plane in planes {
        plane.row(0, n, len)?;
        plane.row(height - 1, n, len)?;
    }
    *budget -= pixels as usize;
    let [src, dst] = planes;
    let mut rows = Vec::with_capacity(total);
    for y in 0..height {
        let start = src.row(y, n, len)? as usize;
        rows.extend_from_slice(&mem.ram()[start..start + n]);
    }
    for (y, row) in rows.chunks_exact(n).enumerate() {
        mem.write_phys(dst.row(y as u32, n, len)?, row)?;
    }
    Ok(())
}
