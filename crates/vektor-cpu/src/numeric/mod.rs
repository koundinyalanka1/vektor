//! Coppermine floating-point and packed execution. The current x87 backend
//! supports extended arithmetic and opt-in host f64. MMX shares its physical register file. No host SIMD required.
mod env;
mod extended;
mod fx;
mod mmx;
use extended::Extended;
mod sse;
mod wide;
mod x87;

use super::{Source, Width, X86Cpu};
use vektor_common::{Bus, Fault, GuestResult};

#[derive(Debug, Clone, Copy)]
pub(super) enum NumericOp {
    X87 {
        opcode: u8,
        modrm: u8,
        short: bool,
    },
    Mmx {
        opcode: u8,
        reg: u8,
        imm: u8,
        mode: super::AddressMode,
    },
    Emms,
    Sse {
        opcode: u8,
        reg: u8,
        scalar: bool,
        imm: u8,
    },
}

#[derive(Debug, Clone)]
pub struct NumericState {
    slots: [Extended; 8],
    valid: u8,
    top: u8,
    mmx: bool,
    control: u16,
    status: u16,
    last: env::Last,
    /// Lane zero is the least significant dword. Preserve bit patterns on moves.
    pub xmm: [[u32; 4]; 8],
    pub mxcsr: u32,
}
vektor_common::state_fields!(
    NumericState {
        slots,
        valid,
        top,
        mmx,
        control,
        status,
        xmm,
        mxcsr,
        last
    },
    |s| s.top < 8 && s.mxcsr & !0xffbf == 0
);

impl Default for NumericState {
    fn default() -> Self {
        Self {
            slots: [Extended::default(); 8],
            valid: 0,
            top: 0,
            mmx: false,
            control: 0x037f,
            status: 0,
            last: env::Last::default(),
            xmm: [[0; 4]; 8],
            mxcsr: 0x1f80,
        }
    }
}
impl NumericState {
    pub(super) fn pending(&self) -> bool {
        self.status & !self.control & 63 != 0
    }
    pub fn status_word(&self) -> u16 {
        self.status | ((self.top as u16) << 11)
    }
    pub fn st(&self, index: u8) -> Option<f64> {
        let slot = self.top.wrapping_add(index) & 7;
        (!self.mmx && index < 8 && self.valid & (1 << slot) != 0)
            .then(|| self.slots[slot as usize].to_f64())
    }
}
fn read<const N: usize>(bus: &impl Bus, va: u32) -> GuestResult<[u8; N]> {
    let mut bytes = [0; N];
    bus.read_bytes(va, &mut bytes)?;
    Ok(bytes)
}
fn rounded(x: f64, mode: u32) -> f64 {
    match mode & 3 {
        0 => x.round_ties_even(),
        1 => x.floor(),
        2 => x.ceil(),
        _ => x.trunc(),
    }
}

impl X86Cpu {
    fn invalid_numeric(&self, opcode: u8) -> Fault {
        Fault::Instruction {
            eip: self.eip,
            opcode,
        }
    }
    pub(super) fn execute_numeric(
        &mut self,
        op: NumericOp,
        rm: Source,
        bus: &mut impl Bus,
        fast: bool,
    ) -> GuestResult<()> {
        self.numeric_access(op)?;
        // MOVSS memory operands have no arithmetic exceptions. The access
        // gate above still checks CR0 and CR4 before touching guest memory.
        if let (
            NumericOp::Sse {
                opcode: opcode @ (0x10 | 0x11),
                reg,
                scalar: true,
                ..
            },
            Source::Mem(addr),
        ) = (op, rm)
        {
            let va = addr.access(self, 4, opcode == 0x11)?;
            let lane = &mut self.numeric.xmm[reg as usize];
            if opcode == 0x11 {
                return bus.write_bytes(va, &lane[0].to_le_bytes());
            }
            *lane = [u32::from_le_bytes(read(bus, va)?), 0, 0, 0];
            return Ok(());
        }
        if self.numeric.pending() {
            match op {
                NumericOp::X87 { opcode, modrm, .. } => {
                    let no_wait = if modrm >= 192 {
                        matches!((opcode, modrm), (0xdb, 0xe0..=0xe4) | (0xdf, 0xe0))
                    } else {
                        matches!(opcode, 0xd9 | 0xdd) && (modrm >> 3) & 7 >= 6
                    };
                    if !no_wait {
                        return Err(Fault::FloatingPoint);
                    }
                }
                NumericOp::Mmx { .. } | NumericOp::Emms => return Err(Fault::FloatingPoint),
                _ => {}
            }
        }
        match op {
            NumericOp::X87 {
                opcode,
                modrm,
                short,
            } => {
                let ext = (modrm >> 3) & 7;
                let data = match rm {
                    Source::Mem(address) => {
                        Some((address.offset(self), self.selector(address.mode.segment)))
                    }
                    _ => None,
                };
                // Latch an unmasked exception on the generating operation.
                // The next waiting operation takes #MF at its own EIP.
                match self.x87(opcode, ext, rm, bus, fast, short) {
                    Ok(()) | Err(Fault::FloatingPoint) => {}
                    Err(e) => return Err(e),
                }
                let control = match data {
                    Some(_) => matches!(opcode, 0xd9 | 0xdd) && ext >= 4,
                    None => matches!((opcode, modrm), (0xdb, 0xe0..=0xe4) | (0xdf, 0xe0)),
                };
                if !control {
                    let cs = self.selector(1);
                    let last = &mut self.numeric.last;
                    last.ip = self.eip;
                    last.cs = cs;
                    last.op = ((u16::from(opcode) & 7) << 8) | u16::from(modrm);
                    if let Some((addr, ds)) = data {
                        last.dp = addr;
                        last.ds = ds;
                    }
                }
                Ok(())
            }
            NumericOp::Mmx {
                opcode,
                reg,
                imm,
                mode,
            } => self.mmx(opcode, reg as usize, rm, imm, mode, bus),
            NumericOp::Emms => {
                self.numeric.valid = 0;
                self.numeric.mmx = false;
                Ok(())
            }
            NumericOp::Sse {
                opcode,
                reg,
                scalar,
                imm,
            } => self.sse(opcode, reg as usize, rm, scalar, imm, bus),
        }
    }
}
