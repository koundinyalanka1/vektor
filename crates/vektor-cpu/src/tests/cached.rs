//! Compare the cached 32-bit paths with the general single-step interpreter.
use super::*;
use vektor_common::snapshot::Snapshot;

fn compare(bytes: &[u8], sp: u32, a: u32) {
    let mut bus = Flat(vec![0x5a; 8192], 0);
    bus.0[..bytes.len()].copy_from_slice(bytes);
    let mut reference_bus = Flat(bus.0.clone(), 0);
    let mut cpu = X86Cpu::new(0, sp);
    cpu.gpr[EAX] = a;
    cpu.gpr[ECX] = 0x1000;
    cpu.gpr[EDX] = 0x8000_0000;
    cpu.fs_base = 0x800;
    cpu.flags
        .record(Kind::Sub, a, 1, a.wrapping_sub(1), Width::Dword);
    let mut reference = cpu.clone();
    let i = decode::decode(&bus, 0, cpu.code_segment(), &[]).unwrap();
    let expected = reference.execute(i, &mut reference_bus, false);
    assert_eq!(cpu.execute_cached(&i, &mut bus, false), expected, "{i:?}");
    assert_eq!(cpu.flags.materialize(), reference.flags.materialize());
    let mut before = Vec::new();
    let mut after = Vec::new();
    reference.encode(&mut before);
    cpu.encode(&mut after);
    assert_eq!(after, before, "{i:?}");
    assert_eq!(bus.1, reference_bus.1, "{i:?}");
    assert_eq!(bus.0, reference_bus.0, "{i:?}");
}

#[test]
fn registers_stack_and_faults_match_single_step() {
    for sp in [0, 3, 0xffe, 0x1ffc, 0x1fff, 0x2000, u32::MAX] {
        for reg in 0..8 {
            compare(&[0x50 + reg], sp, 7);
            compare(&[0x58 + reg], sp, 7);
            compare(&[0x89, 0xc0 | reg], sp, 7);
            compare(&[0xb8 + reg, 1, 2, 3, 4], sp, 7);
        }
        for bytes in [
            &[0x6a, 0xfe][..],
            &[0xe8, 4, 0, 0, 0],
            &[0xc2, 8, 0],
            &[0xc3],
            &[0x8b, 0x04, 0x24],
            &[0x89, 0x04, 0x24],
            &[0x8f, 0x04, 0x24],
            &[0x66, 0x58],
        ] {
            compare(bytes, sp, 0x7654_3210);
        }
    }
}

#[test]
fn arithmetic_branches_and_addressing_match_single_step() {
    for a in [0, 1, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff] {
        for mode in [0xc0, 0xe0, 0xe8, 0xf8] {
            for imm in [1, 0x80, 0xff] {
                compare(&[0x83, mode, imm], 0x1800, a);
            }
        }
        for cc in 0..16 {
            compare(&[0x70 + cc, 0x80], 0x1800, a);
        }
        for bytes in [
            &[0xeb, 0x80][..],
            &[0x64, 0x8b, 1],
            &[0x64, 0x89, 1],
            &[0x8d, 0x14, 0x81],
            &[0x8b, 0x14, 0x81],
            &[0x89, 0x14, 0x81],
            &[0x66, 0x83, 0xc0, 1],
        ] {
            compare(bytes, 0x1800, a);
        }
    }
}

#[test]
fn movss_memory_faults_leave_registers_and_bytes_untouched() {
    let mut bus = Flat(vec![0; 512], 0);
    bus.0[..8].copy_from_slice(&[0xf3, 0x0f, 0x11, 0x01, 0xf3, 0x0f, 0x10, 0x09]);
    let mut cpu = X86Cpu::default();
    let mut cache = BlockCache::new(vec![]);
    cpu.numeric.xmm[0] = [0x7f80_0001, 3, 5, 7];
    cpu.numeric.xmm[1] = [9; 4];
    cpu.gpr[ECX] = 509;
    assert_eq!(cpu.run(&mut bus, &mut cache, 1), Err(Fault::Write(509)));
    assert_eq!(&bus.0[508..], &[0; 4]);
    assert_eq!(cpu.eip, 0);
    cpu.gpr[ECX] = 508;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(bus.read32(508), Ok(0x7f80_0001));
    cpu.gpr[ECX] = 509;
    assert_eq!(cpu.run(&mut bus, &mut cache, 1), Err(Fault::Read(509)));
    assert_eq!(cpu.numeric.xmm[1], [9; 4]);
    assert_eq!(cpu.eip, 4);
    cpu.gpr[ECX] = 508;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.numeric.xmm[1], [0x7f80_0001, 0, 0, 0]);
}
