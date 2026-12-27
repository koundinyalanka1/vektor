use super::{BlockCache, Bus, EAX, ECX, EDX, ESP, Fault, Flat, X86Cpu};

fn program(bytes: &[u8]) -> (X86Cpu, Flat, BlockCache) {
    let mut bus = Flat(vec![0; 512], 0);
    bus.0[..bytes.len()].copy_from_slice(bytes);
    (X86Cpu::new(0, 512), bus, BlockCache::new(vec![]))
}
#[test]
fn carry_and_borrow_all_byte_pairs() {
    for (code, add) in [(0x10, true), (0x18, false)] {
        let (mut cpu, mut mem, mut cache) = program(&[0xf9, code, 0xc8]); // STC; ADC/SBB AL,CL
        for a in 0u8..=255 {
            for b in 0u8..=255 {
                cpu.eip = 0;
                cpu.gpr[EAX] = u32::from(a);
                cpu.gpr[ECX] = u32::from(b);
                cpu.run(&mut mem, &mut cache, 2).unwrap();
                let op = |x: i16, y: i16| if add { x + y + 1 } else { x - y - 1 };
                let unsigned = op(i16::from(a), i16::from(b));
                let signed = op(a as i8 as i16, b as i8 as i16);
                let low = op(i16::from(a & 15), i16::from(b & 15));
                let v = unsigned as u8;
                let flags = cpu.flags.materialize();
                assert_eq!(cpu.gpr[EAX], u32::from(v));
                assert_eq!(flags & 1 != 0, !(0..=255).contains(&unsigned));
                assert_eq!(flags & 4 != 0, v.count_ones() % 2 == 0);
                assert_eq!(flags & 16 != 0, !(0..=15).contains(&low));
                assert_eq!(flags & 64 != 0, v == 0);
                assert_eq!(flags & 128 != 0, v >= 128);
                assert_eq!(flags & 2048 != 0, !(-128..=127).contains(&signed));
            }
        }
    }
}

#[test]
fn implicit_products_and_signed_division_use_both_halves() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0xf6, 0xe1, // MUL CL -> AX
        0xf6, 0xf1, // DIV CL
        0x66, 0xf7, 0xe9, // IMUL CX
        0x66, 0xf7, 0xf9, // IDIV CX
        0x99, 0xf7, 0xf9, // CDQ; IDIV ECX
        0xf7, 0xe1, // MUL ECX
    ]);
    cpu.gpr[EAX] = 0xdead_00ff;
    cpu.gpr[ECX] = 0xff;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 0xdead_fe01);
    assert!(cpu.flags.carry());
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 0xdead_00ff);
    cpu.gpr[ECX] = (-129i32) as u32;
    cpu.gpr[EDX] = 0xaabb_0000;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EDX], 0xaabb_ffff);
    assert!(cpu.flags.carry());
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 0xdead_00ff);
    assert_eq!(cpu.gpr[EDX], 0xaabb_0000);
    cpu.gpr[EAX] = (-17i32) as u32;
    cpu.gpr[ECX] = 5;
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.gpr[EAX] as i32, -3);
    assert_eq!(cpu.gpr[EDX] as i32, -2);
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], u32::MAX - 14);
    assert_eq!(cpu.gpr[EDX], 4);
}

#[test]
fn divide_fault_is_precise_for_zero_and_quotient_overflow() {
    for (op, hi, lo, divisor) in [
        (0xf1, 0, 99, 0),
        (0xf1, 1, 0, 1),
        (0xf9, 0x8000_0000, 0, u32::MAX),
        (0xf9, u32::MAX, 0x8000_0000, u32::MAX),
    ] {
        let (mut cpu, mut mem, mut cache) = program(&[0x90, 0xf7, op]);
        cpu.gpr[EAX] = lo;
        cpu.gpr[EDX] = hi;
        cpu.gpr[ECX] = divisor;
        let snapshot = cpu.gpr;
        assert_eq!(
            cpu.run(&mut mem, &mut cache, 2),
            Err(Fault::Divide { eip: 1 })
        );
        assert_eq!((cpu.gpr, cpu.eip), (snapshot, 1));
    }
}
#[test]
fn implicit_widths_and_flags_round_trip() {
    let (mut cpu, mut mem, mut cache) = program(&[
        0x66, 0x98, 0x98, // CBW; CWDE
        0x60, // PUSHAD
        0x31, 0xc0, 0x91, // XOR EAX,EAX; XCHG EAX,ECX
        0x61, // POPAD
        0xf9, 0x9c, 0xf8, 0x9d, 0x9f, // STC; PUSHFD; CLC; POPFD; LAHF
        0xb4, 0x80, 0x9e, // MOV AH,80; SAHF
    ]);
    cpu.gpr[EAX] = 0x1234_0081;
    cpu.gpr[ECX] = 123;
    cpu.run(&mut mem, &mut cache, 2).unwrap();
    assert_eq!(cpu.gpr[EAX], 0xffff_ff81);
    let regs = cpu.gpr;
    cpu.run(&mut mem, &mut cache, 3).unwrap();
    assert_eq!(cpu.gpr[EAX], 123);
    assert_eq!(cpu.gpr[ESP], 480);
    assert_eq!(mem.read32(492), Ok(512));
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr, regs);
    cpu.run(&mut mem, &mut cache, 5).unwrap();
    assert_eq!(cpu.gpr[EAX], 0xffff_4781);
    cpu.run(&mut mem, &mut cache, 2).unwrap();
    assert_eq!(cpu.flags.materialize() & 0xd7, 0x82);
}

#[test]
fn locked_exchange_and_signed_bit_string_index() {
    let (mut cpu, mut mem, mut cache) = program(&[
        0xf0, 0x0f, 0xab, 0x0b, // LOCK BTS [EBX],ECX
        0x0f, 0xa3, 0x0b, // BT [EBX],ECX
        0xf0, 0x0f, 0xc1, 0x03, // LOCK XADD [EBX],EAX
        0xf0, 0x0f, 0xb1, 0x13, // CMPXCHG [EBX],EDX
        0xf0, 0x0f, 0xb1, 0x13, 0x87, 0x1b, // XCHG [EBX],EBX
    ]);
    cpu.gpr[3] = 256;
    cpu.gpr[ECX] = u32::MAX;
    cpu.gpr[EAX] = 3;
    cpu.gpr[EDX] = 88;
    mem.write32(256, 12).unwrap();
    cpu.run(&mut mem, &mut cache, 2).unwrap();
    assert!(cpu.flags.carry());
    assert_eq!(mem.read32(252), Ok(1 << 31));
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 12);
    assert_eq!(mem.read32(256), Ok(15));
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert!(!cpu.flags.condition(4));
    assert_eq!(cpu.gpr[EAX], 15);
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert!(cpu.flags.condition(4));
    assert_eq!(mem.read32(256), Ok(88));
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[3], 88);
    assert_eq!(mem.read32(256), Ok(256));
}

#[test]
fn cmpxchg8b_success_failure_and_invalid_lock_forms() {
    let (mut cpu, mut mem, mut cache) = program(&[0xf0, 0x0f, 0xc7, 0x0e, 0x0f, 0xc7, 0x0e]);
    cpu.gpr[6] = 256;
    cpu.gpr[3] = 12;
    cpu.gpr[ECX] = 15;
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert!(cpu.flags.condition(4));
    assert_eq!((mem.read32(256), mem.read32(260)), (Ok(12), Ok(15)));
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert!(!cpu.flags.condition(4));
    assert_eq!((cpu.gpr[EAX], cpu.gpr[EDX]), (12, 15));
    for code in [
        &[0xf0, 0x01, 0xc8][..],
        &[0xf0, 0x0f, 0xa3, 0x0b],
        &[0xf0, 0x89, 0x03],
        &[0x0f, 0xc7, 0xc8],
    ] {
        let (mut cpu, mut mem, mut cache) = program(code);
        assert!(matches!(
            cpu.run(&mut mem, &mut cache, 1),
            Err(Fault::Instruction { eip: 0, .. })
        ));
    }
}

#[test]
fn rotates_shift_double_scans_and_loop() {
    let (mut cpu, mut mem, mut cache) = program(&[
        0xf9, 0xd0, 0xd0, // STC; RCL AL,1
        0xd0, 0xd8, // RCR AL,1
        0x0f, 0xc8, // BSWAP EAX
        0x0f, 0xa4, 0xd0, 8, // SHLD EAX,EDX,8
        0x0f, 0xac, 0xd0, 4, // SHRD EAX,EDX,4
        0x0f, 0xbc, 0xd8, 0x0f, 0xbd, 0xf0, // BSF EBX,EAX; BSR ESI,EAX
        0x43, 0xe2, 0xfd, // INC EBX; LOOP
    ]);
    cpu.gpr[EAX] = 0x1234_5680;
    cpu.gpr[EDX] = 0x8700_000c;
    cpu.gpr[ECX] = 3;
    cpu.run(&mut mem, &mut cache, 2).unwrap();
    assert_eq!(cpu.gpr[EAX], 0x1234_5601);
    assert!(cpu.flags.carry());
    cpu.run(&mut mem, &mut cache, 4).unwrap();
    assert_eq!(cpu.gpr[EAX], 0xc563_4128);
    cpu.run(&mut mem, &mut cache, 8).unwrap();
    assert_eq!((cpu.gpr[3], cpu.gpr[6], cpu.gpr[ECX]), (6, 31, 0));
}

#[test]
fn rep_comparisons_end_on_match_or_mismatch_and_guard_zero_count() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0xf3, 0xa6, // REPE CMPSB
        0xf2, 0xae, // REPNE SCASB
        0xf3, 0xad, // REP LODSD
        0xf3, 0xa6, // ECX=0, no memory read
    ]);
    cpu.gpr[6] = 128;
    cpu.gpr[7] = 256;
    cpu.gpr[ECX] = 6;
    bus.write_bytes(128, &[1, 2, 9, 4, 5, 6, 7, 8, 9, 10, 11])
        .unwrap();
    bus.write_bytes(256, &[1, 2, 3, 4, 5, 6]).unwrap();
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!((cpu.eip, cpu.gpr[ECX]), (0, 4));
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(
        (cpu.eip, cpu.gpr[ECX], cpu.gpr[6], cpu.gpr[7]),
        (2, 3, 131, 259)
    );
    assert!(!cpu.flags.condition(4));
    cpu.gpr[EAX] = 5;
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert!(cpu.flags.condition(4));
    assert_eq!((cpu.eip, cpu.gpr[ECX], cpu.gpr[7]), (4, 1, 261));
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 0x07060504);
    cpu.gpr[7] = u32::MAX;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.eip, 8);
}

#[test]
fn rep_fault_retries_same_element_and_pop_uses_postincrement_address() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0xf3, 0xa6, 0x66, 0x68, 0x34, 0x12, 0x66, 0x59, 0x8f, 0x04, 0x24,
    ]);
    cpu.gpr[6] = 128;
    cpu.gpr[7] = 511;
    cpu.gpr[ECX] = 2;
    assert_eq!(cpu.run(&mut bus, &mut cache, 2), Err(Fault::Read(512)));
    assert_eq!(
        (cpu.eip, cpu.gpr[ECX], cpu.gpr[6], cpu.gpr[7]),
        (0, 1, 129, 512)
    );
    cpu.gpr[7] = 256;
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!((cpu.gpr[ECX], cpu.gpr[ESP]), (0x1234, 512));
    cpu.gpr[ESP] = 508;
    assert_eq!(cpu.run(&mut bus, &mut cache, 1), Err(Fault::Write(512)));
    assert_eq!(cpu.gpr[ESP], 508);
    cpu.gpr[ESP] = 480;
    bus.write32(480, 0xabcdef01).unwrap();
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(bus.read32(484), Ok(0xabcdef01));
}

#[test]
fn cpu_identification_and_timestamp_ignore_host_features() {
    let (mut cpu, mut mem, mut cache) = program(&[0x0f, 0xa2, 0x0f, 0xa2, 0x90, 0x0f, 0x31]);
    cpu.tsc = 0xffff_fff8;
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert_eq!(
        [cpu.gpr[3], cpu.gpr[EDX], cpu.gpr[ECX]]
            .map(u32::to_le_bytes)
            .as_flattened(),
        b"GenuineIntel"
    );
    cpu.gpr[EAX] = 1;
    cpu.run(&mut mem, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 0x68a);
    assert_eq!(cpu.gpr[EDX] >> 23, 7);
    cpu.run(&mut mem, &mut cache, 2).unwrap();
    assert_eq!((cpu.gpr[EDX], cpu.gpr[EAX]), (1, 4));
}

#[test]
fn all_16_bit_effective_addresses_and_displacements() {
    for (rm, expected) in [2, 5, 27, 30, 7, 10, 20, 65531u32].into_iter().enumerate() {
        for mode in 0..3 {
            let mut code = vec![0x64, 0x67, 0x8d, mode << 6 | rm as u8];
            let result = match mode {
                0 if rm == 6 => {
                    code.extend([0, 1]);
                    256
                }
                0 => expected,
                1 => {
                    code.push(0xf9);
                    expected.wrapping_sub(7)
                }
                _ => {
                    code.extend([0x10, 0]);
                    expected + 16
                }
            };
            let (mut cpu, mut bus, mut cache) = program(&code);
            cpu.fs_base = 96;
            cpu.gpr[3] = 0x1111_fffb;
            cpu.gpr[5..8].copy_from_slice(&[0x12340014, 0xaaaa0007, 0x5555000a]);
            cpu.run(&mut bus, &mut cache, 1).unwrap();
            assert_eq!(cpu.eip, code.len() as u32);
            assert_eq!(cpu.gpr[EAX], result & 0xffff);
        }
    }
}
#[test]
fn address_wrap_precedes_segment_base_and_xlat_uses_unsigned_al() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x67, 0x64, 0x8b, 0, // mov eax,fs:[bx+si]
        0x67, 0xa3, 0x80, 0, // mov [0x80],eax
        0x67, 0x64, 0xd7, // xlat fs:[bx+al]
        0x67, 0x66, 0xa1, 0x81, 0,
    ]);
    cpu.fs_base = 256;
    cpu.gpr[3] = 0xffff_ff90;
    cpu.gpr[6] = 0x1212_0072;
    bus.write32(258, 0x77889980).unwrap();
    bus.0[272] = 42;
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!(bus.read32(128), Ok(0x77889980));
    assert_eq!(cpu.gpr[EAX], 0x7788992a);
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 0x77888899);
}
#[test]
fn short_strings_preserve_high_words_across_interruption_and_wrap() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x67, 0xf3, 0xa4, 0x67, 0xe3, 2, 0x40, 0x40, 0x67, 0xe2, 0x02,
    ]);
    bus.0.resize(65536, 0);
    bus.0[65535] = 42;
    cpu.gpr[6] = 0xaaaaffff;
    cpu.gpr[7] = 0xbbbb0100;
    cpu.gpr[ECX] = 0xcccc0002;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!((cpu.eip, cpu.gpr[6]), (0, 0xaaaa0000));
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.eip, 8);
    assert_eq!(bus.0[256..258], [42, 0x67]);
    assert_eq!((cpu.gpr[7], cpu.gpr[ECX]), (0xbbbb0102, 0xcccc0000));
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!((cpu.eip, cpu.gpr[ECX]), (13, 0xccccffff));
}
#[test]
fn word_call_and_return_with_high_instruction_pointer() {
    let (mut cpu, mut bus, mut cache) = program(&[0x66, 0xc2, 4, 0]);
    bus.0.resize(65536, 0);
    bus.0.extend([0x66, 0xe8, 0xfc, 0xff]);
    cpu.eip = 65536;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!((cpu.eip, cpu.gpr[ESP]), (0, 510));
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!((cpu.eip, cpu.gpr[ESP]), (4, 516));
}
#[test]
fn enter_copies_outer_frames_and_leave_restores_parent() {
    let (mut cpu, mut bus, mut cache) = program(&[0xc8, 16, 0, 0x23, 0xc9]);
    cpu.gpr[5] = 256;
    bus.write32(252, 200).unwrap();
    bus.write32(248, 120).unwrap();
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!((cpu.gpr[5], cpu.gpr[ESP]), (508, 480));
    assert_eq!(
        [496, 500, 504, 508].map(|a| bus.read32(a).unwrap()),
        [508, 120, 200, 256]
    );
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!((cpu.gpr[5], cpu.gpr[ESP]), (256, 512));
    cpu.eip = 0;
    cpu.gpr[5] = 2;
    assert!(cpu.run(&mut bus, &mut cache, 1).is_err());
    assert_eq!((cpu.gpr[5], cpu.gpr[ESP]), (2, 512));
}
#[test]
fn decimal_adjust_packed_and_unpacked_results() {
    let packed = |x: u32| ((x / 10) << 4) | (x % 10);
    for (code, add) in [([0, 0xc8, 0x27], true), ([0x28, 0xc8, 0x2f], false)] {
        let (mut cpu, mut bus, mut cache) = program(&code);
        for a in 0..100 {
            for b in 0..100 {
                cpu.eip = 0;
                cpu.gpr[EAX] = 0x12340000 | packed(a);
                cpu.gpr[ECX] = packed(b);
                cpu.run(&mut bus, &mut cache, 2).unwrap();
                let value = if add { a + b } else { 100 + a - b };
                assert_eq!(cpu.gpr[EAX], 0x12340000 | packed(value % 100));
                assert_eq!(cpu.flags.carry(), if add { value >= 100 } else { a < b });
            }
        }
    }
    let (mut cpu, mut bus, mut cache) = program(&[0xd4, 16, 0xd5, 16, 0xd4, 0]);
    cpu.gpr[EAX] = 0x888800e7;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.gpr[EAX], 0x88880e07);
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(
        cpu.run(&mut bus, &mut cache, 1),
        Err(Fault::Divide { eip: 4 })
    );
    assert_eq!(cpu.gpr[EAX], 0x888800e7);
    for (byte, expected) in [(0x37, 0x0100), (0x3f, 0xff04)] {
        let (mut cpu, mut bus, mut cache) = program(&[byte]);
        cpu.gpr[EAX] = 10;
        cpu.run(&mut bus, &mut cache, 1).unwrap();
        assert_eq!(cpu.gpr[EAX], expected);
        assert_eq!(cpu.flags.materialize() & 0x11, 0x11);
    }
}

#[test]
fn enter_invalidates_an_overlapping_instruction() {
    let (mut cpu, mut bus, mut cache) = program(&[]);
    bus.0.resize(8192, 0);
    bus.0[4096..4101].copy_from_slice(&[0xc8, 0, 0, 0, 0x48]);
    cpu.eip = 4096;
    cpu.gpr[ESP] = 4104;
    cpu.gpr[5] = 0x90909040;
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.gpr[EAX], 1);
}

#[test]
fn descriptor_bases_apply_after_address_wrap_and_survive_restore() {
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 1, 0x15, 100, 0, 0, 0, // lgdt [100]
        0x8e, 0xe8, // mov gs,ax
        0x65, 0x67, 0x8b, 0x48, 4, // mov ecx,gs:[bx+si+4]
        0x65, 0x8d, 0x50, 4, // lea edx,gs:[eax+4]
        0x8c, 0xe8, // mov eax,gs
        0x0f, 0x03, 0xd0, // lsl edx,ax
        0x0f, 0x02, 0xc8, // lar ecx,ax
        0x0f, 0x00, 0xe8, // verw ax
        0x0f, 1, 0x05, 108, 0, 0, 0, // sgdt [108]
        0x0f, 0xa8, 0x0f, 0xa1, // push gs; pop fs
        0x64, 0xa1, 0, 0, 0, 0,
    ]);
    m.write_bytes(100, &[31, 0, 128, 0, 0, 0]).unwrap();
    m.write32(152, 0x010000ff).unwrap();
    m.write32(156, 0x00409300).unwrap();
    m.write32(256, 0xaabbccdd).unwrap();
    c.gpr[EAX] = 24;
    c.gpr[3] = 0xfffc;
    c.run(&mut m, &mut cache, 2).unwrap();
    let mut state = Vec::new();
    use vektor_common::snapshot::{Decoder, Snapshot};
    c.encode(&mut state);
    let mut c = X86Cpu::decode(&mut Decoder::new(&state)).unwrap();
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!(&c.gpr[..3], &[24, 0xaabbccdd, 28]);
    c.run(&mut m, &mut cache, 4).unwrap();
    assert_eq!(&c.gpr[..3], &[24, 0x00409300, 255]);
    assert!(c.flags.condition(4));
    assert_eq!(m.0[100..106], m.0[108..114]);
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.gpr[EAX], c.gpr[ESP], c.fs_base), (0xaabbccdd, 512, 256));
}
#[test]
fn segment_destination_of_strings_and_invalid_load_retry() {
    let (mut c, mut m, mut cache) = program(&[0xc4, 0x3d, 100, 0, 0, 0, 0xa4, 0x8e, 0xd0]);
    c.fs_base = 256;
    m.write32(100, 16).unwrap();
    m.write32(104, 48).unwrap();
    c.gpr[6] = 77;
    m.0[77] = 0x42;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!(m.0[272], 0x42);
    assert!(c.run(&mut m, &mut cache, 1).is_err());
    assert_eq!(c.eip, 7);
    c.gpr[EAX] = 16;
    c.run(&mut m, &mut cache, 1).unwrap();
}
#[test]
fn interrupt_and_trap_gates_save_return_eip_and_restore_if() {
    for attr in [0x8e00, 0x8f00] {
        let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x1d, 100, 0, 0, 0, 0xcc, 0xfa, 0xfb]);
        m.write_bytes(100, &[31, 0, 128, 0, 0, 0]).unwrap();
        m.write32(152, 0x80040).unwrap();
        m.write32(156, attr).unwrap();
        m.0[64] = 0xcf;
        c.gpr[ESP] = 8;
        // The first push fails and the deliberately short IDT has neither
        // a #PF nor a #DF entry. No selector or stack update may leak.
        assert_eq!(
            c.run(&mut m, &mut cache, 2),
            Err(Fault::TripleFault { eip: 7 })
        );
        assert_eq!((c.eip, c.gpr[ESP], c.flags.materialize()), (7, 8, 0x202));
        c.gpr[ESP] = 512;
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (64, 500));
        assert_eq!(
            c.flags.materialize(),
            if attr == 0x8e00 { 2 } else { 0x202 }
        );
        assert_eq!(m.read32(500), Ok(8));
        assert_eq!(m.read32(504), Ok(8));
        assert_eq!(m.read32(508), Ok(0x202));
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!((c.eip, c.gpr[ESP], c.flags.materialize()), (8, 512, 0x202));
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!(c.flags.materialize(), 2);
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!(c.flags.materialize(), 0x202);
    }
}
#[test]
fn divide_invalid_opcode_and_bounds_handlers_resume_at_faulting_pc() {
    for (vector, op) in [
        (0, &[0xf7, 0xf1][..]),
        (5, &[0x62, 5, 92, 0, 0, 0]),
        (6, &[0x0f, 0x0b]),
    ] {
        let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x1d, 100, 0, 0, 0]);
        m.write_bytes(7, op).unwrap();
        m.write_bytes(100, &[55, 0, 128, 0, 0, 0]).unwrap();
        m.write32(128 + vector * 8, 0x80040).unwrap();
        m.write32(132 + vector * 8, 0x8e00).unwrap();
        m.write_bytes(64, &[0x83, 4, 0x24, op.len() as u8, 0xcf])
            .unwrap();
        c.gpr[EAX] = 42;
        c.run(&mut m, &mut cache, 2).unwrap();
        assert_eq!((c.eip, m.read32(500)), (64, Ok(7)));
        c.run(&mut m, &mut cache, 2).unwrap();
        assert_eq!(
            (c.eip, c.gpr[EAX], c.gpr[ESP]),
            (7 + op.len() as u32, 42, 512)
        );
    }
}
#[test]
fn far_calls_save_both_return_words() {
    for code in [&[0x9a, 64, 0, 0, 0, 8, 0][..], &[0xff, 0x1d, 100, 0, 0, 0]] {
        let (mut c, mut m, mut cache) = program(code);
        m.write32(100, 64).unwrap();
        m.write32(104, 8).unwrap();
        m.write_bytes(64, &[0x40, 0xcb]).unwrap();
        c.run(&mut m, &mut cache, 3).unwrap();
        assert_eq!((c.eip, c.gpr[EAX], c.gpr[ESP]), (code.len() as u32, 1, 512));
        assert_eq!(m.read32(508), Ok(8));
    }
}

#[test]
fn task_switched_trap_enters_guest_clts_and_retries() {
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 1, 0x1d, 100, 0, 0, 0, 0x0f, 0x20, 0xc0, 0x83, 0xc8, 8, 0x0f, 0x22,
        0xc0, // CR0.TS
        0xd9, 0xe8,
    ]);
    m.write_bytes(100, &[63, 0, 128, 0, 0, 0]).unwrap();
    m.write32(184, 0x80040).unwrap();
    m.write32(188, 0x8e00).unwrap();
    m.write_bytes(64, &[0x0f, 6, 0xcf]).unwrap();
    c.run(&mut m, &mut cache, 5).unwrap();
    assert_eq!((c.eip, m.read32(500)), (64, Ok(16)));
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, c.gpr[ESP], c.numeric.st(0)), (18, 512, Some(1.)));
}
#[test]
fn debug_and_control_registers_apply_reserved_bit_masks() {
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 0x22, 0xd8, 0x0f, 0x20, 0xda, // mov cr3,eax; mov edx,cr3
        0x0f, 0x23, 0xc0, 0x0f, 0x21, 0xc1, // dr0
        0x0f, 0x23, 0xe8, 0x0f, 0x21, 0xfb, // dr5 alias for dr7
    ]);
    c.gpr[EAX] = 0x12345678;
    c.run(&mut m, &mut cache, 6).unwrap();
    assert_eq!(&c.gpr[1..4], &[0x12345678, 0x12345018, 0x12340678]);
}
#[test]
fn invalid_control_write_pushes_gp_error_code_before_pc() {
    let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x1d, 100, 0, 0, 0, 0x0f, 0x22, 0xe0]);
    m.write_bytes(100, &[111, 0, 128, 0, 0, 0]).unwrap();
    m.write32(232, 0x80040).unwrap();
    m.write32(236, 0x8e00).unwrap();
    c.gpr[EAX] = 1 << 31;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.eip, c.gpr[ESP]), (64, 496));
    assert_eq!((m.read32(496), m.read32(500)), (Ok(0), Ok(7)));
}
#[test]
fn tsc_msr_offset_and_fast_system_call_pair() {
    let (mut c, mut m, mut cache) = program(&[0x0f, 0x30, 0x0f, 0x32, 0x0f, 0x31, 0x0f, 0x35]);
    c.gpr[EAX] = u32::MAX - 1;
    c.gpr[ECX] = 16;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.gpr[EDX], c.gpr[EAX]), (1, 2));
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.gpr[EDX], c.gpr[EAX]), (1, 6));
    for (reg, value) in [(0x174, 8), (0x175, 500), (0x176, 128)] {
        c.eip = 0;
        c.gpr[EAX] = value;
        c.gpr[ECX] = reg;
        c.run(&mut m, &mut cache, 1).unwrap();
    }
    m.write_bytes(64, &[0x8c, 0xc8, 0x0f, 0x34]).unwrap();
    c.eip = 6;
    c.gpr[ECX] = 400;
    c.gpr[EDX] = 64;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.eip, c.gpr[ESP], c.gpr[EAX]), (66, 400, 27));
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!(
        (c.eip, c.gpr[ESP], c.flags.materialize() & 512),
        (128, 500, 0)
    );
}

fn debug_program(instructions: &[u8]) -> (X86Cpu, Flat, BlockCache) {
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 1, 0x1d, 100, 0, 0, 0, // LIDT
        0x0f, 0x23, 0xc0, // MOV DR0,EAX
        0x0f, 0x23, 0xf9, // MOV DR7,ECX
    ]);
    m.write_bytes(13, instructions).unwrap();
    m.write_bytes(100, &[15, 0, 128, 0, 0, 0]).unwrap();
    m.write32(136, 0x80040).unwrap();
    m.write32(140, 0x8e00).unwrap();
    m.write_bytes(64, &[0x0f, 0x21, 0xf2, 0xcf]).unwrap(); // MOV EDX,DR6; IRETD
    c.run(&mut m, &mut cache, 1).unwrap();
    (c, m, cache)
}
#[test]
fn instruction_breakpoint_rf_survives_iret_and_one_instruction() {
    let (mut c, mut m, mut cache) = debug_program(&[0x43, 0xeb, 0xfd]);
    c.gpr[EAX] = 13;
    c.gpr[ECX] = 1;
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!(
        (c.eip, c.gpr[3], m.read32(500), m.read32(508)),
        (64, 0, Ok(13), Ok(0x10202))
    );
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.gpr[EDX] & 15, c.flags.materialize()), (1, 0x10202));
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, c.gpr[3]), (64, 1));
}
#[test]
fn data_breakpoints_use_access_width_and_trap_after_completion() {
    for (ctrl, expected) in [(1, 23), (3, 18), (13, 23)] {
        let (mut c, mut m, mut cache) = debug_program(&[0xa1, 200, 0, 0, 0, 0xa3, 200, 0, 0, 0]);
        c.gpr[EAX] = 203;
        c.gpr[ECX] = (ctrl << 16) | 1;
        m.write32(200, 0xcafebabe).unwrap();
        c.run(&mut m, &mut cache, if expected == 23 { 4 } else { 3 })
            .unwrap();
        assert_eq!(
            (c.eip, c.gpr[EAX], m.read32(500), m.read32(508)),
            (64, 0xcafebabe, Ok(expected), Ok(0x202))
        );
        c.run(&mut m, &mut cache, 2).unwrap();
        assert_eq!((c.eip, c.gpr[EDX] & 15), (expected, 1));
    }
}
#[test]
fn general_detect_traps_before_mov_dr_then_clears_for_handler() {
    let (mut c, mut m, mut cache) = debug_program(&[0x0f, 0x21, 0xfb]);
    c.gpr[ECX] = 0x2000;
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, c.gpr[3], m.read32(500)), (64, 0, Ok(13)));
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, c.gpr[EDX] & 0x2000, c.gpr[3]), (16, 0x2000, 0x400));
}
#[test]
fn popfd_single_step_defers_until_after_mov_ss_shadow() {
    let (mut c, mut m, mut cache) =
        debug_program(&[0x68, 2, 3, 0, 0, 0x9d, 0x8e, 0xd0, 0x43, 0x90]);
    c.gpr[EAX] = 16;
    c.run(&mut m, &mut cache, 6).unwrap();
    assert_eq!(
        (c.eip, c.gpr[3], m.read32(500), m.read32(508)),
        (64, 1, Ok(22), Ok(0x302))
    );
    assert_eq!(c.flags.materialize(), 2);
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!(
        (c.eip, c.gpr[EDX] & 0x4000, m.read32(500)),
        (64, 0x4000, Ok(23))
    );
}
#[test]
fn fetch_page_fault_retries_the_instruction_after_mapping() {
    let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x1d, 100, 0, 0, 0, 0xff, 0xe0]);
    m.write_bytes(100, &[119, 0, 128, 0, 0, 0]).unwrap();
    m.write32(240, 0x80040).unwrap();
    m.write32(244, 0x8e00).unwrap();
    m.write_bytes(64, &[0x59, 0x0f, 0x20, 0xd2, 0xcf]).unwrap();
    c.gpr[EAX] = 512;
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, m.read32(496), m.read32(500)), (64, Ok(0), Ok(512)));
    m.0.push(0x43);
    c.run(&mut m, &mut cache, 4).unwrap();
    assert_eq!((c.eip, c.gpr[EDX], c.gpr[3]), (513, 512, 1));
    assert_eq!(c.flags.debug_bits(), 0);
}

#[test]
fn performance_counters_gate_count_wrap_and_resume() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    // Set up counter 1 before turning on the shared enable bit.
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 0x30, // WRMSR
        0x90, 0x40, 0xeb, 0, // NOP, INC EAX, JMP +0
        0x0f, 0x33, // RDPMC
        0x0f, 0x32, // RDMSR
    ]);
    for (id, v) in [(0xc1, 0xfffffffe), (0x187, 0x020079), (0x186, 0x4200c0)] {
        c.eip = 0;
        c.gpr[EAX] = v;
        c.gpr[ECX] = id;
        c.run(&mut m, &mut cache, 1).unwrap();
    }
    c.run(&mut m, &mut cache, 3).unwrap();
    let mut saved = vec![];
    c.encode(&mut saved);
    let mut decoder = Decoder::new(&saved);
    let mut c = X86Cpu::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    c.gpr[ECX] = 0;
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.gpr[EDX], c.gpr[EAX]), (0, 1));
    c.gpr[ECX] = 0xc2;
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.gpr[EDX], c.gpr[EAX]), (0, 16));
    c.eip = 6;
    c.gpr[ECX] = 2;
    assert_eq!(c.run(&mut m, &mut cache, 1), Err(Fault::Protection(0)));
    assert_eq!(c.eip, 6);
}

#[test]
fn user_time_and_counter_access_require_cr4_permissions() {
    for (op, cr4, ok) in [
        (0x31, 0x604, false),
        (0x31, 0x600, true),
        (0x33, 0x600, false),
        (0x33, 0x700, true),
        (8, 0x600, false),
        (9, 0x600, false),
    ] {
        let (mut c, mut m, mut cache) = program(&[
            0x0f, 0x22, 0xe0, // MOV CR4,EAX
            0x0f, 0x30, // IA32_SYSENTER_CS
            0x0f, 0x35, // SYSEXIT
            0x0f, op,
        ]);
        c.gpr[EAX] = cr4;
        c.run(&mut m, &mut cache, 1).unwrap();
        c.gpr[EAX] = 8;
        c.gpr[ECX] = 0x174;
        c.run(&mut m, &mut cache, 1).unwrap();
        c.gpr[ECX] = 400;
        c.gpr[EDX] = 7;
        c.run(&mut m, &mut cache, 1).unwrap();
        c.gpr[ECX] = 0;
        let result = c.run(&mut m, &mut cache, 1);
        if ok {
            assert!(result.is_ok());
            assert_eq!(c.eip, 9);
        } else {
            assert_eq!(result, Err(Fault::Protection(0)));
            assert_eq!(c.eip, 7);
        }
    }
}

#[test]
fn salc_keeps_flags_and_82_alias_uses_a_byte_immediate() {
    let (mut c, mut m, mut cache) = program(&[0xf9, 0xd6, 0x82, 0xc0, 1, 0xf8, 0xd6]);
    c.gpr[EAX] = 0x12345678;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.gpr[EAX], c.flags.materialize()), (0x123456ff, 0x203));
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!(
        (c.gpr[EAX], c.eip, c.flags.materialize() & 0x41),
        (0x12345600, 5, 0x41)
    );
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!(
        (c.gpr[EAX], c.flags.materialize() & 0x41),
        (0x12345600, 0x40)
    );
}

fn load_gs(instruction: &[u8], limit: u16, rights: u8, big: bool) -> (X86Cpu, Flat, BlockCache) {
    let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x15, 100, 0, 0, 0, 0x8e, 0xe8]);
    m.write_bytes(9, instruction).unwrap();
    m.write_bytes(100, &[31, 0, 128, 0, 0, 0]).unwrap();
    m.write32(152, 0x01000000 | u32::from(limit)).unwrap();
    m.write32(156, (u32::from(rights) << 8) | (u32::from(big) << 22))
        .unwrap();
    c.gpr[EAX] = 24;
    c.run(&mut m, &mut cache, 2).unwrap();
    (c, m, cache)
}

#[test]
fn cached_descriptor_limit_applies_to_last_byte_of_each_operand() {
    for (instruction, len) in [
        (&[0x65, 0xa1, 0, 0, 0, 0][..], 4),            // MOV
        (&[0x65, 0xdb, 0x2d, 0, 0, 0, 0], 10),         // FLD extended
        (&[0x65, 0xdd, 0x35, 0, 0, 0, 0], 108),        // FNSAVE
        (&[0x65, 0x0f, 0x6f, 5, 0, 0, 0, 0], 8),       // MOVQ
        (&[0x65, 0x0f, 0x10, 5, 0, 0, 0, 0], 16),      // MOVUPS
        (&[0x65, 0xf3, 0x0f, 0x10, 5, 0, 0, 0, 0], 4), // MOVSS
        (&[0x65, 0x0f, 0x01, 5, 0, 0, 0, 0], 6),       // SGDT
        (&[0x65, 0x0f, 0xc7, 0x0d, 0, 0, 0, 0], 8),    // CMPXCHG8B
    ] {
        let (mut c, mut m, mut cache) = load_gs(instruction, len - 2, 0x93, true);
        m.write32(152, 0x010000ff).unwrap(); // no reload
        use vektor_common::snapshot::{Decoder, Snapshot};
        let mut bytes = vec![];
        c.encode(&mut bytes);
        c = X86Cpu::decode(&mut Decoder::new(&bytes)).unwrap();
        assert_eq!(
            c.run(&mut m, &mut cache, 1),
            Err(Fault::Protection(0)),
            "{instruction:x?}"
        );
        assert_eq!(c.eip, 9);
        let (mut c, mut m, mut cache) = load_gs(instruction, len - 1, 0x93, true);
        c.run(&mut m, &mut cache, 1).unwrap();
    }
}
#[test]
fn readonly_null_and_expand_down_segments_check_before_data_access() {
    let (mut c, mut m, mut cache) = load_gs(
        &[0x65, 0xa1, 0, 0, 0, 0, 0x65, 0xa3, 4, 0, 0, 0],
        7,
        0x91,
        true,
    );
    m.write32(256, 0xabc).unwrap();
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!(c.gpr[EAX], 0xabc);
    assert_eq!(c.run(&mut m, &mut cache, 1), Err(Fault::Protection(0)));
    assert_eq!(m.read32(260), Ok(0));
    let (mut c, mut m, mut cache) =
        program(&[0x8e, 0xe8, 0x65, 0x8d, 0x40, 4, 0x65, 0xa1, 0, 0, 0, 0]);
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!(c.gpr[EAX], 4);
    assert_eq!(c.run(&mut m, &mut cache, 1), Err(Fault::Protection(0)));
    for (offset, expected) in [
        (7, Err(Fault::Protection(0))),
        (8, Ok(())),
        (0xfffd, Err(Fault::Protection(0))),
    ] {
        let (mut c, mut m, mut cache) = load_gs(&[0x65, 0x8b, 3], 7, 0x97, false);
        c.gpr[3] = offset;
        assert_eq!(c.run(&mut m, &mut cache, 1).map(|_| ()), expected);
    }
}
#[test]
fn repeated_string_fault_keeps_first_untransferred_element() {
    let (mut c, mut m, mut cache) = load_gs(&[0x65, 0xf3, 0xa4], 1, 0x93, true);
    c.gpr[6] = 0;
    c.gpr[7] = 88;
    c.gpr[1] = 3;
    m.write_bytes(256, &[11, 22, 33]).unwrap();
    assert_eq!(c.run(&mut m, &mut cache, 3), Err(Fault::Protection(0)));
    assert_eq!((c.gpr[1], c.gpr[6], c.gpr[7], c.eip), (1, 2, 90, 9));
    assert_eq!(m.0[88..91], [11, 22, 0]);
}

#[test]
fn gate_width_controls_far_calls_and_interrupt_frames() {
    for (gate, extra) in [(0x84, 4), (0x8c, 8)] {
        let (mut c, mut m, mut cache) =
            program(&[0x0f, 1, 0x15, 100, 0, 0, 0, 0x9a, 1, 2, 3, 4, 16, 0]);
        m.write_bytes(100, &[23, 0, 128, 0, 0, 0]).unwrap();
        m.write_bytes(136, &[255, 255, 0, 0, 0, 0x9b, 0xcf, 0])
            .unwrap();
        m.write_bytes(144, &[64, 0, 8, 0, 31, gate, 0, 0]).unwrap();
        m.write_bytes(
            64,
            if gate == 0x84 {
                &[0x66, 0xcb]
            } else {
                &[0xcb][..]
            },
        )
        .unwrap();
        c.run(&mut m, &mut cache, 2).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (64, 512 - extra));
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (14, 512));
    }
    for gate in [0x86, 0x87] {
        let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x1d, 100, 0, 0, 0, 0xcc]);
        m.write_bytes(100, &[31, 0, 128, 0, 0, 0]).unwrap();
        m.write_bytes(152, &[64, 0, 8, 0, 0, gate, 0, 0]).unwrap();
        m.write_bytes(64, &[0x66, 0xcf]).unwrap();
        c.run(&mut m, &mut cache, 2).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (64, 506));
        assert_eq!(c.flags.interrupts(), gate == 0x87);
        assert_eq!(&m.0[506..], &[8, 0, 8, 0, 2, 2]);
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (8, 512));
        assert!(c.flags.interrupts());
    }
}

fn code_segments() -> (X86Cpu, Flat, BlockCache) {
    let (mut cpu, mut mem, mut cache) =
        program(&[0x0f, 1, 0x15, 100, 0, 0, 0, 0xea, 0, 0, 0, 0, 16, 0]);
    mem.write_bytes(100, &[39, 0, 128, 0, 0, 0]).unwrap();
    for (i, base, limit, flags) in [
        (1, 0, 255, 0x40),
        (2, 256, 31, 0),
        (3, 256, 31, 0x40),
        (4, 320, 31, 0x40),
    ] {
        mem.write_bytes(
            128 + i * 8,
            &[limit, 0, base as u8, (base >> 8) as u8, 0, 0x9b, flags, 0],
        )
        .unwrap();
    }
    cpu.run(&mut mem, &mut cache, 2).unwrap();
    assert_eq!(cpu.eip, 0);
    (cpu, mem, cache)
}
#[test]
fn segment_defaults_change_decode_and_relative_addresses_are_offsets() {
    let (mut c, mut m, mut cache) = code_segments();
    m.write_bytes(
        256,
        &[
            0xb8, 0x34, 0x12, 0xeb, 2, // MOV AX,1234h / MOV EAX,02eb1234h
            0xeb, 6, // 32-bit mode jumps to +13
            0xa1, 90, 0, // 16-bit moffs and operand
            0xeb, 8, 0x90, 0xea, 0, 0, 0, 0, 32, 0, // +13: far jump base 320
            0xea, 0, 0, 24, 0, // +20: far jump back to same linear address with D=1
        ],
    )
    .unwrap();
    m.write_bytes(90, &[0xcd, 0xab]).unwrap();
    m.write_bytes(320, &[0x40, 0xeb, 0xfd]).unwrap();
    c.gpr[EAX] = 0xcafe0000;
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, c.gpr[EAX]), (3, 0xcafe1234));
    c.run(&mut m, &mut cache, 4).unwrap();
    assert_eq!((c.eip, c.gpr[EAX]), (0, 0xcafeabcd));
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, c.gpr[EAX]), (5, 0x02eb1234));
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, c.gpr[EAX]), (1, 0x02eb1235));
    c.run(&mut m, &mut cache, 8).unwrap();
    assert_eq!(c.gpr[EAX], 0x02eb1239);
}
#[test]
fn segment_limit_checks_fetch_and_branch_targets_before_stack_changes() {
    let (mut c, mut m, mut cache) = code_segments();
    for (offset, code) in [
        (30, &[0xb8, 0, 0][..]),    // truncated immediate
        (0, &[0xe8, 29, 0]),        // near CALL to limit+1
        (0, &[0x9a, 32, 0, 24, 0]), // far CALL past descriptor limit
        (0, &[0xeb, 30]),           // short JMP
        (0, &[0xc3]),               // RET
    ] {
        m.write_bytes(256 + offset, code).unwrap();
        c.gpr[ESP] = 480;
        m.write32(480, 32).unwrap();
        c.eip = offset;
        assert_eq!(c.run(&mut m, &mut cache, 1), Err(Fault::Protection(0)));
        assert_eq!((c.eip, c.gpr[ESP]), (offset, 480));
    }
}
#[test]
fn short_code_accepts_32bit_overrides_and_far_return_to_original_segment() {
    let (mut c, mut m, mut cache) = code_segments();
    m.write_bytes(256, &[0x66, 0x67, 0xa1, 90, 0, 0, 0, 0x66, 0xcb])
        .unwrap();
    m.write32(90, 0x12345678).unwrap();
    m.write32(504, 14).unwrap();
    m.write32(508, 8).unwrap();
    m.0[14] = 0x40;
    c.gpr[ESP] = 504;
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, c.gpr[ESP], c.gpr[EAX]), (15, 512, 0x12345679));
}

fn segmented_stack(code: &[u8], big: bool) -> (X86Cpu, Flat, BlockCache) {
    let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x15, 100, 0, 0, 0, 0x8e, 0xd0]); // LGDT, MOV SS, AX
    m.write_bytes(9, code).unwrap();
    m.write_bytes(100, &[23, 0, 128, 0, 0, 0]).unwrap();
    m.write_bytes(136, &[255, 255, 0, 0, 0, 0x9b, 0xcf, 0])
        .unwrap();
    m.write_bytes(144, &[127, 0, 0, 1, 0, 0x93, if big { 0x40 } else { 0 }, 0])
        .unwrap();
    c.gpr[ESP] = if big { 128 } else { 0xabcd0080 };
    c.gpr[EAX] = 16;
    c.run(&mut m, &mut cache, 2).unwrap();
    (c, m, cache)
}

#[test]
fn stack_segment_base_and_pointer_size_are_independent_of_operand_width() {
    for big in [true, false] {
        let (mut c, mut m, mut cache) = segmented_stack(
            &[
                0x68, 0x78, 0x56, 0x34, 0x12, 0x59, // push imm, pop ECX
                0x66, 0x51, 0x66, 0x5a, // push CX, pop DX
                0x60, 0x31, 0xc9, 0x61, // save registers, clear ECX, restore
                0x9c, 0x9d, // flags
                0x9a, 64, 0, 0, 0, 8, 0, // far call to RETF
            ],
            big,
        );
        m.0[64] = 0xcb;
        let sp = c.gpr[ESP];
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!(m.read32(380), Ok(0x12345678));
        assert_eq!(c.gpr[ESP], sp - 4);
        c.run(&mut m, &mut cache, 8).unwrap();
        assert_eq!(
            (c.gpr[ECX], c.gpr[EDX], c.gpr[ESP]),
            (0x12345678, 0x5678, sp)
        );
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (64, sp - 8));
        assert_eq!(m.read32(376), Ok(32));
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (32, sp));
    }
}
#[test]
fn stack_segment_fault_restarts_without_accessing_a_flat_alias() {
    for (op, sp) in [
        (&[0x50][..], 2),
        (&[0x59][..], 126),
        (&[0x60][..], 16),
        (&[0xe8, 0, 0, 0, 0][..], 3),
    ] {
        let (mut c, mut m, mut cache) = segmented_stack(op, false);
        c.gpr[ESP] = 0xcafe0000 | sp;
        let before = m.0.clone();
        let regs = c.gpr;
        assert_eq!(
            c.run(&mut m, &mut cache, 1),
            Err(Fault::Segment {
                vector: 12,
                code: 0
            })
        );
        assert_eq!((c.eip, c.gpr), (9, regs));
        assert_eq!(m.0, before);
    }
}

#[test]
fn failed_call_gate_stack_switch_restores_hidden_stack_before_retry() {
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 1, 0x15, 100, 0, 0, 0, 0x0f, 0, 0xd8, 0xcf, // LGDT, LTR, IRET
    ]);
    m.write_bytes(100, &[55, 0, 128, 0, 0, 0]).unwrap();
    for (i, descriptor) in [
        [255, 255, 0, 0, 0, 0x9b, 0xcf, 0], // kernel CS
        [63, 0, 48, 1, 0, 0x93, 0x40, 0],   // stack base 304
        [255, 255, 0, 0, 0, 0xfb, 0xcf, 0], // user CS
        [63, 0, 112, 1, 0, 0xf3, 0x40, 0],  // stack base 368
        [103, 0, 192, 0, 0, 0x89, 0, 0],    // TSS
        [80, 0, 8, 0, 0, 0xec, 0, 0],       // DPL 3 call gate
    ]
    .into_iter()
    .enumerate()
    {
        m.write_bytes(136 + i as u32 * 8, &descriptor).unwrap();
    }
    m.write32(196, 80).unwrap(); // too high for the kernel stack
    m.write32(200, 16).unwrap();
    m.write_bytes(
        480,
        [32u32, 27, 0x202, 64, 35]
            .map(u32::to_le_bytes)
            .as_flattened(),
    )
    .unwrap();
    m.write_bytes(32, &[0x9a, 0, 0, 0, 0, 51, 0]).unwrap();
    m.0[80] = 0xcb;
    c.gpr[EAX] = 40;
    c.gpr[ESP] = 480;
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!(
        c.run(&mut m, &mut cache, 1),
        Err(Fault::Segment {
            vector: 12,
            code: 0
        })
    );
    assert_eq!((c.eip, c.gpr[ESP]), (32, 64));
    assert_eq!(c.stack_address(60, 4, true), Ok(428));
    assert_eq!(&m.0[304..432], &[0; 128]);
    m.write32(196, 64).unwrap();
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, c.gpr[ESP]), (80, 48));
    assert_eq!(
        &m.0[352..368],
        [39u32, 27, 64, 35].map(u32::to_le_bytes).as_flattened()
    );
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, c.gpr[ESP]), (39, 64));
    assert_eq!(c.stack_address(60, 4, true), Ok(428));
}

fn hardware_tasks(transfer: &[u8]) -> (X86Cpu, Flat, BlockCache) {
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 1, 0x15, 100, 0, 0, 0, // LGDT
        0x0f, 0, 0xd8, // LTR AX
        0x8e, 0xe1, // MOV FS,CX (null)
    ]);
    m.write_bytes(12, transfer).unwrap();
    m.write_bytes(100, &[47, 0, 128, 0, 0, 0]).unwrap();
    for (i, desc) in [
        [255, 255, 0, 0, 0, 0x9b, 0xcf, 0], // CS
        [255, 255, 0, 0, 0, 0x93, 0xcf, 0], // data and stack
        [103, 0, 192, 0, 0, 0x89, 0, 0],    // task 1
        [103, 0, 48, 1, 0, 0x89, 0, 0],     // task 2
        [0, 0, 32, 0, 0, 0x85, 0, 0],       // task gate to task 2
    ]
    .into_iter()
    .enumerate()
    {
        m.write_bytes(136 + i as u32 * 8, &desc).unwrap();
    }
    for (at, val) in [
        (32, 64),
        (36, 0x202),
        (40, 0x11223344),
        (56, 448),
        (72, 16),
        (76, 8),
        (80, 16),
        (84, 16),
    ] {
        m.write32(304 + at, val).unwrap();
    }
    m.write_bytes(
        64,
        &[
            0x9c, 0x5b, // PUSHFD, POP EBX
            0x0f, 0x20, 0xc1, // MOV ECX,CR0
            0x0f, 0, 0xca, // STR DX
            0xcf, // IRETD
        ],
    )
    .unwrap();
    c.gpr[EAX] = 24;
    c.gpr[EDX] = 0x55667788;
    c.run(&mut m, &mut cache, 3).unwrap();
    (c, m, cache)
}
#[test]
fn hardware_call_and_task_gate_save_dynamic_state_and_return_via_backlink() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    for selector in [32, 40] {
        let (mut c, mut m, mut cache) = hardware_tasks(&[0x9a, 0, 0, 0, 0, selector, 0]);
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!((c.eip, c.gpr[EAX], c.gpr[ESP]), (64, 0x11223344, 448));
        assert_eq!(m.read32(192 + 32), Ok(19));
        assert_eq!(m.read32(192 + 48), Ok(0x55667788));
        assert_eq!(m.read32(304), Ok(24));
        assert_eq!((m.0[157], m.0[165]), (0x8b, 0x8b));
        let mut state = vec![];
        c.encode(&mut state);
        let mut c = X86Cpu::decode(&mut Decoder::new(&state)).unwrap();
        c.run(&mut m, &mut cache, 4).unwrap();
        assert_eq!(
            (c.eip, c.gpr[3], c.gpr[ECX] & 8, c.gpr[EDX]),
            (72, 0x4202, 8, 32)
        );
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!(
            (c.eip, c.gpr[EAX], c.gpr[EDX], c.gpr[ESP]),
            (19, 24, 0x55667788, 512)
        );
        assert_eq!((m.0[157], m.0[165]), (0x8b, 0x89));
        assert_eq!(m.read32(304 + 32), Ok(73));
        assert_eq!(m.read32(304 + 36).unwrap() & 0x4000, 0);
    }
}
#[test]
fn task_jump_releases_old_descriptor_without_nesting() {
    let (mut c, mut m, mut cache) = hardware_tasks(&[0xea, 0, 0, 0, 0, 32, 0]);
    m.write_bytes(64, &[0xea, 0, 0, 0, 0, 24, 0]).unwrap();
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!(c.flags.materialize() & 0x4000, 0);
    assert_eq!((m.0[157], m.0[165]), (0x89, 0x8b));
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, m.0[157], m.0[165]), (19, 0x8b, 0x89));
}
#[test]
fn invalid_incoming_ss_does_not_commit_a_switch() {
    let (mut c, mut m, mut cache) = hardware_tasks(&[0x9a, 0, 0, 0, 0, 32, 0]);
    m.write32(304 + 80, 8).unwrap();
    let before = m.0.clone();
    assert_eq!(
        c.run(&mut m, &mut cache, 1),
        Err(Fault::Segment {
            vector: 10,
            code: 8
        })
    );
    assert_eq!(m.0, before);
    assert_eq!((c.eip, c.gpr[EAX], c.gpr[ESP]), (12, 24, 512));
}
#[test]
fn interrupt_task_gate_uses_the_next_pc_for_software_interrupts() {
    let (mut c, mut m, mut cache) = hardware_tasks(&[0x0f, 1, 0x1d, 108, 0, 0, 0, 0xcc]);
    m.write_bytes(108, &[31, 0, 192, 1, 0, 0]).unwrap();
    m.write_bytes(472, &[0, 0, 32, 0, 0, 0x85, 0, 0]).unwrap();
    m.0[64] = 0xcf;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!(c.eip, 64);
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!(c.eip, 20);
}

#[test]
fn incoming_task_debug_bit_traps_before_first_instruction_even_after_restore() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    let (mut c, mut m, mut cache) =
        hardware_tasks(&[0x0f, 1, 0x1d, 108, 0, 0, 0, 0x9a, 0, 0, 0, 0, 32, 0]);
    m.write_bytes(108, &[15, 0, 192, 1, 0, 0]).unwrap();
    m.write_bytes(456, &[80, 0, 8, 0, 0, 0x8e, 0, 0]).unwrap();
    m.write_bytes(80, &[0x0f, 0x21, 0xf1, 0xcf]).unwrap(); // MOV ECX,DR6; IRET
    m.write32(304 + 36, 2).unwrap();
    m.0[404] = 1;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.eip, c.gpr[ESP]), (64, 448));
    let mut state = vec![];
    c.encode(&mut state);
    let mut c = X86Cpu::decode(&mut Decoder::new(&state)).unwrap();
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, c.gpr[ESP]), (80, 436));
    assert_eq!(m.read32(436), Ok(64));
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.eip, c.gpr[ECX] & 0x8000), (64, 0x8000));
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!(c.eip, 65);
}

#[test]
fn nested_286_task_uses_word_slots_without_overwriting_adjacent_data() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    let (mut c, mut m, mut cache) = hardware_tasks(&[0x9a, 0, 0, 0, 0, 32, 0]);
    m.write_bytes(160, &[43, 0, 48, 1, 0, 0x81, 0, 0]).unwrap();
    m.write_bytes(304, &[0; 44]).unwrap();
    m.write_bytes(
        318,
        [
            64u16, 0x202, 0x5678, 0, 1, 2, 448, 0, 0, 0, 16, 8, 16, 16, 0,
        ]
        .map(u16::to_le_bytes)
        .as_flattened(),
    )
    .unwrap();
    m.write_bytes(348, &[0x5a; 60]).unwrap();
    m.write_bytes(64, &[0x66, 0x40, 0xcf]).unwrap();
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, c.gpr[EAX], m.0[165]), (64, 0xffff5678, 0x83));
    let mut state = vec![];
    c.encode(&mut state);
    let mut c = X86Cpu::decode(&mut Decoder::new(&state)).unwrap();
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.eip, c.gpr[EAX], m.0[165]), (19, 24, 0x81));
    assert_eq!(&m.0[318..324], &[67, 0, 2, 2, 0x79, 0x56]);
    assert_eq!(&m.0[348..408], &[0x5a; 60]);
}

fn virtual_guest(code: &[u8], flags: u32, vme: bool) -> (X86Cpu, Flat, BlockCache) {
    let (mut c, mut m, mut cache) = hardware_tasks(&[
        0x0f, 1, 0x1d, 108, 0, 0, 0, // LIDT
        0x0f, 0x22, 0xe0, // MOV CR4,EAX
        0xcf, // IRETD
    ]);
    c.gpr[EAX] = 0x600 | u32::from(vme);
    c.gpr[ESP] = 464;
    m.write_bytes(108, &[127, 0, 48, 1, 0, 0]).unwrap();
    m.write32(196, 464).unwrap();
    m.write32(200, 16).unwrap();
    m.write_bytes(294, &104u16.to_le_bytes()).unwrap();
    m.write_bytes(
        464,
        [0u32, 4, flags | 0x20002, 64, 16, 17, 18, 19, 20]
            .map(u32::to_le_bytes)
            .as_flattened(),
    )
    .unwrap();
    for vector in [3, 6, 13] {
        m.write32(304 + vector * 8, 0x80050).unwrap();
        m.write32(308 + vector * 8, 0xee00).unwrap();
    }
    m.write_bytes(64, code).unwrap();
    m.write_bytes(80, &[0xcf]).unwrap();
    c.run(&mut m, &mut cache, 3).unwrap();
    assert_eq!((c.eip, c.gpr[ESP], c.fs_base), (0, 64, 304));
    (c, m, cache)
}

#[test]
fn virtual_interrupt_roundtrip_preserves_paragraphs_across_kernel_stack_switch() {
    let (mut c, mut m, mut cache) = virtual_guest(
        &[0xcc, 0xb8, 0xcd, 0xab, 0xa3, 2, 0, 0x8e, 0xd9, 0xa3, 6, 0],
        0x3200,
        false,
    );
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.eip, c.gpr[ESP], c.fs_base), (80, 428, 0));
    for (i, n) in [1, 4, 0x23202, 64, 16, 17, 18, 19, 20]
        .into_iter()
        .enumerate()
    {
        assert_eq!(m.read32(428 + 4 * i as u32), Ok(n));
    }
    c.run(&mut m, &mut cache, 5).unwrap();
    assert_eq!((c.eip, c.gpr[ESP], c.fs_base), (12, 64, 304));
    assert_eq!(&m.0[290..292], &[0xcd, 0xab]);
    assert_eq!(&m.0[6..8], &[0xcd, 0xab]); // DS=0 remains valid
}

#[test]
fn virtual_interrupt_extensions_redirect_int_and_virtualize_the_interrupt_flag() {
    let (mut c, mut m, mut cache) =
        virtual_guest(&[0xfb, 0xcd, 8, 0x9c, 0x59, 0xfa, 0x9c, 0x5b], 0, true);
    m.write32(32, 0x60000).unwrap();
    m.write_bytes(96, &[0xcf]).unwrap();
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.eip, c.gpr[ESP]), (0, 58));
    assert_eq!(&m.0[314..320], &[3, 0, 4, 0, 2, 0x32]);
    assert_eq!(c.flags.materialize() & 0x80200, 0);
    c.run(&mut m, &mut cache, 6).unwrap();
    assert_eq!((c.eip, c.gpr[ESP]), (8, 64));
    assert_eq!((c.gpr[1], c.gpr[3]), (0x3202, 0x3002));
}

#[test]
fn virtual_privilege_checks_apply_even_with_zero_cs_rpl() {
    for (code, vme, flags) in [
        (&[0xfa][..], false, 0),
        (&[0xfb], true, 1 << 20),
        (&[0xcd, 8], true, 0),
        (&[0x66, 0x9c], true, 0),
        (&[0xe4, 0], false, 0x3000),
        (&[0xf4], false, 0x3000),
    ] {
        let (mut c, mut m, mut cache) = virtual_guest(code, flags, vme);
        m.write_bytes(265, &[1]).unwrap();
        c.run(&mut m, &mut cache, 1).unwrap();
        assert_eq!(
            (c.eip, c.gpr[ESP], m.read32(424)),
            (80, 424, Ok(0)),
            "{code:x?}"
        );
        assert_eq!(m.read32(428), Ok(0));
    }
}
#[test]
fn task_jump_accepts_virtual_segments_outside_the_gdt() {
    let (mut c, mut m, mut cache) = hardware_tasks(&[0xea, 0, 0, 0, 0, 32, 0]);
    for (off, n) in [(32, 0), (36, 0x23202), (76, 4), (80, 0), (84, 0), (88, 10)] {
        m.write32(304 + off, n).unwrap();
    }
    m.write_bytes(64, &[0x9a, 0, 0, 5, 0, 0x40]).unwrap();
    m.write_bytes(80, &[0xcb]).unwrap();
    c.run(&mut m, &mut cache, 4).unwrap();
    assert_eq!(
        (c.eip, c.gpr[EAX], c.gpr[ESP], c.fs_base),
        (6, 0x11223345, 448, 160)
    );
}

#[test]
fn nested_fault_delivery_distinguishes_benign_and_contributory_events() {
    for (code, handler, error) in [
        (&[0x0f, 0x0b][..], 64, 6 * 8 + 3), // #UD with a missing IDT entry becomes #GP(EXT|IDT|6<<3)
        (&[0xf7, 0xf1], 80, 0),             // #DE then #GP
        (&[0xa1, 0, 2, 0, 0], 80, 0),       // #PF then #GP
    ] {
        let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x1d, 100, 0, 0, 0]);
        m.write_bytes(7, code).unwrap();
        m.write_bytes(100, &[119, 0, 128, 0, 0, 0]).unwrap();
        for (vector, entry) in [(13, 64), (8, 80)] {
            m.write32(128 + vector * 8, 0x80000 + entry).unwrap();
            m.write32(132 + vector * 8, 0x8e00).unwrap();
        }
        c.run(&mut m, &mut cache, 2).unwrap();
        assert_eq!((c.eip, c.gpr[ESP]), (handler, 496));
        assert_eq!((m.read32(496), m.read32(500)), (Ok(error), Ok(7)));
    }
}

#[test]
fn page_fault_in_gp_descriptor_lookup_is_recoverable() {
    let (mut c, mut m, mut cache) = program(&[
        0x0f, 1, 0x1d, 100, 0, 0, 0, // LIDT
        0x0f, 1, 0x15, 108, 0, 0, 0, // LGDT
        0x0f, 0, 0xd8, // LTR with a null selector
    ]);
    m.write_bytes(100, &[119, 0, 128, 0, 0, 0]).unwrap();
    m.write_bytes(108, &[63, 0, 224, 1, 0, 0]).unwrap();
    m.write_bytes(488, &[255, 255, 0, 0, 0, 0x9b, 0xcf, 0])
        .unwrap();
    m.write32(232, 0x280050).unwrap(); // descriptor at 520, beyond the mapped memory
    m.write32(236, 0x8e00).unwrap();
    m.write32(240, 0x80040).unwrap();
    m.write32(244, 0x8e00).unwrap();
    m.write_bytes(64, &[0x0f, 0x20, 0xd2]).unwrap(); // read CR2
    c.gpr[ESP] = 448;
    c.run(&mut m, &mut cache, 4).unwrap();
    assert_eq!((c.eip, c.gpr[EDX], m.read32(436)), (67, 520, Ok(14)));
}

#[test]
fn invalid_system_selectors_report_precise_guest_exceptions() {
    for (access, code, expected) in [
        (
            0x09,
            0xd8,
            Fault::Segment {
                vector: 11,
                code: 8,
            },
        ),
        (
            0x02,
            0xd0,
            Fault::Segment {
                vector: 11,
                code: 8,
            },
        ),
        (0x8b, 0xd8, Fault::Protection(8)),
        (0x89, 0xd0, Fault::Protection(8)),
    ] {
        let (mut c, mut m, mut cache) = program(&[0x0f, 1, 0x15, 100, 0, 0, 0, 0x0f, 0, code]);
        m.write_bytes(100, &[15, 0, 128, 0, 0, 0]).unwrap();
        m.write_bytes(136, &[103, 0, 192, 0, 0, access, 0, 0])
            .unwrap();
        c.gpr[EAX] = 11;
        assert_eq!(c.run(&mut m, &mut cache, 2), Err(expected));
        assert_eq!((c.eip, m.0[141]), (7, access));
    }
}

#[test]
fn power_on_ratio_is_visible_to_guest_clock_calibration_and_read_only() {
    let (mut c, mut m, mut cache) = program(&[0x0f, 0x32, 0x0f, 0x30]);
    c.gpr[ECX] = 0x2a;
    c.run(&mut m, &mut cache, 1).unwrap();
    assert_eq!((c.gpr[EAX] >> 22 & 0x2f, c.gpr[EDX]), (4, 0));
    assert_eq!(c.run(&mut m, &mut cache, 1), Err(Fault::Protection(0)));
}

#[test]
fn short_segments_preserve_mmx_sse_and_cmpxchg8b_widths() {
    let (mut c, mut m, mut cache) = code_segments();
    m.write_bytes(
        256,
        &[
            0x0f, 0x6e, 0xc0, // movd mm0,eax
            0x0f, 0xfe, 0xc0, // paddd mm0,mm0
            0x0f, 0x7e, 0xc2, // movd edx,mm0
            0x0f, 0x77, // emms
            0x0f, 0x10, 0x06, 0x60, 1, // movups xmm0,[160h]
            0xf3, 0x0f, 0x58, 0xc0, // addss xmm0,xmm0
            0x0f, 0x11, 0x06, 0x70, 1, // movups [170h],xmm0
            0xf0, 0x0f, 0xc7, 0x0e, 0x80, 1, // lock cmpxchg8b [180h]
        ],
    )
    .unwrap();
    c.gpr[EAX] = 0x10203456;
    c.gpr[3] = 0x12131415;
    c.gpr[ECX] = 0x89abcdef;
    m.write_bytes(
        0x160,
        [1f32.to_bits(), 2, 3, 4]
            .map(u32::to_le_bytes)
            .as_flattened(),
    )
    .unwrap();
    m.write32(0x180, c.gpr[EAX]).unwrap();
    m.write32(0x184, c.gpr[EAX] * 2).unwrap();
    c.run(&mut m, &mut cache, 8).unwrap();
    assert_eq!(c.gpr[EDX], 0x204068ac);
    assert_eq!(m.read32(0x170), Ok(2f32.to_bits()));
    assert_eq!(m.read32(0x17c), Ok(4));
    assert_eq!(m.read32(0x180), Ok(0x12131415));
    assert_eq!(m.read32(0x184), Ok(0x89abcdef));
    assert_eq!(c.eip, 31);
}

#[test]
fn repne_copy_ignores_zero_and_rep_ret_consumes_one_return_address() {
    let (mut c, mut m, mut cache) = program(&[0xf2, 0xa4, 0xf3, 0xc3]);
    c.gpr[ECX] = 3;
    c.gpr[6] = 128;
    c.gpr[7] = 160;
    c.gpr[ESP] = 480;
    m.write_bytes(128, &[3, 4, 5]).unwrap();
    m.write32(480, 50).unwrap();
    c.run(&mut m, &mut cache, 4).unwrap();
    assert_eq!(&m.0[160..163], &[3, 4, 5]);
    assert_eq!((c.gpr[ECX], c.eip, c.gpr[ESP]), (0, 50, 484));
}

#[test]
fn real_mode_vector_saves_a_word_frame_and_restores_if() {
    let mut m = Flat(vec![0; 1024], 0);
    m.write32(0x80, 0x00130010).unwrap();
    m.write_bytes(256, &[0xfb, 0xcd, 0x20, 0xf4]).unwrap();
    m.write_bytes(
        320,
        &[
            0xb8, 0xde, 0xc0, // mov ax,0xc0de
            0x2e, 0xa3, 0x20, 0, // mov cs:[20h],ax
            0xcf,
        ],
    )
    .unwrap();
    let mut c = X86Cpu::real_mode(0x0f, 0x10, 0x20, 0x100);
    c.gpr[ESP] |= 0x12340000;
    let mut cache = BlockCache::new(vec![]);
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!(c.gpr[ESP], 0x123400fa);
    assert_eq!(&m.0[0x2fa..0x300], &[0x13, 0, 0x0f, 0, 2, 2]);
    assert!(!c.flags.interrupts());
    c.run(&mut m, &mut cache, 4).unwrap();
    assert!(c.halted() && c.flags.interrupts());
    assert_eq!(c.eip, 0x14);
    assert_eq!(c.gpr[ESP], 0x12340100);
    assert_eq!(&m.0[0x150..0x152], &[0xde, 0xc0]);
}

#[test]
fn protected_mode_entry_loads_code_defaults_and_disallows_paging_without_pe() {
    let mut m = Flat(vec![0; 1024], 0);
    m.write_bytes(
        256,
        &[
            0x0f, 1, 0x16, 0x70, 0, // lgdt [70h]
            0xb8, 1, 0, 0x0f, 1, 0xf0, // lmsw ax
            0xea, 0x40, 1, 8, 0, // jmp 8:140h
        ],
    )
    .unwrap();
    m.write_bytes(0x70, &[15, 0, 128, 0, 0, 0]).unwrap();
    m.write_bytes(0x88, &[255, 255, 0, 0, 0, 0x9b, 0xcf, 0])
        .unwrap();
    m.write_bytes(320, &[0xb8, 0, 0, 0, 0x80, 0x0f, 0x22, 0xc0])
        .unwrap();
    let mut c = X86Cpu::real_mode(0x10, 0, 0, 0x100);
    let mut cache = BlockCache::new(vec![]);
    c.run(&mut m, &mut cache, 5).unwrap();
    assert!(!c.real());
    assert_eq!((c.eip, c.gpr[EAX]), (325, 0x80000000));
    // PG=1 with PE=0 raises #GP. The real mode IVT is not a valid
    // protected IDT, so the nested fault becomes a triple fault.
    assert_eq!(
        c.run(&mut m, &mut cache, 1),
        Err(Fault::TripleFault { eip: 325 })
    );
}

#[test]
fn double_shifts_beyond_word_size_repeat_source_on_both_sides() {
    let (mut c, mut m, mut cache) =
        program(&[0x66, 0x0f, 0xa4, 0xd0, 25, 0x66, 0x0f, 0xac, 0xd1, 25]);
    c.gpr[EAX] = 0xff009474;
    c.gpr[ECX] = 0xaabb9474;
    c.gpr[EDX] = 0x1140;
    c.run(&mut m, &mut cache, 2).unwrap();
    assert_eq!((c.gpr[EAX], c.gpr[ECX]), (0xff008022, 0xaabba008));
}
