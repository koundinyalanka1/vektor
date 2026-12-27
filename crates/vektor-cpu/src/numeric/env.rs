//! Real and protected-mode x87 environment images. Tag bits name physical slots.
//! FSAVE register data, like FXSAVE, starts at logical ST(0).
use super::{Bus, Extended, GuestResult, NumericState};
use vektor_common::snapshot::{Decoder, Snapshot, StateError, StateResult};

#[derive(Default, Debug, Clone, Copy)]
pub(super) struct Last {
    pub ip: u32,
    pub cs: u16,
    pub op: u16,
    pub dp: u32,
    pub ds: u16,
}
impl Snapshot for Last {
    fn encode(&self, out: &mut Vec<u8>) {
        self.ip.encode(out);
        self.cs.encode(out);
        self.op.encode(out);
        self.dp.encode(out);
        self.ds.encode(out);
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 5 {
            return Ok(Self::default());
        }
        let last = Self {
            ip: d.read()?,
            cs: d.read()?,
            op: d.read()?,
            dp: d.read()?,
            ds: d.read()?,
        };
        if last.op > 0x7ff {
            return Err(StateError::Corrupt);
        }
        Ok(last)
    }
}

impl NumericState {
    pub(super) fn init_x87(&mut self) {
        self.control = 0x037f;
        self.status = 0;
        self.top = 0;
        self.valid = 0;
        self.mmx = false;
        self.last = Last::default();
    }
    fn tags(&self) -> u16 {
        let mut tags = 0;
        for (i, value) in self.slots.iter().enumerate() {
            let tag = if self.valid & (1 << i) == 0 {
                3
            } else if value.sign_exp & 0x7fff == 0 && value.significand == 0 {
                1
            } else if matches!(value.sign_exp & 0x7fff, 0 | 0x7fff) || value.significand >> 63 == 0
            {
                2
            } else {
                0
            };
            tags |= tag << (2 * i);
        }
        tags
    }

    pub(super) fn store_environment(
        &mut self,
        bus: &mut impl Bus,
        va: u32,
        short: bool,
        full: bool,
        paragraph: bool,
    ) -> GuestResult<()> {
        let mut buf = [0xff; 108];
        let last = self.last;
        let len = if short { 14 } else { 28 };
        let fields = [
            self.control,
            self.status_word(),
            self.tags(),
            last.ip as u16,
            last.cs,
            last.dp as u16,
            last.ds,
        ];
        for (pair, v) in buf.chunks_exact_mut(len / 7).zip(fields) {
            pair[..2].copy_from_slice(&v.to_le_bytes());
        }
        if paragraph {
            // Real/v86 environment images split linear addresses at bit
            // 16. The low eleven bits of the IP extension contain FOP.
            let ip = last.ip.wrapping_add(u32::from(last.cs) << 4);
            let dp = last.dp.wrapping_add(u32::from(last.ds) << 4);
            let width = len / 7;
            for (n, v) in [
                (3, ip & 65535),
                (4, ((ip >> 16) << 12) | u32::from(last.op)),
                (5, dp & 65535),
                (6, (dp >> 16) << 12),
            ] {
                buf[n * width..(n + 1) * width].copy_from_slice(&v.to_le_bytes()[..width]);
            }
        } else if !short {
            buf[12..16].copy_from_slice(&last.ip.to_le_bytes());
            buf[18..20].copy_from_slice(&last.op.to_le_bytes());
            buf[20..24].copy_from_slice(&last.dp.to_le_bytes());
        }
        if full {
            for (i, dst) in buf[len..].chunks_exact_mut(10).take(8).enumerate() {
                dst.copy_from_slice(&self.slots[(self.top as usize + i) & 7].bytes());
            }
        }
        bus.write_bytes(va, &buf[..len + if full { 80 } else { 0 }])?;
        if full {
            self.init_x87();
        } else {
            self.control |= 0x3f;
            self.status &= !0x8080;
        }
        Ok(())
    }
    pub(super) fn load_environment(
        &mut self,
        bus: &impl Bus,
        va: u32,
        short: bool,
        full: bool,
        paragraph: bool,
    ) -> GuestResult<()> {
        let mut buf = [0; 108];
        let len = if short { 14 } else { 28 };
        bus.read_bytes(va, &mut buf[..len + if full { 80 } else { 0 }])?;
        let word = |i: usize| u16::from_le_bytes([buf[i], buf[i + 1]]);
        let field = |n: usize| word(n * (len / 7));
        self.control = field(0);
        let status = field(1);
        self.top = ((status >> 11) & 7) as u8;
        self.status = status & !0x3800;
        self.valid = 0;
        for i in 0..8 {
            if field(2) >> (2 * i) & 3 != 3 {
                self.valid |= 1 << i;
            }
        }
        self.last = Last {
            ip: u32::from(field(3)),
            cs: field(4),
            dp: u32::from(field(5)),
            ds: field(6),
            op: 0,
        };
        if paragraph {
            let high = |n| {
                let v = if short {
                    u32::from(field(n))
                } else {
                    u32::from(field(n)) | (u32::from(word(n * 4 + 2)) << 16)
                };
                (v >> 12 & 0xffff) << 16
            };
            self.last.ip |= high(4);
            self.last.dp |= high(6);
            self.last.op = field(4) & 0x7ff;
            self.last.cs = 0;
            self.last.ds = 0;
        } else if !short {
            self.last.ip |= u32::from(word(14)) << 16;
            self.last.op = word(18) & 0x7ff;
            self.last.dp |= u32::from(word(22)) << 16;
        }
        if full {
            for (i, src) in buf[len..].chunks_exact(10).take(8).enumerate() {
                self.slots[(self.top as usize + i) & 7] =
                    Extended::from_bytes(src.try_into().unwrap());
            }
        }
        self.mmx = false;
        Ok(())
    }
}
