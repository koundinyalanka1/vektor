//! Check encoding coverage independently of lane-value tests. Exercise every
//! ModR/M byte (including the SIB escape) with both code-segment defaults.
use super::*;

fn numeric(short: bool, prefix: Option<u8>, op: u8, modrm: u8, bus: &mut Flat) -> bool {
    let mut at = 0;
    if let Some(p) = prefix {
        bus.0[0] = p;
        at += 1;
    }
    bus.0[at..at + 3].copy_from_slice(&[0x0f, op, modrm]);
    let code = CodeSegment {
        base: 0,
        limit: 0xffff,
        short,
    };
    match decode::decode(bus, 0, code, &[]) {
        Ok(MicroOp {
            op: Op::Numeric(_), ..
        }) => true,
        Err(Fault::Instruction { .. }) => false,
        other => panic!("{op:x} {modrm:x}: {other:?}"),
    }
}

#[test]
fn sse1_operand_classes_are_independent_of_cs_default() {
    let mut bus = Flat(vec![0; 16], 0);
    for short in [false, true] {
        for op in (0x10..=0x18)
            .chain(0x28..=0x2f)
            .chain(0x50..=0x59)
            .chain(0x5c..=0x5f)
            .chain([0xae, 0xc2, 0xc6])
        {
            for byte in 0..=255 {
                let mem = byte < 0xc0;
                let group = (byte >> 3) & 7;
                let ok = match op {
                    0x13 | 0x17 | 0x2b => mem,
                    0x18 => mem && group < 4,
                    0x50 => !mem,
                    0xae => matches!((mem, group), (true, 0..=3) | (false, 7)),
                    _ => true,
                };
                assert_eq!(
                    numeric(short, None, op, byte, &mut bus),
                    ok,
                    "{op:x}/{byte:x}"
                );
                let scalar =
                    matches!(op,0x10|0x11|0x2a|0x2c|0x2d|0x51..=0x53|0x58|0x59|0x5c..=0x5f|0xc2);
                assert_eq!(numeric(short, Some(0xf3), op, byte, &mut bus), scalar);
                for p in [0x66, 0xf2] {
                    assert!(!numeric(short, Some(p), op, byte, &mut bus));
                }
            }
        }
    }
}

#[test]
fn mmx_operand_classes_include_sse_integer_extensions() {
    let mut bus = Flat(vec![0; 16], 0);
    for short in [false, true] {
        for op in (0x60..=0x6b)
            .chain(0x6e..=0x77)
            .chain([0x7e, 0x7f, 0xc4, 0xc5, 0xd1, 0xd2, 0xd3, 0xd5])
            .chain(0xd7..=0xe5)
            .chain(0xe7..=0xef)
            .chain(0xf1..=0xf3)
            .chain(0xf5..=0xfa)
            .chain(0xfc..=0xfe)
        {
            for byte in 0..=255 {
                let reg = byte >= 0xc0;
                let group = (byte >> 3) & 7;
                let ok = match op {
                    0x71 | 0x72 => reg && matches!(group, 2 | 4 | 6),
                    0x73 => reg && matches!(group, 2 | 6),
                    0xc5 | 0xd7 | 0xf7 => reg,
                    0xe7 => !reg,
                    _ => true,
                };
                assert_eq!(
                    numeric(short, None, op, byte, &mut bus),
                    ok,
                    "{op:x}/{byte:x}"
                );
                for p in [0x66, 0xf2, 0xf3] {
                    assert!(!numeric(short, Some(p), op, byte, &mut bus));
                }
            }
        }
    }
}

#[test]
fn all_x87_modrm_forms_decode_and_execute_or_raise_ud() {
    // Indexed by primary opcode D8..DF. For memory each bit selects a
    // ModR/M group. For registers each row gives eight masks over ST(i).
    let memory: [u8; 8] = [0xff, 0xfd, 0xff, 0xad, 0xff, 0xdd, 0xff, 0xfd];
    let registers: [[u8; 8]; 8] = [
        [255; 8],
        [255, 255, 1, 255, 0x33, 0x7f, 255, 255],
        [255, 255, 255, 255, 0, 2, 0, 0],
        [255, 255, 255, 255, 31, 255, 255, 0],
        [255; 8],
        [255, 255, 255, 255, 255, 255, 0, 0],
        [255, 255, 255, 2, 255, 255, 255, 255],
        [255, 255, 255, 255, 1, 255, 255, 0],
    ];
    let mut bus = Flat(vec![0; 512], 0);
    for short in [false, true] {
        let code = CodeSegment {
            base: 0,
            limit: 0xffff,
            short,
        };
        for row in 0..8 {
            let op = 0xd8 + row as u8;
            for m in 0u8..=255 {
                let group = usize::from(m >> 3 & 7);
                let ok = if m >= 192 {
                    registers[row][group] & (1 << (m & 7)) != 0
                } else {
                    memory[row] & (1 << group) != 0
                };
                bus.0.fill(0);
                bus.0[128..130].copy_from_slice(&[op, m]);
                let parsed = decode::decode(&bus, 128, code, &[]);
                if ok {
                    let mut cpu = X86Cpu::new(128, 0);
                    let result = cpu.execute(parsed.unwrap(), &mut bus, false);
                    assert_eq!(result, Ok(None), "{op:02x} {m:02x} short={short}");
                } else {
                    assert_eq!(
                        parsed.err(),
                        Some(Fault::Instruction {
                            eip: 128,
                            opcode: op
                        })
                    );
                }
            }
        }
    }
}
