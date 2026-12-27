//! Value types at the boundaries between the guest, devices and frontend.
#![forbid(unsafe_code)]
pub mod snapshot;

/// Internal return address immediately past the Xbox kernel ordinal range.
pub const CALLBACK_RETURN: u32 = 0x8000_0177;
pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 480;
pub const FPS: u64 = 60;
pub const CPU_HZ: u64 = 733_000_000;
pub const GPU_HZ: u64 = 233_000_000;
pub const AUDIO_HZ: usize = 48_000;
pub const AUDIO_FRAMES: usize = AUDIO_HZ / FPS as usize;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RamSize {
    #[default]
    Retail,
    Debug,
}
impl RamSize {
    pub fn bytes(self) -> usize {
        (match self {
            Self::Retail => 64,
            Self::Debug => 128,
        }) * 1024
            * 1024
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    Read(u32),
    Write(u32),
    Execute(u32),
    Mmio(u32),
    Port(u16),
    Instruction { eip: u32, opcode: u8 },
    DeviceUnavailable,
    TripleFault { eip: u32 },
    FloatingPoint,
    Simd,
    Protection(u32),
    Segment { vector: u8, code: u32 },
    Page { address: u32, code: u32 },
    Divide { eip: u32 },
    Ordinal(u16),
    GuestException { code: u32, address: u32 },
    Display,
    InvalidPacket(u32),
    Unsupported(&'static str),
}
impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:x?}")
    }
}
impl std::error::Error for Fault {}
pub type GuestResult<T> = Result<T, Fault>;

/// Aliases must change stamps together. A remap must also change the stamp.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CodeStamp {
    pub mapping: u64,
    pub page: u32,
    pub generation: u64,
}

/// IA-32 translation state for a guest-installed page hierarchy.
#[derive(Clone, Copy, Debug)]
pub struct Paging {
    /// CR0.PG. When clear, linear addresses are physical, including page zero.
    pub enabled: bool,
    pub cr3: u32,
    pub cr4: u32,
    pub user: bool,
    pub write_protect: bool,
}
pub trait Bus {
    fn set_paging(&mut self, _config: Option<Paging>) {}
    /// Whether a failed access hit a mapped page. No device reads or other side effects.
    fn page_present(&self, _va: u32) -> bool {
        false
    }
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
    /// A device submission must retire before the next block can see RAM.
    fn device_work(&self) -> bool {
        false
    }
    fn fetch8(&self, va: u32) -> GuestResult<u8>;
    fn stamp(&self, va: u32) -> GuestResult<CodeStamp>;
    fn read_bytes(&self, va: u32, out: &mut [u8]) -> GuestResult<()>;
    /// Implicit descriptor and task-state reads use supervisor permissions.
    fn read_system(&self, va: u32, out: &mut [u8]) -> GuestResult<()> {
        self.read_bytes(va, out)
    }
    fn write_bytes(&mut self, va: u32, bytes: &[u8]) -> GuestResult<()>;
    /// Check page access ahead of an alignment fault without reading a device.
    fn validate_read(&self, va: u32, len: usize) -> GuestResult<()>;
    /// Check write permission without performing a read or touching MMIO.
    fn validate_write(&self, va: u32, len: usize) -> GuestResult<()>;
    fn masked_store(&mut self, base: u32, bytes: [u8; 8], mask: [u8; 8]) -> GuestResult<()> {
        let selected = (0..8).filter(|&i| mask[i] & 128 != 0);
        for i in selected.clone() {
            self.validate_write(base.wrapping_add(i as u32), 1)?;
        }
        for i in selected {
            self.write_bytes(base.wrapping_add(i as u32), &bytes[i..i + 1])?;
        }
        Ok(())
    }

    fn read32(&mut self, va: u32) -> GuestResult<u32>;
    fn write32(&mut self, va: u32, value: u32) -> GuestResult<()>;
}

/// Button bits follow RETRO_DEVICE_ID_JOYPAD_*. Axes are LX, LY, RX, RY.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Pad {
    pub buttons: u16,
    pub axes: [i16; 4],
    pub triggers: [u8; 2],
}
impl Pad {
    pub fn down(self, id: u8) -> bool {
        id < 16 && self.buttons & (1 << id) != 0
    }
    /// Original Xbox 20-byte interrupt IN report. XID Y is positive up.
    pub fn xid(self) -> [u8; 20] {
        let mut out = [0; 20];
        out[1] = 20;
        for (bit, id) in [4, 5, 6, 7, 3, 2, 14, 15].into_iter().enumerate() {
            out[2] |= (self.down(id) as u8) << bit;
        }
        for (i, id) in [8, 0, 9, 1, 10, 11].into_iter().enumerate() {
            out[4 + i] = if self.down(id) { 255 } else { 0 };
        }
        for i in 0..2 {
            out[10 + i] = if self.triggers[i] == 0 && self.down(12 + i as u8) {
                255
            } else {
                self.triggers[i]
            };
        }
        for (i, v) in self.axes.into_iter().enumerate() {
            let y = if i % 2 == 1 { v.saturating_neg() } else { v };
            out[12 + 2 * i..14 + 2 * i].copy_from_slice(&y.to_le_bytes());
        }
        out
    }
}

/// Preserve the fractional cycles instead of losing a tick every few frames.
#[derive(Default)]
pub struct Clock(u64);
impl snapshot::Snapshot for Clock {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
    }
    fn decode(input: &mut snapshot::Decoder<'_>) -> snapshot::StateResult<Self> {
        let remainder = input.read()?;
        if remainder >= FPS {
            return Err(snapshot::StateError::Corrupt);
        }
        Ok(Self(remainder))
    }
}
impl Clock {
    pub fn matches_frame(&self, n: u64, frequency: u64) -> bool {
        self.0 == (n % FPS) * (frequency % FPS) % FPS
    }

    pub fn frame(&mut self, frequency: u64) -> u64 {
        self.0 += frequency;
        let elapsed = self.0 / FPS;
        self.0 %= FPS;
        elapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn second_is_exact() {
        for hz in [CPU_HZ, GPU_HZ] {
            let mut c = Clock::default();
            assert_eq!((0..60).map(|_| c.frame(hz)).sum::<u64>(), hz);
        }
    }
    #[test]
    fn xid_direction_and_pressure() {
        let pad = Pad {
            buttons: (1 << 4) | (1 << 8) | (1 << 10) | (1 << 12),
            axes: [0, i16::MIN, 0, 0],
            triggers: [0, 42],
        };
        assert_eq!(
            pad.xid(),
            [
                0, 20, 1, 0, 255, 0, 0, 0, 255, 0, 255, 42, 0, 0, 255, 127, 0, 0, 0, 0
            ]
        );
    }
}
