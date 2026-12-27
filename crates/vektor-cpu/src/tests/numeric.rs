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
    assert!(matches!(
        cpu.run(&mut bus, &mut cache, 9),
        Err(Fault::Unsupported(_))
    ));
    assert_eq!(cpu.eip, 16);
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
    assert_eq!(bus.read32(260), Ok(0x3f80));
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
        let (mut cpu, mut bus, mut cache) =
            program(&[0xd9, 0x2b, 0xd9, 0xe8, 0xd9, 0xee, 0xde, 0xf9]);
        bus.write32(256, if masked { 0x37f } else { 0x37b })
            .unwrap();
        let result = cpu.run(&mut bus, &mut cache, 4);
        assert_eq!(cpu.numeric.status_word() & 4, 4);
        if masked {
            result.unwrap();
            assert_eq!(cpu.numeric.st(0), Some(f64::INFINITY));
        } else {
            assert!(matches!(result, Err(Fault::Unsupported(_))));
            assert_eq!(cpu.eip, 6);
            assert_eq!(cpu.numeric.st(0), Some(0.));
            assert_eq!(cpu.numeric.st(1), Some(1.));
        }
    }
}
