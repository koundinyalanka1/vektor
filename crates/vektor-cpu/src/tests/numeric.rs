use super::{BlockCache, Bus, EAX, ECX, Exit, Fault, Flat, X86Cpu};

fn program(bytes: &[u8]) -> (X86Cpu, Flat, BlockCache) {
    let mut bus = Flat(vec![0; 512], 0);
    bus.0[..bytes.len()].copy_from_slice(bytes);
    let mut cpu = X86Cpu::default();
    cpu.gpr[3] = 256; // EBX points at the data area.
    (cpu, bus, BlockCache::new(vec![]))
}

#[test]
fn x87_stack_arithmetic_status_and_pop() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0xdb, 0x03, // FILD dword [ebx] = 9
        0xd9, 0xfa, // FSQRT
        0xd9, 0xe8, // FLD1
        0xde, 0xe9, // FSUBP st(1),st(0) = 2
        0xdf, 0xe0, // FNSTSW ax
        0xd9, 0xc0, // FLD st(0)
        0xde, 0xc9, // FMULP = 4
        0xdd, 0x5b, 8, // FSTP qword [ebx+8]
    ]);
    bus.write32(256, 9).unwrap();
    cpu.gpr[EAX] = 0xabcd_ffff;
    assert_eq!(cpu.run(&mut bus, &mut cache, 5), Ok((5, Exit::Budget)));
    assert_eq!(cpu.gpr[EAX], 0xabcd_3800);
    assert_eq!(cpu.numeric.st(0), Some(2.));
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!(cpu.numeric.st(0), None);
    assert_eq!(cpu.numeric.status_word(), 0);
    assert_eq!(bus.0[264..272], 4.0f64.to_le_bytes());
}

#[test]
fn x87_fist_respects_rounding_mode_and_indefinite_value() {
    for (mode, expected) in [-2i32, -3, -2, -2].into_iter().enumerate() {
        let (mut cpu, mut bus, mut cache) = program(&[
            0xd9, 0x2b, // FLDCW
            0xdd, 0x43, 8, 0xdb, 0x5b, 16, // FLD and FISTP
            0xd9, 0x43, 20, 0xdb, 0x5b, 24,
        ]);
        bus.write32(256, 0x037f | ((mode as u32) << 10)).unwrap();
        bus.write_bytes(264, &(-2.5f64).to_le_bytes()).unwrap();
        bus.write32(276, f32::NAN.to_bits()).unwrap();
        cpu.run(&mut bus, &mut cache, 5).unwrap();
        assert_eq!(bus.read32(272), Ok(expected as u32));
        assert_eq!(bus.read32(280), Ok(0x8000_0000));
    }
}

#[test]
fn x87_faulting_store_retries_without_losing_top() {
    let (mut cpu, mut bus, mut cache) = program(&[0xd9, 0xe8, 0xdd, 0x1b]);
    cpu.gpr[3] = 508;
    assert_eq!(cpu.run(&mut bus, &mut cache, 2), Err(Fault::Write(508)));
    assert_eq!((cpu.eip, cpu.numeric.st(0)), (2, Some(1.)));
    cpu.gpr[3] = 504;
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.numeric.st(0), None);
    assert_eq!(bus.0[504..], 1f64.to_le_bytes());
}

#[test]
fn x87_full_stack_and_mmx_transition() {
    let (mut cpu, mut bus, mut cache) = program(&[0xd9, 0xe8].repeat(9));
    cpu.run(&mut bus, &mut cache, 9).unwrap();
    assert_eq!(cpu.eip, 18);
    assert_eq!(cpu.numeric.status_word() & 0x3a41, 0x3a41);
    assert!(cpu.numeric.st(0).unwrap().is_nan());
    assert_eq!(cpu.numeric.st(1), Some(1.));
    let (mut cpu, mut bus, mut cache) = program(&[
        0xd9, 0xe8, // FLD1 writes physical slot 7
        0x0f, 0x7f, 0x3b, // MOVQ [ebx], mm7
        0x0f, 0x77, // EMMS
        0xd9, 0xee, // FLDZ
    ]);
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(bus.0[256..264], (1u64 << 63).to_le_bytes());
    assert_eq!(cpu.numeric.st(0), None);
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.numeric.st(0), Some(0.));
    assert_eq!(cpu.numeric.st(1), None);
}

#[test]
fn mmx_saturation_comparison_and_lane_order() {
    for (operation, expected) in [
        (0xfc, [0, 0x80, 0x7f, 0x02]),  // PADDB
        (0xdc, [255, 0x80, 255, 0x02]), // PADDUSB
        (0xec, [0, 0x7f, 0x80, 0x02]),  // PADDSB
        (0x64, [0, 255, 0, 0]),         // PCMPGTB
        (0x74, [0, 0, 0, 255]),         // PCMPEQB
    ] {
        let (mut cpu, mut bus, mut cache) = program(&[
            0x0f, 0x6e, 0xc0, // MOVD mm0,eax
            0x0f, operation, 0x03, 0x0f, 0x7e, 0xc1, // MOVD ecx,mm0
        ]);
        cpu.gpr[EAX] = u32::from_le_bytes([0xff, 0x7f, 0x80, 1]);
        bus.write_bytes(256, &[1, 1, 0xff, 1]).unwrap();
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        assert_eq!(cpu.gpr[ECX].to_le_bytes(), expected);
    }
}

#[test]
fn packed_single_shuffle_and_scalar_lane_rules() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x0f, 0x10, 0x43, 1, // MOVUPS
        0x0f, 0x58, 0xc0, // ADDPS
        0x0f, 0xc6, 0xc0, 0x1b, // SHUFPS reverse
        0xf3, 0x0f, 0x10, 0xc1, // MOVSS xmm0,xmm1
        0xf3, 0x0f, 0x59, 0xc0, // MULSS
        0xf3, 0x0f, 0x10, 0x03, // MOVSS xmm0,[ebx]
    ]);
    for (i, x) in [1f32, 2., 3., 4.].into_iter().enumerate() {
        bus.write32(257 + i as u32 * 4, x.to_bits()).unwrap();
    }
    cpu.numeric.xmm[1] = [3f32.to_bits(); 4];
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!(cpu.numeric.xmm[0].map(f32::from_bits), [8., 6., 4., 2.]);
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.numeric.xmm[0].map(f32::from_bits), [9., 6., 4., 2.]);
    cpu.gpr[3] = 508;
    bus.write32(508, 0x8000_0000).unwrap();
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.numeric.xmm[0], [0x8000_0000, 0, 0, 0]);
}

#[test]
fn sse_comparison_replaces_pending_flags_and_preserves_zero_sign() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x31, 0xc0, // XOR eax,eax sets lazy flags
        0x0f, 0x2e, 0xc1, // UCOMISS, unordered
        0x0f, 0x5d, 0xc1, // MINPS
        0x0f, 0x50, 0xc0, // MOVMSKPS
    ]);
    cpu.numeric.xmm[0] = [f32::NAN.to_bits(), 0, 1f32.to_bits(), 0];
    cpu.numeric.xmm[1] = [0, 0x8000_0000, 0x7fc0_1234, 0];
    cpu.run(&mut bus, &mut cache, 4).unwrap();
    assert_eq!(cpu.flags.materialize() & 0x8d5, 0x45);
    assert_eq!(cpu.gpr[EAX], 2);
    assert_eq!(cpu.numeric.xmm[0], cpu.numeric.xmm[1]);
}

#[test]
fn mxcsr_conversion_rounds_or_truncates() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x0f, 0xae, 0x13, // LDMXCSR
        0xf3, 0x0f, 0x2d, 0xc0, // CVTSS2SI
        0xf3, 0x0f, 0x2c, 0xc8, // CVTTSS2SI
        0x0f, 0xae, 0x5b, 4, // STMXCSR
    ]);
    bus.write32(256, 0x3f80).unwrap();
    cpu.numeric.xmm[0][0] = (-3.1f32).to_bits();
    cpu.run(&mut bus, &mut cache, 4).unwrap();
    assert_eq!(cpu.gpr[EAX] as i32, -4);
    assert_eq!(cpu.gpr[ECX] as i32, -3);
    assert_eq!(bus.read32(260), Ok(0x3fa0));
}

#[test]
fn sse_alignment_prefixes_and_reserved_bits_fault_before_retirement() {
    for code in [
        &[0x0f, 0x29, 0x43, 1][..], // MOVAPS store
        &[0x0f, 0x28, 0x43, 1],     // MOVAPS load
        &[0x0f, 0xae, 0x13],        // reserved MXCSR bits
        &[0x66, 0x0f, 0x58, 0xc1],  // SSE2 ADDPD
        &[0xf3, 0x0f, 0x6f, 0xc1],  // SSE2 MOVDQU
        &[0xf2, 0x0f, 0x10, 0xc1],  // SSE2 MOVSD
    ] {
        let (mut cpu, mut bus, mut cache) = program(code);
        bus.write32(256, 0x1fc0).unwrap();
        let snapshot = bus.0.clone();
        cpu.numeric.xmm[0] = [0x1234; 4];
        assert!(cpu.run(&mut bus, &mut cache, 1).is_err());
        assert_eq!(cpu.eip, 0);
        assert_eq!(cpu.numeric.xmm[0], [0x1234; 4]);
        assert_eq!(cpu.numeric.mxcsr, 0x1f80);
        assert_eq!(bus.0, snapshot);
    }
}

#[test]
fn extended_moves_keep_bits_below_binary64_precision() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0xdb, 0x2b, // FLD tbyte [ebx]
        0xd9, 0xc0, // FLD st(0)
        0xd9, 0xe0, // FCHS
        0xd9, 0xc9, // FXCH st(1)
        0xdb, 0x7b, 16, // FSTP tbyte [ebx+16]
        0xdb, 0x7b, 32, 0xdf, 0x6b, 48, // FILD qword [ebx+48]
        0xdf, 0x7b, 56, // FISTP qword [ebx+56]
    ]);
    let mut bytes = [1, 0, 0, 0, 0, 0, 0, 0x80, 0xff, 0x3f]; // 1 + 2^-63
    bus.write_bytes(256, &bytes).unwrap();
    bus.write_bytes(304, &i64::MAX.to_le_bytes()).unwrap();
    cpu.run(&mut bus, &mut cache, 8).unwrap();
    assert_eq!(bus.0[272..282], bytes);
    bytes[9] |= 0x80;
    assert_eq!(bus.0[288..298], bytes);
    assert_eq!(bus.0[312..320], i64::MAX.to_le_bytes());
}

#[test]
fn fxsave_uses_logical_registers_and_physical_tag_mask_and_restores_atomically() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0xd9, 0xe8, 0xd9, 0xee, // FLD1, FLDZ
        0x0f, 0xae, 0x03, // FXSAVE [EBX]
        0xdb, 0xe3, 0x0f, 0x57, 0xc0, // FNINIT, XORPS XMM0,XMM0
        0x0f, 0xae, 0x0b, // FXRSTOR [EBX]
        0x0f, 0xae, 0x0b,
    ]);
    bus.0.resize(768, 0xaa);
    let xmm = [0x1111, 0x2222, 0x3333, 0x4444];
    cpu.numeric.xmm[0] = xmm;
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!(bus.0[260], 0xc0);
    assert_eq!(bus.0[288..298], [0; 10]);
    assert_eq!(bus.0[304..314], [0, 0, 0, 0, 0, 0, 0, 128, 255, 63]);
    assert_eq!(bus.0[720..], [0xaa; 48]);
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.numeric.st(0), None);
    assert_eq!(cpu.numeric.xmm[0], [0; 4]);
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.numeric.st(0), Some(0.));
    assert_eq!(cpu.numeric.st(1), Some(1.));
    assert_eq!(cpu.numeric.xmm[0], xmm);
    bus.write32(280, u32::MAX).unwrap();
    bus.write32(416, 0).unwrap();
    assert!(cpu.run(&mut bus, &mut cache, 1).is_err());
    assert_eq!(cpu.numeric.xmm[0], xmm);
    assert_eq!(cpu.eip, 15);
}

#[test]
fn x87_control_word_precision_and_fast_mode_are_observable() {
    // Compute (2^53 + 1) - 2^53. The low bit survives only with 64
    // significand bits, or if a directed rounding mode moves the tie.
    for (cw, fast, want) in [
        (0x37f, false, 1.),
        (0x27f, false, 0.),
        (0xa7f, false, 2.),
        (0x37f, true, 0.),
    ] {
        let (mut cpu, mut bus, mut cache) = program(&[
            0xd9, 0x2b, // FLDCW [ebx]
            0xdd, 0x43, 8, // FLD qword [ebx+8]
            0xd9, 0xe8, // FLD1
            0xde, 0xc1, // FADDP
            0xdc, 0x63, 8, // FSUB qword [ebx+8]
        ]);
        cache.fast_fpu = fast;
        bus.write32(256, cw).unwrap();
        bus.write_bytes(264, &((1u64 << 53) as f64).to_le_bytes())
            .unwrap();
        cpu.run(&mut bus, &mut cache, 5).unwrap();
        assert_eq!(cpu.numeric.st(0), Some(want));
    }
}
#[test]
fn x87_masked_zero_divisor_sets_status_and_unmasked_stops_before_pop() {
    for masked in [true, false] {
        let (mut cpu, mut bus, mut cache) = program(&[
            0xd9, 0x2b, 0xd9, 0xe8, 0xd9, 0xee, 0xde, 0xf9, 0xdf, 0xe0, 0x9b,
        ]);
        bus.write32(256, if masked { 0x37f } else { 0x37b })
            .unwrap();
        let result = cpu.run(&mut bus, &mut cache, 4);
        assert_eq!(cpu.numeric.status_word() & 4, 4);
        if masked {
            result.unwrap();
            assert_eq!(cpu.numeric.st(0), Some(f64::INFINITY));
        } else {
            result.unwrap();
            cpu.run(&mut bus, &mut cache, 1).unwrap(); // FNSTSW does not wait
            assert_eq!(cpu.gpr[EAX] & 0x8084, 0x8084);
            assert_eq!(cpu.run(&mut bus, &mut cache, 1), Err(Fault::FloatingPoint));
            assert_eq!(cpu.eip, 10);
            assert_eq!(cpu.numeric.st(0), Some(0.));
            assert_eq!(cpu.numeric.st(1), Some(1.));
        }
    }
}

#[test]
fn mmx_byte_masks_shuffle_insert_and_extract() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x0f, 0x6f, 0x03, // movq mm0,[ebx]
        0x0f, 0x70, 0xc8, 0x1b, // pshufw mm1,mm0, reverse
        0x0f, 0xc4, 0xca, 0x06, // pinsrw mm1,edx,2
        0x0f, 0xc5, 0xc1, 0x02, // pextrw eax,mm1,2
        0x0f, 0xd7, 0xc9, // pmovmskb ecx,mm1
        0x0f, 0xe7, 0x4b, 8, // movntq [ebx+8],mm1
        0x67, 0x64, 0x0f, 0xf7, 0xc1, // maskmovq mm0,mm1 via FS:DI
    ]);
    cpu.gpr[2] = 0xabcd;
    cpu.gpr[7] = 0x1234_0100;
    cpu.fs_base = 48;
    let data = [1, 2, 3, 4, 5, 6, 0x80, 8];
    bus.write_bytes(256, &data).unwrap();
    cpu.run(&mut bus, &mut cache, 7).unwrap();
    assert_eq!(cpu.gpr[EAX], 0xabcd);
    assert_eq!(cpu.gpr[ECX], 0b00110001);
    assert_eq!(bus.0[264..272], [0x80, 8, 5, 6, 0xcd, 0xab, 1, 2]);
    assert_eq!(bus.0[304..312], [1, 0, 0, 0, 5, 6, 0, 0]);
}
#[test]
fn mmx_shift_counts_are_not_reduced_modulo_lane_width() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x0f, 0x6f, 0x03, 0x0f, 0x71, 0xe0, 0xff, // psraw mm0,255
        0x0f, 0x7f, 0x43, 16, 0x0f, 0x6f, 0x03, 0x0f, 0xd3, 0x43,
        8, // psrlq with full qword count
        0x0f, 0x7f, 0x43, 24, 0x0f, 0x6f, 0x03, 0x0f, 0x73, 0xf0, 63, 0x0f, 0x7f, 0x43, 32,
    ]);
    bus.write_bytes(256, &0x800000017fffffff_u64.to_le_bytes())
        .unwrap();
    bus.write_bytes(264, &(1u64 << 32).to_le_bytes()).unwrap();
    cpu.run(&mut bus, &mut cache, 9).unwrap();
    assert_eq!(bus.0[272..280], 0xffff00000000ffffu64.to_le_bytes());
    assert_eq!(bus.0[280..288], [0; 8]);
    assert_eq!(bus.0[288..296], (1u64 << 63).to_le_bytes());
}
#[test]
fn mmx_pack_unpack_multiply_add_and_sad() {
    let run = |op: u8, a: u64, b: u64| {
        let (mut cpu, mut bus, mut cache) =
            program(&[0x0f, 0x6f, 0x03, 0x0f, op, 0x43, 8, 0x0f, 0x7f, 0x43, 16]);
        bus.write_bytes(256, &a.to_le_bytes()).unwrap();
        bus.write_bytes(264, &b.to_le_bytes()).unwrap();
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        u64::from_le_bytes(bus.0[272..280].try_into().unwrap())
    };
    let a = 0x8000800080008000;
    assert_eq!(run(0xf5, a, a), 0x8000000080000000);
    assert_eq!(run(0x63, 0xff00007f0100ffff, 0), 0x807f7fff);
    assert_eq!(run(0x67, 0xff00007f0100ffff, 0), 0x007fff00);
    assert_eq!(run(0x6b, 0x10000ffff0000, 0), 0x7fff8000);
    assert_eq!(run(0x60, 0x04030201, 0x08070605), 0x0804070306020501);
    assert_eq!(run(0x6a, 1 << 32, 2 << 32), 0x0000000200000001);
    assert_eq!(run(0xf6, 0, u64::MAX), 2040);
    assert_eq!(run(0xe3, 0, u64::MAX), a);
    assert_eq!(run(0xe4, a, a), 0x4000400040004000);
    assert_eq!(run(0xda, 0xff0001, 0x0102ff), 0x010001);
    assert_eq!(run(0xee, a, 0), 0);
}
#[test]
fn mmx_masked_page_edge_and_low_unpack_touch_only_selected_bytes() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x0f, 0x6f, 0x03, 0x0f, 0x6f, 0x4b, 8, 0x0f, 0xf7, 0xc1, 0x0f, 0x60,
        0x07, // punpcklbw mm0,[edi] (m32)
    ]);
    cpu.gpr[7] = 508;
    bus.write_bytes(256, &[9; 8]).unwrap();
    bus.write_bytes(264, &[128; 8]).unwrap();
    assert_eq!(cpu.run(&mut bus, &mut cache, 3), Err(Fault::Write(512)));
    assert_eq!(bus.0[508..], [0; 4]);
    cpu.eip = 3;
    bus.write_bytes(268, &[0; 4]).unwrap();
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!(bus.0[508..], [9; 4]);
}

#[test]
fn sse_move_halves_prefetch_and_streaming_store() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x0f, 0x12, 0xc1, // movhlps
        0x0f, 0x16, 0xc8, // movlhps
        0x0f, 0x13, 0x03, 0x0f, 0x17, 0x43, 8, 0x0f, 0x2b, 0x4b, 16, 0x0f, 0x12, 0x53, 8, 0x0f,
        0x16, 0x53, 16, 0x0f, 0x18, 0x08, // prefetch an unmapped address
    ]);
    cpu.gpr[EAX] = 0xc0000000;
    cpu.numeric.xmm[0] = [1, 2, 3, 4];
    cpu.numeric.xmm[1] = [5, 6, 7, 8];
    cpu.run(&mut bus, &mut cache, 8).unwrap();
    assert_eq!(cpu.numeric.xmm[0], [7, 8, 3, 4]);
    assert_eq!(cpu.numeric.xmm[1], [5, 6, 7, 8]);
    assert_eq!(cpu.numeric.xmm[2], [3, 4, 5, 6]);
    assert_eq!(bus.read32(256), Ok(7));
    assert_eq!(bus.read32(284), Ok(8));
}
#[test]
fn sse_sticky_status_and_directed_rounding() {
    for (rc, expected) in [0x3f800000, 0x3f800000, 0x3f800001, 0x3f800000]
        .into_iter()
        .enumerate()
    {
        let (mut cpu, mut bus, mut cache) =
            program(&[0xf3, 0x0f, 0x58, 0xc1, 0xf3, 0x0f, 0x2a, 0xd0]);
        cpu.numeric.mxcsr |= (rc as u32) << 13;
        cpu.numeric.xmm[0] = [1f32.to_bits(), 7, 8, 9];
        cpu.numeric.xmm[1] = [0x33800000; 4];
        cpu.gpr[EAX] = 16777217;
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!(cpu.numeric.xmm[0], [expected, 7, 8, 9]);
        assert_eq!(cpu.numeric.xmm[2][0], expected + 0xc000000);
        assert_eq!(cpu.numeric.mxcsr & 63, 32);
    }
    let (mut cpu, mut bus, mut cache) = program(&[0x0f, 0x5e, 0xc1]);
    cpu.numeric.mxcsr |= 0x8000;
    cpu.numeric.xmm[0] = [0x00800000, 1f32.to_bits(), 0, 0x7f7fffff];
    cpu.numeric.xmm[1] = [2f32.to_bits(), 0, 0, 0.5f32.to_bits()];
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.numeric.xmm[0], [0, 0x7f800000, 0xffc00000, 0x7f800000]);
    assert_eq!(cpu.numeric.mxcsr & 63, 0x3d);
}
#[test]
fn sse_trapping_lane_prevents_all_writes() {
    let (mut cpu, mut bus, mut cache) = program(&[0x0f, 0x5e, 0xc1]);
    cpu.numeric.mxcsr &= !(1 << 9);
    cpu.numeric.xmm[0] = [1f32.to_bits(); 4];
    cpu.numeric.xmm[1] = [2f32.to_bits(), 0, 0, 0];
    let saved = cpu.numeric.xmm;
    assert!(cpu.run(&mut bus, &mut cache, 1).is_err());
    assert_eq!(cpu.eip, 0);
    assert_eq!(cpu.numeric.xmm, saved);
    assert_eq!(cpu.numeric.mxcsr & 63, 4);
}
#[test]
fn sse_reciprocal_estimate_and_special_values() {
    let (mut cpu, mut bus, mut cache) = program(&[0x0f, 0x52, 0xc1, 0x0f, 0x53, 0xd1]);
    cpu.numeric.xmm[1] = [3f32.to_bits(), 0x80000000, 1, (-4f32).to_bits()];
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    let a = cpu.numeric.xmm[0];
    let b = cpu.numeric.xmm[2];
    assert!((f32::from_bits(a[0]) * 3f32.sqrt() - 1.).abs() < 0.000367);
    assert!((f32::from_bits(b[0]) * 3. - 1.).abs() < 0.000367);
    assert_eq!(a[1..], [0xff800000, 0x7f800000, 0xffc00000]);
    assert_eq!(b[1..], [0xff800000, 0x7f800000, (-0.25f32).to_bits()]);
    assert_eq!(cpu.numeric.mxcsr, 0x1f80);
}

#[test]
fn legacy_environments_preserve_tags_pointers_and_registers() {
    for short in [false, true] {
        let mut code = vec![0xd9, 0xee, 0xdb, 0x03]; // FLDZ, FILD dword
        if short {
            code.push(0x66);
        }
        code.extend([0xdd, 0x73, 16]); // FNSAVE
        if short {
            code.push(0x66);
        }
        code.extend([0xdd, 0x63, 16]); // FRSTOR
        let (mut cpu, mut bus, mut cache) = program(&code);
        bus.write32(256, 123).unwrap();
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        assert_eq!(cpu.numeric.st(0), None);
        let u16_at =
            |off: usize| u16::from_le_bytes(bus.0[272 + off..274 + off].try_into().unwrap());
        let width = if short { 2 } else { 4 };
        assert_eq!(u16_at(0), 0x037f);
        assert_eq!(u16_at(width), 6 << 11);
        assert_eq!(u16_at(width * 2), 0x4fff);
        assert_eq!(u16_at(width * 3), 2);
        assert_eq!(u16_at(width * 5), 256);
        if !short {
            assert_eq!(u16_at(18), 0x303);
        }
        cpu.run(&mut bus, &mut cache, 1).unwrap();
        assert_eq!(cpu.numeric.st(0), Some(123.));
        assert_eq!(cpu.numeric.st(1), Some(0.));
    }
}
#[test]
fn failed_fnsave_and_frstor_preserve_live_registers() {
    for byte in [0x33, 0x23] {
        let (mut cpu, mut bus, mut cache) = program(&[0xd9, 0xe8, 0xdd, byte]);
        cpu.gpr[3] = 405;
        assert!(cpu.run(&mut bus, &mut cache, 2).is_err());
        assert_eq!(cpu.eip, 2);
        assert_eq!(cpu.numeric.st(0), Some(1.));
    }
}

#[test]
fn bcd_roundtrip_preserves_negative_zero_and_eighteen_digits() {
    for digits in [
        [0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80],
        [0x98, 0x76, 0x54, 0x32, 0x10, 0x98, 0x76, 0x54, 0x32, 0x80],
    ] {
        let (mut cpu, mut bus, mut cache) = program(&[0xdf, 0x23, 0xdf, 0x73, 16]);
        bus.write_bytes(256, &digits).unwrap();
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!(bus.0[272..282], digits);
        assert!(cpu.numeric.st(0).is_none());
    }
    let (mut cpu, mut bus, mut cache) = program(&[0xdf, 0x2b, 0xdf, 0x73, 16]);
    bus.write_bytes(256, &1_000_000_000_000_000_000i64.to_le_bytes())
        .unwrap();
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(bus.0[272..282], [0, 0, 0, 0, 0, 0, 0, 0xc0, 0xff, 0xff]);
    assert_eq!(cpu.numeric.status_word() & 1, 1);
}

#[test]
fn conditional_moves_lazy_flags_and_fxam_class() {
    for (flags, bit) in [(1, 0), (0x40, 1), (1, 2), (4, 3)] {
        for (opcode, expected) in [(0xda, 1.), (0xdb, 0.)] {
            let (mut cpu, mut bus, mut cache) = program(&[
                0xd9,
                0xe8,
                0xd9,
                0xee,
                opcode,
                0xc1 | (bit << 3),
                0xd9,
                0xe5,
            ]);
            cpu.flags.load_status(flags);
            cpu.run(&mut bus, &mut cache, 4).unwrap();
            assert_eq!(cpu.numeric.st(0), Some(expected));
            assert_eq!(
                cpu.numeric.status_word() & 0x4700,
                if expected == 0. { 0x4000 } else { 0x400 }
            );
        }
    }
    let (mut cpu, mut bus, mut cache) = program(&[0xd9, 0xe8, 0xd9, 0xf7, 0xd9, 0xe5, 0xd9, 0xf6]);
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!(cpu.numeric.status_word() & 0x4700, 0x4100);
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(cpu.numeric.st(0), Some(1.));
}

#[test]
fn remainder_extract_and_scale_keep_extended_range() {
    for (opcode, expected, cc) in [(0xf8, 2., 0x4200), (0xf5, -1., 0x0100)] {
        let (mut cpu, mut bus, mut cache) = program(&[0xdb, 0x03, 0xdb, 0x43, 4, 0xd9, opcode]);
        bus.write32(256, 3).unwrap();
        bus.write32(260, 11).unwrap();
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        assert_eq!(cpu.numeric.st(0), Some(expected));
        assert_eq!(cpu.numeric.status_word() & 0x4700, cc);
    }
    let (mut cpu, mut bus, mut cache) = program(&[0xdb, 0x03, 0xd9, 0xe8, 0xd9, 0xfd, 0xd9, 0xf4]);
    bus.write32(256, 12000).unwrap();
    cpu.run(&mut bus, &mut cache, 4).unwrap();
    assert_eq!(cpu.numeric.st(0), Some(1.));
    assert_eq!(cpu.numeric.st(1), Some(12000.));
}

#[test]
fn transcendental_stack_results_and_reduction_limits() {
    for (op, input, top, next) in [
        (0xfb, 0.5, 0.8775825618903728, Some(0.479425538604203)),
        (0xf2, -0.5, 1., Some(-0.5463024898437905)),
        (0xfe, 1., 0.8414709848078965, None),
        (0xff, 1., 0.5403023058681398, None),
        (0xf0, 0.5, 0.41421356237309503, None),
        (0xfe, 1.0e-80, 1.0e-80, None),
    ] {
        let (mut cpu, mut bus, mut cache) = program(&[0xdd, 0x03, 0xd9, op]);
        bus.write_bytes(256, &f64::to_le_bytes(input)).unwrap();
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!(cpu.numeric.st(0), Some(top), "{op:x}");
        assert_eq!(cpu.numeric.st(1), next);
        assert_eq!(cpu.numeric.status_word() & 0x400, 0);
    }
    for op in [0xf2, 0xfb, 0xfe, 0xff] {
        let (mut cpu, mut bus, mut cache) = program(&[0xdd, 0x03, 0xd9, op]);
        let arg = (1u64 << 63) as f64;
        bus.write_bytes(256, &arg.to_le_bytes()).unwrap();
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!(cpu.numeric.st(0), Some(arg));
        assert_eq!(cpu.numeric.st(1), None);
        assert_ne!(cpu.numeric.status_word() & 0x400, 0);
    }
}
#[test]
fn atan_and_logs_pop_and_preserve_small_arguments() {
    for (op, x, y, want) in [
        (0xf3, -1., -1., -std::f64::consts::FRAC_PI_4 * 3.),
        (0xf3, -0., -0., -std::f64::consts::PI),
        (0xf3, 0., 1., std::f64::consts::FRAC_PI_2),
        (0xf1, 8., -7., -21.),
        (0xf9, 1.0e-80, 2., 2.0e-80 * std::f64::consts::LOG2_E),
    ] {
        let (mut cpu, mut bus, mut cache) = program(&[0xdd, 0x03, 0xdd, 0x43, 8, 0xd9, op]);
        bus.write_bytes(256, &f64::to_le_bytes(y)).unwrap();
        bus.write_bytes(264, &f64::to_le_bytes(x)).unwrap();
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        let actual = cpu.numeric.st(0).unwrap();
        assert!(
            (actual - want).abs() <= want.abs() * f64::EPSILON,
            "{op:x} {actual} {want}"
        );
        assert_eq!(cpu.numeric.st(1), None);
    }
}

#[test]
fn partial_remainder_converges_with_wide_input() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0xdb, 3, 0xdb, 0x43, 4, 0xd9, 0xe8, 0xd9, 0xfd, 0xdd, 0xd9, 0xd9, 0xf8, 0xd9, 0xf8, 0xd9,
        0xf8,
    ]);
    bus.write32(256, 3).unwrap();
    bus.write32(260, 128).unwrap();
    cpu.run(&mut bus, &mut cache, 6).unwrap();
    assert_ne!(cpu.numeric.status_word() & 0x400, 0);
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.numeric.status_word() & 0x400, 0);
    assert_eq!(cpu.numeric.st(0), Some(1.));
}

#[test]
fn masked_x87_underflow_stores_indefinite_and_unmasked_keeps_memory() {
    for masked in [true, false] {
        let (mut cpu, mut bus, mut cache) = program(&[
            0xd9, 0x2b, // fldcw [ebx]
            0xdb, 0x5b, 4, // fistp dword [ebx+4]
            0xdf, 0xe0, // fnstsw ax
            0xdb, 0xe2, 0x9b, // fnclex; fwait
        ]);
        bus.write32(256, if masked { 0x37f } else { 0x37e })
            .unwrap();
        bus.write32(260, 123).unwrap();
        cpu.run(&mut bus, &mut cache, 5).unwrap();
        assert_eq!(cpu.gpr[EAX] & 0xbac1, if masked { 0x841 } else { 0x80c1 });
        assert_eq!(bus.read32(260), Ok(if masked { 0x80000000 } else { 123 }));
        assert_eq!(cpu.numeric.status_word() & 0x80ff, 0);
    }
}

#[test]
fn deferred_x87_trap_retries_fwait_after_guest_clears_exception() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x0f, 1, 0x1d, 96, 0, 0, 0, 0xd9, 0x2b, 0xd9, 0xe8, 0xd9, 0xee, 0xde,
        0xf9, // unmasked 1/0
        0x41, 0x9b, // inc ecx; fwait
    ]);
    cpu.gpr[4] = 512;
    bus.write32(256, 0x37b).unwrap();
    bus.write_bytes(96, &[135, 0, 112, 0, 0, 0]).unwrap();
    bus.write32(240, 0x80040).unwrap();
    bus.write32(244, 0x8e00).unwrap();
    bus.write_bytes(64, &[0xdb, 0xe2, 0xcf]).unwrap();
    cpu.run(&mut bus, &mut cache, 7).unwrap();
    assert_eq!(cpu.gpr[ECX], 1);
    assert_eq!((cpu.eip, bus.read32(500)), (64, Ok(16)));
    assert_eq!(cpu.numeric.st(0), Some(0.));
    assert_eq!(cpu.numeric.st(1), Some(1.));
    cpu.run(&mut bus, &mut cache, 3).unwrap();
    assert_eq!((cpu.eip, cpu.gpr[4]), (17, 512));
}
#[test]
fn sse_division_trap_uses_vector_19_and_preserves_destination() {
    let (mut cpu, mut bus, mut cache) = program(&[0x0f, 1, 0x1d, 96, 0, 0, 0, 0x0f, 0x5e, 0xc1]);
    cpu.gpr[4] = 512;
    cpu.numeric.mxcsr &= !(1 << 9);
    cpu.numeric.xmm[0] = [1f32.to_bits(); 4];
    bus.write_bytes(96, &[159, 0, 112, 0, 0, 0]).unwrap();
    bus.write32(264, 0x80040).unwrap();
    bus.write32(268, 0x8e00).unwrap();
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!((cpu.eip, bus.read32(500)), (64, Ok(7)));
    assert_eq!(cpu.numeric.mxcsr & 63, 4);
    assert_eq!(cpu.numeric.xmm[0], [1f32.to_bits(); 4]);
}

/// AMD EPYC 7763 hardware results. Each reference loaded MM0 and MM1,
/// executed 0F op C1, stored MM0 and cleared the multimedia state with EMMS.
/// Keep the reference in data so this runs on ARM hosts without native x86.
#[test]
fn mmx_hardware_fingerprints() {
    fn digest(op: u8, mut eval: impl FnMut(u64, u64) -> u64) -> u64 {
        let mut state = 0xc797_3a2e_1265_981bu64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut result = 0u64;
        let edges = [
            0,
            1,
            u64::MAX,
            0x8080_8080_8080_8080,
            0x7fff_7fff_8000_8000,
            0x8000_8000_8000_8000,
            0x8000_0000_7fff_ffff,
            0x00ff_ff00_aaaa_5555,
        ];
        for i in 0..8192 {
            let (x, mut y) = if i < 64 {
                (edges[i % 8], edges[i / 8])
            } else {
                (random(), random())
            };
            if matches!(op,0xd1..=0xd3|0xe1|0xe2|0xf1..=0xf3) && i % 5 != 0 {
                y = i as u64 % 70;
            }
            result = (result.rotate_left(13) ^ eval(x, y)).wrapping_mul(0x100000001b3);
        }
        result
    }
    let cases: [(u8, u64); 52] = [
        (0x60, 0xbb4442d3f7cbc6ed),
        (0x61, 0x4298fa44a4821d5a),
        (0x62, 0x515667a3dd07c21c),
        (0x63, 0x7024fdc618eccdff),
        (0x64, 0x4b09ac5580e4efe0),
        (0x65, 0x559f2c121550990f),
        (0x66, 0x0a0a02a86b8df2c1),
        (0x67, 0xea039e0e9080fdd8),
        (0x68, 0x0112bdd478e82dc4),
        (0x69, 0x57f383f0c78f4ec1),
        (0x6a, 0xb2c3ba9323a1544e),
        (0x6b, 0x4f76651fcb3c1f96),
        (0x74, 0x9f62864046607b13),
        (0x75, 0xbc8d8b919ba9ad02),
        (0x76, 0xeef511b36588b1df),
        (0xd1, 0xba0a707e040cd7a6),
        (0xd2, 0xd6b7dff6916c8998),
        (0xd3, 0x347a2e70159b6908),
        (0xd5, 0x3779fc9356a6620d),
        (0xd8, 0x2c7401ff8f000247),
        (0xd9, 0x9f1a6d6fecf30643),
        (0xda, 0x8734bd8118c03036),
        (0xdb, 0x598ae6b0f541e3e5),
        (0xdc, 0xb47977fdedd91206),
        (0xdd, 0x3323466f05671101),
        (0xde, 0xc5f17439a2b0e954),
        (0xdf, 0xe65d5282088ee6a2),
        (0xe0, 0xfb1ae888a5bd2521),
        (0xe1, 0x173502208be6091f),
        (0xe2, 0xeefc5403f3c59aeb),
        (0xe3, 0x48c13d722ba6398c),
        (0xe4, 0x2e4004fa9649e221),
        (0xe5, 0xa5fb218928234e15),
        (0xe8, 0x83cf87ce9b70c0fc),
        (0xe9, 0x7fbcc1b1a9731f96),
        (0xea, 0xb0b134cafc86fda3),
        (0xeb, 0x789801be9a28122e),
        (0xec, 0x60d0cb31a7c6b498),
        (0xed, 0xc2267898f43aa382),
        (0xee, 0x1fa74df6081bd59b),
        (0xef, 0xd673e0d7ddb9926f),
        (0xf1, 0xbe6b19f9de979b9d),
        (0xf2, 0x44f809f7dbb4b2fa),
        (0xf3, 0x9f98e52d11389169),
        (0xf5, 0x3bd1341b7755d9b6),
        (0xf6, 0xd924d91c39025241),
        (0xf8, 0x1e9bc10f2015e949),
        (0xf9, 0x187da6a36d04a56a),
        (0xfa, 0x888ee0b3b79c0f7b),
        (0xfc, 0x504490e62e2c3ec8),
        (0xfd, 0x47662fd073b9e1d5),
        (0xfe, 0x6806556b6d8e4942),
    ];
    for (op, expected) in cases {
        let (mut cpu, mut bus, mut cache) = program(&[
            0x0f, 0x6f, 0x03, // MOVQ MM0,[EBX]
            0x0f, 0x6f, 0x4b, 8, // MOVQ MM1,[EBX+8]
            0x0f, op, 0xc1, 0x0f, 0x7f, 0x43, 16, // MOVQ [EBX+16],MM0
            0x0f, 0x77, // EMMS
        ]);
        let got = digest(op, |a, b| {
            cpu.eip = 0;
            bus.0[256..264].copy_from_slice(&a.to_le_bytes());
            bus.0[264..272].copy_from_slice(&b.to_le_bytes());
            cpu.run(&mut bus, &mut cache, 5).unwrap();
            u64::from_le_bytes(bus.0[272..280].try_into().unwrap())
        });
        assert_eq!(got, expected, "MMX opcode 0F {op:02X}");
    }
}

/// AMD EPYC 7763, FLDCW, FLD m32real or m64real, FNSTSW, FNSAVE.
/// Compare the physical status and the logical ST(0) in the saved image.
#[test]
fn real_loads_keep_nan_payload_and_denormal_exception_priority() {
    let mut cases = vec![
        (0xd9, 1u64, 0x37f, 0x3802, 0x8000000000000000u64, 0x3f6au16),
        (0xd9, 1, 0x37d, 0xb882, 0x8000000000000000, 0x3f6a),
        (0xd9, 0x7fa12345, 0x37f, 0x3801, 0xe123450000000000, 0x7fff),
        (0xd9, 0xffc12345, 0x37f, 0x3800, 0xc123450000000000, 0xffff),
        (0xd9, 0x80000000, 0x37f, 0x3800, 0, 0x8000),
        (0xdd, 1, 0x37d, 0xb882, 0x8000000000000000, 0x3bcd),
        (
            0xdd,
            0x7ff0000000000001,
            0x37f,
            0x3801,
            0xc000000000000800,
            0x7fff,
        ),
    ];
    for op in [0xd9, 0xdd] {
        cases.push((
            op,
            if op == 0xd9 {
                0x7fa12345
            } else {
                0x7ff0000000000001
            },
            0x37e,
            0x8081,
            0,
            0,
        ));
    }
    for (op, bits, cw, sw, sig, exp) in cases {
        let (mut c, mut m, mut cache) = program(&[
            0xd9, 0x6b, 8, // FLDCW [ebx+8]
            op, 3, 0xdf, 0xe0, // FNSTSW AX
            0xdd, 0x73, 16, // FNSAVE [ebx+16]
        ]);
        m.write_bytes(256, &bits.to_le_bytes()).unwrap();
        m.write32(264, cw).unwrap();
        c.run(&mut m, &mut cache, 4).unwrap();
        assert_eq!(c.gpr[EAX], sw, "op={op:x} bits={bits:x} cw={cw:x}");
        if sw != 0x8081 {
            assert_eq!(&m.0[300..308], &sig.to_le_bytes());
            assert_eq!(&m.0[308..310], &exp.to_le_bytes());
        } else {
            assert_eq!(&m.0[280..282], &[0xff, 0xff]);
        }
    }
}
#[test]
fn x87_memory_arithmetic_recognizes_denormal_before_rounding() {
    for (bits, cw, status) in [
        (1, 0x37f, 0x3822),
        (1, 0x37d, 0xb882),
        (0x7fa12345, 0x37e, 0xb881),
    ] {
        let (mut c, mut m, mut cache) = program(&[0xd9, 0x6b, 8, 0xd9, 0xe8, 0xd8, 3, 0x9b]);
        m.write32(256, bits).unwrap();
        m.write32(264, cw).unwrap();
        c.run(&mut m, &mut cache, 3).unwrap();
        assert_eq!(c.numeric.status_word(), status);
        assert_eq!(c.numeric.st(0), Some(1.));
        assert_eq!(
            c.run(&mut m, &mut cache, 1).err(),
            (cw != 0x37f).then_some(Fault::FloatingPoint)
        );
    }
}

#[test]
fn x87_unmasked_result_exceptions_retire_before_wait() {
    // FNSTSW followed by FNCLEX and an exact extended store, EPYC 7763.
    for (cw, exp, op, status, result) in [
        (0x377u32, 0x7ffeu16, 0xc9, 0xb888, 0x1fffu16),
        (0x36f, 1, 0xf9, 0xb890, 0x6000),
        (0x35f, 0x7ffe, 0xc9, 0xbaa8, 0x7fff),
    ] {
        let (mut cpu, mut bus, mut cache) = program(&[
            0xd9, 0x2b, 0xdb, 0x6b, 8, 0xdd, 0x43, 24, // control, extended x and double 2
            0xde, op, 0xdf, 0xe0, 0x9b, // FMULP or FDIVP, FNSTSW, WAIT
            0xdb, 0xe2, 0xdb, 0x7b, 32,
        ]);
        bus.write32(256, cw).unwrap();
        bus.write_bytes(264, &(1u64 << 63).to_le_bytes()).unwrap();
        bus.write_bytes(272, &exp.to_le_bytes()).unwrap();
        bus.write_bytes(280, &2.0f64.to_le_bytes()).unwrap();
        assert_eq!(cpu.run(&mut bus, &mut cache, 6), Err(Fault::FloatingPoint));
        assert_eq!(cpu.eip, 12);
        assert_eq!(cpu.gpr[EAX], status);
        cpu.eip += 1;
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!(bus.0[288..296], (1u64 << 63).to_le_bytes());
        assert_eq!(bus.0[296..298], result.to_le_bytes());
        assert_eq!(cpu.numeric.st(0), None);
    }
}

#[test]
fn x87_precision_commits_stores_but_range_fault_preserves_destination_and_top() {
    for (cw, x, op, sw, value) in [
        (0x35f, 2.0 / 3.0, 0xd9, 0x82a0, 0x3f2aaaab),
        (0x35f, 2.0 / 3.0, 0xdb, 0x82a0, 1),
        (0x377, 2.0f64.powi(128), 0xd9, 0xb888, 0xcafebabe),
        (0x36f, 2.0f64.powi(-127), 0xd9, 0xb890, 0xcafebabe),
        (0x36f, 2.0f64.powi(-155), 0xd9, 0xb890, 0xcafebabe),
        (0x35f, 2.0f64.powi(-155), 0xd9, 0x80b0, 0),
    ] {
        let (mut cpu, mut bus, mut cache) =
            program(&[0xd9, 0x2b, 0xdd, 0x43, 8, op, 0x5b, 16, 0xdf, 0xe0, 0x9b]);
        bus.write32(256, cw).unwrap();
        bus.write_bytes(264, &x.to_le_bytes()).unwrap();
        bus.write32(272, 0xcafebabe).unwrap();
        assert_eq!(cpu.run(&mut bus, &mut cache, 5), Err(Fault::FloatingPoint));
        assert_eq!(cpu.gpr[EAX], sw);
        assert_eq!(bus.read32(272), Ok(value));
        assert_eq!(cpu.numeric.st(0), (value == 0xcafebabe).then_some(x));
    }
}

#[test]
fn x87_register_aliases_match_two_value_stack_captures() {
    for (opcode, modrm, sw, st) in [
        (0xd9, 0xd9, 0x3800, 0.0),
        (0xdc, 0xd1, 0x3100, 0.0),
        (0xdc, 0xd9, 0x3900, 1.0),
        (0xdd, 0xc9, 0x3000, 1.0),
        (0xde, 0xd1, 0x3900, 1.0),
        (0xdf, 0xc9, 0x3000, 1.0),
        (0xdf, 0xd1, 0x3800, 0.0),
        (0xdf, 0xd9, 0x3800, 0.0),
    ] {
        let (mut cpu, mut bus, mut cache) = program(&[0xd9, 0xe8, 0xd9, 0xee, opcode, modrm]);
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        assert_eq!(cpu.numeric.status_word(), sw);
        assert_eq!(cpu.numeric.st(0), Some(st));
    }
}

#[test]
fn protected_x87_environment_uses_selector_and_offset_not_linear_address() {
    let (mut cpu, mut bus, mut cache) = program(&[
        0x64, 0xdb, 0x03, // FILD FS:[EBX]
        0xd9, 0x73, 0x10, // FNSTENV [EBX+16]
        0x0f, 0xae, 0x03, // FXSAVE [EBX]
    ]);
    bus.0.resize(1024, 0);
    cpu.fs_base = 128;
    bus.write32(384, 27).unwrap();
    cpu.run(&mut bus, &mut cache, 2).unwrap();
    assert_eq!(cpu.numeric.st(0), Some(27.0));
    assert_eq!(bus.read32(288), Ok(0x3030008));
    assert_eq!(bus.read32(292), Ok(256));
    assert_eq!(bus.read32(296).unwrap() & 65535, 48);
    cpu.run(&mut bus, &mut cache, 1).unwrap();
    assert_eq!(bus.read32(268).unwrap() & 65535, 8);
    assert_eq!(bus.read32(272), Ok(256));
    assert_eq!(bus.read32(276).unwrap() & 65535, 48);
}

#[test]
fn real_x87_environment_splits_linear_address_and_recovers_opcode() {
    for short in [true, false] {
        let mut bus = Flat(vec![0; 0x31000], 0);
        let mut cpu = X86Cpu::real_mode(0x1234, 0x50, 0x2ff0, 0xfe00);
        let mut bytes = vec![0x36, 0xdb, 0x06, 0x30, 1]; // FILD SS:0130
        for (op, dst) in [(0x36, 4), (0x26, 4), (0x36, 5)] {
            if !short {
                bytes.push(0x66);
            }
            bytes.extend([0xd9, op, 0, dst]); // store, load, store
        }
        bus.write_bytes(0x12390, &bytes).unwrap();
        bus.write32(0x30030, 42).unwrap();
        cpu.run(&mut bus, &mut BlockCache::new(vec![]), 4).unwrap();
        let stride = if short { 2 } else { 4 };
        for base in [0x400, 0x500] {
            let field = |i: usize| {
                u16::from_le_bytes(
                    bus.0[base + i * stride..base + i * stride + 2]
                        .try_into()
                        .unwrap(),
                )
            };
            assert_eq!(field(3), 0x2390);
            assert_eq!(field(4), 0x1306);
            assert_eq!(field(5), 0x30);
            assert_eq!(field(6), 0x3000);
        }
    }
}
