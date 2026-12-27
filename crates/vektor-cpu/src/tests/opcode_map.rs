//! Independent instruction-format tables for the Coppermine integer maps.
//! Check legality and total length, including later-ISA holes, address-size
//! displacement rules and memory-only forms. Numeric maps have separate tests.
use super::*;

fn operand(m: u8, addr: usize) -> usize {
    let (mode, rm) = (m >> 6, m & 7);
    if mode == 3 {
        return 1;
    }
    let sib = addr == 4 && rm == 4;
    // The test supplies SIB 25h, which has no base in mod 00.
    let displacement = match mode {
        0 if (addr == 2 && rm == 6) || (addr == 4 && (rm == 5 || sib)) => addr,
        0 => 0,
        1 => 1,
        _ => addr,
    };
    1 + usize::from(sib) + displacement
}

fn primary(op: u8, m: u8, width: usize, addr: usize, lock: bool) -> Option<usize> {
    let mem = m < 192;
    let group = (m >> 3) & 7;
    if lock
        && (!mem
            || !match op {
                0x00..=0x31 => op & 7 <= 1,
                0x80..=0x83 => group != 7,
                0x86 | 0x87 => true,
                0xf6 | 0xf7 => matches!(group, 2 | 3),
                0xfe | 0xff => group <= 1,
                _ => false,
            })
    {
        return None;
    }
    if !match op {
        0x62 | 0x8d | 0xc4 | 0xc5 => mem,
        0x8c => group < 6,
        0x8e => group < 6 && group != 1,
        0x8f | 0xc6 | 0xc7 => group == 0,
        0xfe => group <= 1,
        0xff => group < 7 && (mem || !matches!(group, 3 | 5)),
        _ => true,
    } {
        return None;
    }
    let rm = operand(m, addr);
    let bytes = match op {
        0x00..=0x3f => match op & 7 {
            0..=3 => rm,
            4 => 1,
            5 => width,
            _ => 0,
        },
        0x62 | 0x63 | 0x84..=0x8f | 0xc4 | 0xc5 | 0xd0..=0xd3 | 0xfe | 0xff => rm,
        0x68 | 0xa9 | 0xb8..=0xbf | 0xe8 | 0xe9 => width,
        0x69 | 0x81 | 0xc7 => rm + width,
        0x6b | 0x80 | 0x82 | 0x83 | 0xc0 | 0xc1 | 0xc6 => rm + 1,
        0x6a | 0x70..=0x7f | 0xa8 | 0xb0..=0xb7 | 0xcd | 0xd4 | 0xd5 | 0xe0..=0xe7 | 0xeb => 1,
        0x9a | 0xea => width + 2,
        0xa0..=0xa3 => addr,
        0xc2 | 0xca => 2,
        0xc8 => 3,
        0xf6 | 0xf7 if group <= 1 => rm + if op == 0xf6 { 1 } else { width },
        0xf6 | 0xf7 => rm,
        _ => 0,
    };
    Some(1 + bytes)
}

fn escape(op: u8, m: u8, width: usize, addr: usize, lock: bool) -> Option<usize> {
    let mem = m < 192;
    let group = (m >> 3) & 7;
    if lock
        && (!mem
            || !matches!(op, 0xab | 0xb0 | 0xb1 | 0xb3 | 0xbb | 0xc0 | 0xc1 | 0xc7)
                && !(op == 0xba && group >= 5))
    {
        return None;
    }
    let rm = operand(m, addr);
    let bytes = match op {
        0x00 if group < 6 => rm,
        0x01 if matches!(group, 4 | 6) || (mem && group != 5) => rm,
        0x02
        | 0x03
        | 0x1f
        | 0x40..=0x4f
        | 0x90..=0x9f
        | 0xa3
        | 0xa5
        | 0xab
        | 0xad
        | 0xaf
        | 0xb0
        | 0xb1
        | 0xb3
        | 0xb6
        | 0xb7
        | 0xbb..=0xbf
        | 0xc0
        | 0xc1 => rm,
        0x06 | 0x08 | 0x09 | 0x30..=0x35 | 0xa0..=0xa2 | 0xa8 | 0xa9 => 0,
        // MOV CR/DR ignores the two mod bits and consumes no SIB or displacement.
        0x20 | 0x22 if matches!(group, 0 | 2..=4) => 1,
        0x21 | 0x23 => 1,
        0x80..=0x8f => width,
        0xa4 | 0xac => rm + 1,
        0xb2 | 0xb4 | 0xb5 if mem => rm,
        0xba if group >= 4 => rm + 1,
        0xc7 if mem && group == 1 => rm,
        0xc8..=0xcf if width == 4 => 0,
        _ => return None,
    };
    Some(2 + bytes)
}

#[test]
fn integer_opcode_maps_lengths_groups_and_lock() {
    let mut bus = Flat(vec![0; 16], 0);
    let mut count = 0;
    for short in [false, true] {
        let code = CodeSegment {
            base: 0,
            limit: 0xffff,
            short,
        };
        for bits in 0..8 {
            let lock = bits & 4 != 0;
            let width = if short ^ (bits & 1 != 0) { 2 } else { 4 };
            let addr = if short ^ (bits & 2 != 0) { 2 } else { 4 };
            let mut start = 0;
            for (flag, value) in [(1, 0x66), (2, 0x67), (4, 0xf0)] {
                if bits & flag != 0 {
                    bus.0[start] = value;
                    start += 1;
                }
            }
            for extended in [false, true] {
                for op in 0u8..=255 {
                    let mut p = start;
                    if extended {
                        // MMX and SSE1 are checked in encodings.rs. LOCK is
                        // illegal on every one of those forms.
                        if !lock
                            && matches!(op,0x10..=0x18|0x28..=0x2f|0x50..=0x59|0x5c..=0x6b|0x6e..=0x77|0x7e|0x7f|0xae|0xc2|0xc4..=0xc6|0xd1..=0xd3|0xd5|0xd7..=0xe5|0xe7..=0xef|0xf1..=0xf3|0xf5..=0xfa|0xfc..=0xfe)
                        {
                            continue;
                        }
                        bus.0[p] = 0x0f;
                        p += 1;
                    } else if matches!(
                        op,
                        0x0f | 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3
                    ) || (!lock && matches!(op, 0xd8..=0xdf))
                    {
                        continue;
                    }
                    bus.0[p] = op;
                    bus.0[p + 2] = 0x25;
                    for m in 0..=255 {
                        bus.0[p + 1] = m;
                        let expected = if extended {
                            escape(op, m, width, addr, lock)
                        } else {
                            primary(op, m, width, addr, lock)
                        };
                        let actual = match decode::decode(&bus, 0, code, &[]) {
                            Ok(u) => Some(u.next as usize),
                            Err(Fault::Instruction { .. }) => None,
                            Err(e) => panic!("{e:?}"),
                        };
                        assert_eq!(
                            actual,
                            expected.map(|n| start + n),
                            "{:02x?} CS.D={}",
                            &bus.0[..p + 2],
                            !short
                        );
                        count += 1;
                    }
                }
            }
        }
    }
    eprintln!("{count} integer map and LOCK cases");
}
