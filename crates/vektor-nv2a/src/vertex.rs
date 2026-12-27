//! Decode NV2A vertex-program words to paired MAC and ILU operations. The
//! interpreter and shader emitter share this typed, host-independent form.
mod emit;
mod fixed;
use std::array::from_fn;
use vektor_common::snapshot::{Decoder, Snapshot, StateResult};
use vektor_common::{Fault, GuestResult};

pub type Vector = [f32; 4];
pub type Inputs = [Vector; 16];
pub type Constants = [Vector; 192];
const SLOTS: usize = 136;
const INVALID: Fault = Fault::Unsupported("invalid NV2A vertex program");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Register {
    Temp(usize),
    Input(usize),
    Constant(usize, bool),
}
#[derive(Clone, Copy, Debug)]
struct Source {
    reg: Register,
    lanes: [usize; 4],
    neg: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mac {
    Nop,
    Mov,
    Mul,
    Add,
    Mad,
    Dp3,
    Dph,
    Dp4,
    Dst,
    Min,
    Max,
    Slt,
    Sge,
    Arl,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ilu {
    Nop,
    Mov,
    Rcp,
    Rcc,
    Rsq,
    Exp,
    Log,
    Lit,
}
#[derive(Clone, Copy, Debug)]
struct Operation {
    mac: Mac,
    ilu: Ilu,
    abc: [Option<Source>; 3],
    temp: usize,
    mac_mask: u8,
    ilu_mask: u8,
    output: usize,
    out_mask: u8,
    from_ilu: bool,
}
impl Operation {
    fn decode([reserved, hi, mid, lo]: [u32; 4]) -> GuestResult<Self> {
        use Mac::*;
        let mac = match hi >> 21 & 15 {
            0 => Nop,
            1 => Mov,
            2 => Mul,
            3 => Add,
            4 => Mad,
            5 => Dp3,
            6 => Dph,
            7 => Dp4,
            8 => Dst,
            9 => Min,
            10 => Max,
            11 => Slt,
            12 => Sge,
            13 => Arl,
            _ => return Err(INVALID),
        };
        let ilu = [
            Ilu::Nop,
            Ilu::Mov,
            Ilu::Rcp,
            Ilu::Rcc,
            Ilu::Rsq,
            Ilu::Exp,
            Ilu::Log,
            Ilu::Lit,
        ][(hi >> 25 & 7) as usize];
        let input = (hi >> 9 & 15) as usize;
        let constant = (hi >> 13 & 255) as usize;
        // Each operand has a sign, four two-bit selectors, four temporary
        // address bits and a two-bit register-file selector.
        let source = |bits: u32, used: bool| -> GuestResult<Option<Source>> {
            if !used {
                return Ok(None);
            }
            let reg = match bits & 3 {
                1 if (bits >> 2 & 15) <= 12 => Register::Temp((bits >> 2 & 15) as usize),
                2 => Register::Input(input),
                3 if constant < 192 => Register::Constant(constant, lo & 2 != 0),
                _ => return Err(INVALID),
            };
            Ok(Some(Source {
                reg,
                neg: bits & 0x4000 != 0,
                lanes: from_fn(|n| ((bits >> (12 - 2 * n)) & 3) as usize),
            }))
        };
        let abc = [
            source((hi << 6) | (mid >> 26), mac != Nop)?,
            source(mid >> 11, !matches!(mac, Nop | Mov | Add | Arl))?,
            source(
                (mid << 4) | (lo >> 28),
                matches!(mac, Add | Mad) || ilu != Ilu::Nop,
            )?,
        ];
        let temp = (lo >> 20 & 15) as usize;
        let mac_mask = (lo >> 24 & 15) as u8;
        let ilu_mask = (lo >> 16 & 15) as u8;
        let out_mask = (lo >> 12 & 15) as u8;
        let output = (lo >> 3 & 255) as usize;
        let from_ilu = lo & 4 != 0;
        if reserved != 0
            || hi >> 28 != 0
            || (temp > 11 && (mac_mask != 0 || ilu_mask != 0 && mac == Nop))
            || (matches!(mac, Nop | Arl) && mac_mask != 0)
            || (ilu == Ilu::Nop && ilu_mask != 0)
        {
            return Err(INVALID);
        }
        if out_mask != 0 {
            if lo & 0x800 == 0 {
                return Err(Fault::Unsupported("vertex state program constant store"));
            }
            if output > 15
                || (from_ilu && ilu == Ilu::Nop)
                || (!from_ilu && matches!(mac, Nop | Arl))
            {
                return Err(INVALID);
            }
        }
        Ok(Self {
            mac,
            ilu,
            abc,
            temp,
            mac_mask,
            ilu_mask,
            output,
            from_ilu,
            out_mask,
        })
    }
}

#[derive(Debug)]
pub struct VertexProgram {
    ops: Vec<Operation>,
    pub(super) fixed: bool,
}
impl VertexProgram {
    /// Shader used for fixed-function matrix transforms.
    pub fn fixed_matrix() -> Self {
        let mut p = Self::decode(&fixed::PROGRAM).expect("constant vertex program");
        p.fixed = true;
        p
    }
    /// Pass screen-space input vertices to the shared shader epilogue.
    pub fn screen() -> Self {
        Self::decode(&[
            [0, 0x0020001b, 0x0836106c, 0x2070f800],
            [0, 0x0020061b, 0x0836106c, 0x2070f818],
            [0, 0x0020121b, 0x0836106c, 0x2070f849],
        ])
        .expect("static screen transform")
    }

    pub(super) fn replayable(&self) -> bool {
        self.ops.iter().all(|op| {
            op.abc
                .iter()
                .flatten()
                .all(|s| !matches!(s.reg,Register::Input(n) if !matches!(n,0|2|3|9)))
        })
    }
    /// Stop at the first FINAL bit. There is no guest branch or host code generation.
    pub fn decode(words: &[[u32; 4]]) -> GuestResult<Self> {
        let mut ops = Vec::new();
        let mut position = 0;
        for &instruction in words.iter().take(SLOTS) {
            let op = Operation::decode(instruction)?;
            if op.output == 0 {
                position |= op.out_mask;
            }
            ops.push(op);
            if instruction[3] & 1 != 0 {
                if position != 15 {
                    return Err(Fault::Unsupported("incomplete vertex position"));
                }
                return Ok(Self { ops, fixed: false });
            }
        }
        Err(Fault::Unsupported("unterminated vertex program"))
    }

    pub fn execute(&self, input: &Inputs, constants: &Constants) -> GuestResult<Inputs> {
        let mut temp = [[0.; 4]; 12];
        let mut output = [[0.; 4]; 16];
        let mut address = 0i32;
        for op in &self.ops {
            // R12 aliases the position output. Both pipes read the old file.
            let read = |src: Option<Source>| -> GuestResult<Vector> {
                let Some(src) = src else {
                    return Ok([0.; 4]);
                };
                let value = match src.reg {
                    Register::Temp(12) => output[0],
                    Register::Temp(i) => temp[i],
                    Register::Input(i) => input[i],
                    Register::Constant(i, relative) => {
                        let index = if relative {
                            (i as i32).checked_add(address).ok_or(INVALID)? as usize
                        } else {
                            i
                        };
                        *constants.get(index).ok_or(INVALID)?
                    }
                };
                Ok(src
                    .lanes
                    .map(|i| if src.neg { -value[i] } else { value[i] }))
            };
            let [a, b, c] = op.abc.map(read);
            let (a, b, c) = (a?, b?, c?);
            let mac = op.mac.evaluate(a, b, c);
            let ilu = op.ilu.evaluate(c);
            if op.mac == Mac::Arl {
                address = a[0].floor() as i32;
            }
            let paired = op.mac != Mac::Nop && op.ilu != Ilu::Nop;
            if op.mac_mask != 0 && !(paired && op.temp == 1) {
                merge(&mut temp[op.temp], mac, op.mac_mask);
            }
            if op.ilu_mask != 0 {
                merge(
                    &mut temp[if paired { 1 } else { op.temp }],
                    ilu,
                    op.ilu_mask,
                );
            }
            if op.out_mask != 0 {
                merge(
                    &mut output[op.output],
                    if op.from_ilu { ilu } else { mac },
                    op.out_mask,
                );
            }
        }
        Ok(output)
    }
}
fn merge(dst: &mut Vector, src: Vector, mask: u8) {
    for i in 0..4 {
        if mask & (8 >> i) != 0 {
            dst[i] = src[i];
        }
    }
}
impl Mac {
    fn evaluate(self, a: Vector, b: Vector, c: Vector) -> Vector {
        use Mac::*;
        let dot3 = || a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        match self {
            Nop | Arl => [0.; 4],
            Mov => a,
            Mul => from_fn(|i| a[i] * b[i]),
            Add => from_fn(|i| a[i] + c[i]),
            Mad => from_fn(|i| a[i] * b[i] + c[i]),
            Dp3 => [dot3(); 4],
            Dph => [dot3() + b[3]; 4],
            Dp4 => [dot3() + a[3] * b[3]; 4],
            Dst => [1., a[1] * b[1], a[2], b[3]],
            Min => from_fn(|i| a[i].min(b[i])),
            Max => from_fn(|i| a[i].max(b[i])),
            Slt => from_fn(|i| u8::from(a[i] < b[i]) as f32),
            Sge => from_fn(|i| u8::from(a[i] >= b[i]) as f32),
        }
    }
}
impl Ilu {
    fn evaluate(self, c: Vector) -> Vector {
        use Ilu::*;
        let x = c[0];
        match self {
            Nop => [0.; 4],
            Mov => c,
            Rcp => [x.recip(); 4],
            Rcc => {
                [x.abs()
                    .recip()
                    .clamp(2f32.powi(-64), 2f32.powi(64))
                    .copysign(x); 4]
            }
            Rsq => [x.abs().sqrt().recip(); 4],
            Exp => [x.floor().exp2(), x - x.floor(), x.exp2(), 1.],
            Log => {
                let v = x.abs().log2();
                [
                    v.floor(),
                    if x == 0. {
                        1.
                    } else {
                        x.abs() / v.floor().exp2()
                    },
                    v,
                    1.,
                ]
            }
            Lit => {
                let e = c[3].clamp(-127.99609, 127.99609);
                [
                    1.,
                    x.max(0.),
                    if x > 0. { c[1].max(0.).powf(e) } else { 0. },
                    1.,
                ]
            }
        }
    }
}

/// Upload cursors count individual words so a DMA packet may stop mid-vector.
struct Upload {
    mode: u32,
    start: usize,
    code_cursor: usize,
    data_cursor: usize,
    words: [[u32; 4]; SLOTS],
    constants: Constants,
    current: Inputs,
}
impl Default for Upload {
    fn default() -> Self {
        Self {
            mode: 0,
            start: 0,
            code_cursor: 0,
            data_cursor: 0,
            words: [[0; 4]; SLOTS],
            constants: [[0.; 4]; 192],
            current: [[0., 0., 0., 1.]; 16],
        }
    }
}
vektor_common::state_fields!(
    Upload {
        mode,
        start,
        code_cursor,
        data_cursor,
        words,
        constants,
        current
    },
    |s| matches!(s.mode, 0 | 2 | 4 | 6)
        && s.start < SLOTS
        && s.code_cursor <= SLOTS * 4
        && s.data_cursor <= 192 * 4
);

#[derive(Default)]
pub(super) struct Transform {
    state: Upload,
    decoded: Option<VertexProgram>,
    fixed: fixed::Fixed,
    lowered: Option<(VertexProgram, Box<Constants>)>,
}
impl Snapshot for Transform {
    fn encode(&self, out: &mut Vec<u8>) {
        self.state.encode(out);
        self.fixed.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        if input.version() < 4 {
            return Ok(Self::default());
        }
        Ok(Self {
            state: input.read()?,
            decoded: None,
            fixed: if input.version() >= 19 {
                input.read()?
            } else {
                Default::default()
            },
            lowered: None,
        })
    }
}

impl Transform {
    pub fn fixed_method(&mut self, offset: u16, value: u32) -> GuestResult<()> {
        self.fixed.set(offset, value)?;
        self.lowered = None;
        Ok(())
    }
    pub fn method(&mut self, offset: u16, value: u32) -> GuestResult<()> {
        let s = &mut self.state;
        match offset {
            0x1e94 if matches!(value, 0 | 2 | 4 | 6) => s.mode = value,
            0x1e98 if value == 0 => (),
            0x1e9c if (value as usize) < SLOTS => s.code_cursor = value as usize * 4,
            0x1ea0 if (value as usize) < SLOTS => {
                s.start = value as usize;
                self.decoded = None;
            }
            0x1ea4 if value < 192 => s.data_cursor = value as usize * 4,
            0xb00..=0xb7c => {
                let n = s.code_cursor;
                let row = s.words.get_mut(n / 4).ok_or(INVALID)?;
                row[n % 4] = value;
                s.code_cursor += 1;
                self.decoded = None;
            }
            0xb80..=0xbfc => {
                let n = s.data_cursor;
                let row = s.constants.get_mut(n / 4).ok_or(INVALID)?;
                row[n % 4] = f32::from_bits(value);
                s.data_cursor += 1;
            }
            _ => return Err(Fault::InvalidPacket(offset.into())),
        }
        Ok(())
    }

    pub fn current_program(&self) -> Option<(&[[u32; 4]], &VertexProgram)> {
        if !self.enabled() {
            return None;
        }
        if !self.programmable() {
            return Some((&fixed::PROGRAM, &self.lowered.as_ref()?.0));
        }
        let decoded = self.decoded.as_ref()?;
        Some((
            &self.state.words[self.state.start..][..decoded.ops.len()],
            decoded,
        ))
    }
    pub fn constants(&self) -> &Constants {
        if !self.programmable() {
            if let Some((_, constants)) = &self.lowered {
                return constants;
            }
        }
        &self.state.constants
    }
    pub fn inputs(&mut self) -> &mut Inputs {
        &mut self.state.current
    }
    pub fn enabled(&self) -> bool {
        self.programmable() || self.fixed.enabled()
    }
    pub fn programmable(&self) -> bool {
        self.state.mode & 2 != 0
    }
    pub fn color(&self) -> Vector {
        if self.programmable() {
            self.state.current[3]
        } else {
            self.fixed.color(&self.state.current)
        }
    }
    pub fn run(&mut self, budget: &mut usize, color: Vector) -> GuestResult<Inputs> {
        if !self.programmable() {
            if self.lowered.is_none() {
                self.lowered = Some((VertexProgram::fixed_matrix(), self.fixed.constants()));
            }
            let (program, constants) = self.lowered.as_ref().unwrap();
            *budget = budget
                .checked_sub(program.ops.len())
                .ok_or(Fault::Unsupported("vertex instruction limit"))?;
            let mut input = self.state.current;
            input[3] = color;
            return program.execute(&input, constants);
        }
        let s = &self.state;
        let program = match &self.decoded {
            Some(p) => p,
            None => self
                .decoded
                .insert(VertexProgram::decode(&s.words[s.start..])?),
        };
        *budget = budget
            .checked_sub(program.ops.len())
            .ok_or(Fault::Unsupported("vertex instruction limit"))?;
        program.execute(&s.current, &s.constants)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_matrix_position_diffuse_and_tex0() {
        let program = VertexProgram::fixed_matrix();
        let mut inputs = [[0.; 4]; 16];
        inputs[0] = [3., 4., 5., 1.];
        inputs[3] = [1., 0.25, 0.5, 1.];
        inputs[9] = [0.5, 0.2, 0., 1.];
        let mut constants = [[0.; 4]; 192];
        constants[96..100].copy_from_slice(&[
            [2., 0., 0., 5.],
            [0., 3., 0., 0.],
            [0., 0., 4., 2.],
            [0., 0., 0., 1.],
        ]);
        let out = program.execute(&inputs, &constants).unwrap();
        assert_eq!(out[0], [11., 12., 22., 1.]);
        assert_eq!(out[3], inputs[3]);
        assert_eq!(out[9], inputs[9]);
    }

    #[test]
    fn relative_address_negate_swizzle_and_scalar_ilu() {
        let program = VertexProgram::decode(&[
            [0, 0x01a000ff, 0x0836106c, 0x207007f8], // ARL A0.x, v0.w
            [0, 0x002c401b, 0x0c36106c, 0x2f0007fa], // MOV R0, c[A0.x+2]
            [0, 0x008ca793, 0x0836186c, 0x1070e818], // MAD oD0.xyz,-v3.zyxw,c5,R0
            [0, 0x0400001b, 0x08361300, 0x1070181c], // RCP oD0.w,R0.w
            [0, 0x0020001b, 0x0436106c, 0x2070f801],
        ])
        .unwrap();
        let mut inputs = [[0.; 4]; 16];
        inputs[0][3] = -1.5;
        inputs[3] = [1., 2., 3., 4.];
        let mut constants = [[0.; 4]; 192];
        constants[96] = [10., 20., 30., 4.];
        constants[101] = [2., 2., 2., 2.];
        let out = program.execute(&inputs, &constants).unwrap();
        assert_eq!(out[0], constants[96]);
        assert_eq!(out[3], [4., 16., 28., 0.25]);
        inputs[0][3] = 94.;
        assert!(program.execute(&inputs, &constants).is_err());
    }

    #[test]
    fn paired_pipes_sample_old_registers_and_ilu_targets_r1() {
        let program = VertexProgram::decode(&[
            [0, 0x0020001b, 0x0836106c, 0x2f0007f8], // MOV R0, v0
            [0, 0x0420061b, 0x08361300, 0x1f0f07f8], // MOV R0, v3 + RCP R1, R0.w
            [0, 0x0020001b, 0x0436106c, 0x2070f800],
            [0, 0x0020001b, 0x1436106c, 0x2070f819],
        ])
        .unwrap();
        let mut inputs = [[0.; 4]; 16];
        inputs[0][3] = 8.;
        inputs[3] = [2., 4., 1., 1.];
        let out = program.execute(&inputs, &[[0.; 4]; 192]).unwrap();
        assert_eq!(out[0], inputs[3]);
        assert_eq!(out[3], [0.125; 4]);
    }

    #[test]
    fn transforms_have_a_bounded_cursor_and_reject_malformed_programs() {
        let mut t = Transform::default();
        for (load, data, limit) in [(0x1e9c, 0xb00, 136), (0x1ea4, 0xb80, 192)] {
            assert!(t.method(load, limit).is_err());
            t.method(load, limit - 1).unwrap();
            for i in 0..4 {
                t.method(data + i * 4, 0).unwrap();
            }
            assert!(t.method(data, 0).is_err());
        }
        for data in [
            [0; 4],
            [0, 0x0020001b, 0x0836106c, 0x2070f800], // no FINAL
            [0, 0x0020001b, 0x0836106c, 0x20701801], // missing XYZ
            [0, 0x0020001b, 0xf436106c, 0x2070f801], // R15
            [0, 0x0020001b, 0x0836106c, 0x2070f001], // constant store
            [0, 0x01e0001b, 0x0836106c, 0x2070f801], // invalid MAC
        ] {
            assert!(VertexProgram::decode(&[data]).is_err());
        }
    }

    #[test]
    fn special_vector_and_ilu_functions() {
        let a = [4., 2., 3., 2.];
        let b = [2., 3., 1., 4.];
        let c = [0.; 4];
        for (mac, result) in [
            (Mac::Dph, [21.; 4]),
            (Mac::Dp3, [17.; 4]),
            (Mac::Dst, [1., 6., 3., 4.]),
            (Mac::Slt, [0., 1., 0., 1.]),
            (Mac::Sge, [1., 0., 1., 0.]),
            (Mac::Min, [2., 2., 1., 2.]),
            (Mac::Max, [4., 3., 3., 4.]),
        ] {
            assert_eq!(mac.evaluate(a, b, c), result);
        }
        assert_eq!(Ilu::Rcc.evaluate([0.; 4]), [2f32.powi(64); 4]);
        assert_eq!(Ilu::Rsq.evaluate(a), [0.5; 4]);
        assert_eq!(Ilu::Exp.evaluate(a), [16., 0., 16., 1.]);
        assert_eq!(Ilu::Log.evaluate(a), [2., 1., 2., 1.]);
        assert_eq!(Ilu::Lit.evaluate(a), [1., 4., 4., 1.]);
    }
}
