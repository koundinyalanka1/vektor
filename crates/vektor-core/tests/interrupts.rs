//! Run the code through the XBE loader, I/O bus and guest interrupt gates.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};
const STOP: [u8; 8] = [0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0];

fn vblank(mask: u8, delay_enable: bool) -> XboxCore {
    let mut file = probe::xbe();
    let mut code = vec![
        0xfa, // cli
        0x0f, 1, 0x1d, 0, 0x13, 1, 0, // lidt [11300]
        0xb0, mask, 0xe6, 0x21, // master IRQ mask
        0xb8, 1, 0, 0, 0, 0xa3, 0x40, 1, 0x60, 0xfd, // PCRTC_INTR_EN_0
    ];
    if delay_enable {
        // Keep IF clear while waiting for the interrupt status to latch.
        code.extend([0xa1, 0, 1, 0x60, 0xfd, 0x85, 0xc0, 0x74, 0xf7]);
    }
    code.extend([0xfb, 0xf4]); // STI shadow must extend through HLT
    code.extend(STOP);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let handler = [
        0xb0, 0x0b, 0xe6, 0x20, 0xe4, 0x20, // read in-service register
        0xa2, 0, 0x51, 0, 0x80, 0xa1, 0, 1, 0x60, 0xfd, 0xa3, 4, 0x51, 0, 0x80, 0xa3, 0, 1, 0x60,
        0xfd, // PCRTC W1C
        0xb0, 0x20, 0xe6, 0x20, // nonspecific EOI
        0xcf,
    ];
    file[0x1200..0x1200 + handler.len()].copy_from_slice(&handler);
    file[0x1300..0x1306].copy_from_slice(&[0xff, 1, 0, 0x14, 1, 0]);
    let gate = 0x1400 + 0x23 * 8;
    file[gate..gate + 8].copy_from_slice(&[0, 0x12, 8, 0, 0, 0x8e, 1, 0]);
    XboxCore::boot(Some(&file), RamSize::Retail).unwrap()
}
#[test]
fn hlt_resumes_through_pcrtc_interrupt_after_save_restore() {
    let mut c = vblank(0xf7, false);
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Running);
    assert_eq!(c.ram()[0x5100], 0);
    let initial = c.save_state().unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    assert_eq!(&c.ram()[0x5100..0x5108], &[8, 0, 0, 0, 1, 0, 0, 0]);
    let result = c.save_state().unwrap();
    c.load_state(&initial).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.save_state().unwrap(), result);
}
#[test]
fn masked_irq_cannot_wake_guest() {
    let mut c = vblank(0xff, false);
    for _ in 0..3 {
        c.run_frame([Pad::default(); 4]).unwrap();
    }
    assert_eq!(c.state(), State::Running);
    assert_eq!(c.ram()[0x5100], 0);
}
#[test]
fn sti_does_not_deliver_latched_irq_before_following_hlt() {
    let mut c = vblank(0xf7, true);
    for _ in 0..2 {
        c.run_frame([Pad::default(); 4]).unwrap();
    }
    assert_eq!(c.ram()[0x5100], 8);
    assert_eq!(c.state(), State::Halted);
}
#[test]
fn pci_access_from_hal_and_io_instructions_shares_configuration() {
    let mut file = probe::xbe();
    file[0x1800..0x1804].copy_from_slice(&0x8000002eu32.to_le_bytes());
    let mut code = Vec::new();
    for (reg, buffer, len, write) in [(0u32, 0x5000u32, 20u32, 0u32), (4, 0x5010, 2, 1)] {
        for value in [write, len, 0x80000000 | buffer, reg, 2, 0] {
            code.push(0x68);
            code.extend(value.to_le_bytes());
        }
        code.extend([0xff, 0x15, 0, 0x18, 1, 0]);
    }
    code.extend([
        0xba, 0xf8, 0x0c, 0, 0, // dx=cf8
        0xb8, 4, 0x10, 0, 0x80, 0xef, // USB0 command and status
        0x83, 0xc2, 4, // dx=cfc
        0x66, 0xed, 0x66, 0xa3, 0x14, 0x50, 0, 0x80, 0x83, 0xea, 4, 0xbe, 0, 0x13, 1, 0,
        0x6f, // outsd, GPU ID config address
        0x83, 0xc2, 4, 0xbf, 0x18, 0x50, 0, 0x80, 0xb9, 2, 0, 0, 0, 0xf3, 0x6d, // rep insd
    ]);
    code.extend(STOP);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    file[0x1300..0x1304].copy_from_slice(&0x80010000u32.to_le_bytes());
    let mut c = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    let word = |a: usize| u32::from_le_bytes(c.ram()[a..a + 4].try_into().unwrap());
    assert_eq!(word(0x5000), 0x01c210de);
    assert_eq!(word(0x5004) & 65535, 6);
    assert_eq!(word(0x5010), 0xfed00000);
    assert_eq!(word(0x5014) & 65535, 0);
    assert_eq!(word(0x5018), 0x02a010de);
    assert_eq!(word(0x501c), 0x02a010de);
}

#[test]
fn kernel_port_buffers_and_data_imports() {
    let mut file = probe::xbe();
    for (n, ordinal) in [334u32, 331, 49, 324, 326].into_iter().enumerate() {
        let i = 0x1800 + 4 * n;
        file[i..i + 4].copy_from_slice(&(ordinal | 0x80000000).to_le_bytes());
    }
    let mut code = Vec::new();
    for (slot, count, buffer, port) in [(0, 1, 0x11300u32, 0xcf8u32), (4, 2, 0x80005100, 0xcfc)] {
        code.extend([0x6a, count, 0x68]);
        code.extend(buffer.to_le_bytes());
        code.push(0x68);
        code.extend(port.to_le_bytes());
        code.extend([0xff, 0x15, slot, 0x18, 1, 0]);
    }
    code.extend([0x6a, 0, 0xff, 0x15, 8, 0x18, 1, 0]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    file[0x1300..0x1304].copy_from_slice(&0x80003018u32.to_le_bytes()); // AC'97 BAR 2
    let mut core = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Halted);
    let word = |a: usize| u32::from_le_bytes(core.ram()[a..a + 4].try_into().unwrap());
    assert_eq!((word(0x5100), word(0x5104)), (0xfec00000, 0xfec00000));
    let ptr = |a: usize| (word(a) & 0x7fffffff) as usize;
    assert_eq!(word(ptr(0x1180c) + 4) & 65535, 5838);
    let name = ptr(0x11810);
    let offset = ptr(name + 4);
    assert_eq!(
        &core.ram()[offset..offset + (word(name) & 65535) as usize],
        br"\Device\CdRom0\default.xbe"
    );
}

#[test]
fn page_fault_gate_reports_cr2_and_distinguishes_read_write_and_protection() {
    let mut file = probe::xbe();
    let mut code = vec![
        0xbf, 0, 0x52, 0, 0x80, // EDI points at the fault log
        0x0f, 1, 0x1d, 0, 0x13, 1, 0, 0xa1, 0, 0, 0, 0, // read absent
        0xa3, 0, 0, 0, 0, // write absent
        0xa3, 0, 0, 1, 0, // write read-only XBE header
    ];
    code.extend(STOP);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let handler = [
        0x58, 0xab, // pop error code and log it
        0x0f, 0x20, 0xd0, 0xab, // CR2
        0x8b, 4, 0x24, 0xab, // saved PC
        0x8b, 0x44, 0x24, 8, 0xab, // flags
        0x83, 4, 0x24, 5, 0xcf, // skip this access, IRET
    ];
    file[0x1200..0x1200 + handler.len()].copy_from_slice(&handler);
    file[0x1300..0x1306].copy_from_slice(&[0xff, 1, 0, 0x14, 1, 0]);
    let gate = 0x1400 + 14 * 8;
    file[gate..gate + 8].copy_from_slice(&[0, 0x12, 8, 0, 0, 0x8e, 1, 0]);
    let mut c = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    let words: Vec<_> = c.ram()[0x5200..0x5230]
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
        .collect();
    assert_eq!(
        words,
        [
            0, 0, 0x1100c, 0x10202, 2, 0, 0x11011, 0x10202, 3, 0x10000, 0x11016, 0x10202
        ]
    );
}

#[test]
fn debug_extension_port_breakpoint_reports_completed_in_instruction() {
    for (de, want) in [(0, 0), (8, 1)] {
        let mut file = probe::xbe();
        let mut code = vec![
            0x0f, 1, 0x1d, 0, 0x13, 1, 0, 0x0f, 0x20, 0xe0, 0x83, 0xc8, de, 0x0f, 0x22,
            0xe0, // CR4.DE
            0xb8, 0x21, 0, 0, 0, 0x0f, 0x23, 0xc0, // DR0, PIC mask
            0xb8, 1, 0, 2, 0, 0x0f, 0x23, 0xf8, // DR7, I/O byte watch
            0xe4, 0x21, // IN AL,21h
        ];
        code.extend(STOP);
        file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
        let handler = [
            0xa2, 0, 0x53, 0, 0x80, // returned mask
            0x0f, 0x21, 0xf0, 0xa2, 1, 0x53, 0, 0x80, // DR6
            0x8b, 4, 0x24, 0xa3, 4, 0x53, 0, 0x80, 0xcf, // saved PC
        ];
        file[0x1200..0x1200 + handler.len()].copy_from_slice(&handler);
        file[0x1300..0x1306].copy_from_slice(&[0xff, 1, 0, 0x14, 1, 0]);
        file[0x1408..0x1410].copy_from_slice(&[0, 0x12, 8, 0, 0, 0x8e, 1, 0]);
        let mut c = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
        c.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(c.state(), State::Halted);
        assert_eq!(c.ram()[0x5300], 255 * want);
        assert_eq!(c.ram()[0x5301] & 15, want);
        let return_pc = u32::from_le_bytes(c.ram()[0x5304..0x5308].try_into().unwrap());
        assert_eq!(return_pc, 0x11022 * u32::from(want));
    }
}

#[test]
fn guest_paging_rebinds_cached_code_and_retries_faulting_store() {
    let mut file = probe::xbe();
    let mut code = vec![
        0x89, 0xe7, 0xbc, 0, 0x80, 0, 0, // preserve original ESP, use identity stack
        0x0f, 1, 0x1d, 0, 0x13, 1, 0,
    ]; // LIDT
    let store = |code: &mut Vec<u8>, addr: u32, v: u32| {
        code.extend([0xc7, 5]);
        code.extend(addr.to_le_bytes());
        code.extend(v.to_le_bytes());
    };
    for (pa, v) in [
        (0x20000, 0x83),
        (0x20004, 0x21003),
        (0x20008, 0x22003),
        (0x21000, 0x23003),
        (0x23000, 0x00c311b0),
        (0x24000, 0x00c322b0),
    ] {
        store(&mut code, 0x80000000 | pa, v);
    }
    code.extend([
        0x0f, 0x20, 0xe0, 0x83, 0xc8, 0x10, 0x0f, 0x22, 0xe0, // CR4.PSE
        0xb8, 0, 0, 2, 0, 0x0f, 0x22, 0xd8, // CR3
        0xbb, 0, 0, 0x40, 0, 0xff, 0xd3, 0xa2, 0, 0x50, 0, 0,
    ]); // CALL EBX
    store(&mut code, 0x21000, 0x24003);
    code.extend([0x0f, 1, 0x3b, 0xff, 0xd3, 0xa2, 1, 0x50, 0, 0]); // INVLPG, call again
    store(&mut code, 0x800124, 0x12345678);
    code.extend([0x31, 0xc0, 0x0f, 0x22, 0xd8, 0x89, 0xfc]);
    code.extend(STOP);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    file[0x1300..0x1306].copy_from_slice(&[255, 0, 0, 0x14, 1, 0]);
    file[0x1470..0x1478].copy_from_slice(&[0, 0x12, 8, 0, 0, 0x8e, 1, 0]);
    let mut handler = vec![
        0x58, 0xa3, 4, 0x50, 0, 0, // pop and store error
        0x0f, 0x20, 0xd0, 0xa3, 8, 0x50, 0, 0,
    ]; // CR2
    store(&mut handler, 0x22000, 0x25003);
    handler.push(0xcf);
    file[0x1200..0x1200 + handler.len()].copy_from_slice(&handler);
    let mut c = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    let word = |p: usize| u32::from_le_bytes(c.ram()[p..p + 4].try_into().unwrap());
    assert_eq!(c.state(), State::Halted);
    assert_eq!(word(0x5000), 0x2211);
    assert_eq!(word(0x5004), 2);
    assert_eq!(word(0x5008), 0x800124);
    assert_eq!(word(0x25124), 0x12345678);
    assert_eq!(word(0x22000), 0x25063);
    assert_eq!(word(0x21000), 0x24023);
}
