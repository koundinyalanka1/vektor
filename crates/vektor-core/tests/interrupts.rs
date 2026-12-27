//! Run the code through the XBE loader, I/O bus and guest interrupt gates.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};
const STOP: [u8; 8] = [0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0];

fn vblank(mask: u8, delay_enable: bool) -> XboxCore {
    // STI shadow must extend through HLT
    vblank_with_enable(mask, delay_enable, &[0xfb, 0xf4])
}

fn vblank_with_enable(mask: u8, delay_enable: bool, enable: &[u8]) -> XboxCore {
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
    code.extend_from_slice(enable);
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
fn popfd_delivers_latched_irq_before_the_next_load() {
    let mut c = vblank_with_enable(
        0xf7,
        true,
        &[
            0x68, 0x02, 0x02, 0, 0, 0x9d, // PUSH 202h; POPFD sets IF with no STI shadow
            0x8b, 0x1d, 4, 0x51, 0, 0x80, // load the handler's PCRTC status
            0x89, 0x1d, 8, 0x51, 0, 0x80, // record what the first instruction saw
        ],
    );
    for _ in 0..2 {
        c.run_frame([Pad::default(); 4]).unwrap();
    }
    assert_eq!(c.state(), State::Halted);
    assert_eq!(c.ram()[0x5108], 1);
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

fn privilege_guest() -> Vec<u8> {
    let mut file = probe::xbe();
    file[0x400] |= 1; // LTR sets the busy bit in the GDT
    file[0x1300..0x1306].copy_from_slice(&[47, 0, 0, 0x16, 1, 0]); // GDTR
    file[0x1308..0x130e].copy_from_slice(&[255, 1, 0, 0x14, 1, 0]); // IDTR
    for (index, rights) in [(1, 0x9b), (2, 0x93), (3, 0xfb), (4, 0xf3)] {
        let p = 0x1600 + index * 8;
        file[p..p + 8].copy_from_slice(&[255, 255, 0, 0, 0, rights, 0xcf, 0]);
    }
    file[0x1628..0x1630].copy_from_slice(&[127, 0, 0, 0x17, 1, 0x89, 0, 0]); // available 32-bit TSS
    file[0x1704..0x170c].copy_from_slice(&[0, 0x90, 0, 0, 16, 0, 0, 0]); // ESP0 and SS0
    file[0x1766] = 104; // I/O bitmap begins just after 32-bit TSS
    file[0x176c] = 1; // port 0x20 denied, 0x21 enabled
    for (vector, pc, rights) in [
        (13, 0x40, 0x8e),
        (14, 0x60, 0x8e),
        (48, 0, 0xee),
        (49, 0x80, 0x8e),
        (50, 0x80, 0xee),
    ] {
        let p = 0x1400 + vector * 8;
        file[p..p + 8].copy_from_slice(&[pc, 0x12, 8, 0, 0, rights, 1, 0]);
    }
    let mut code = vec![
        0x0f, 1, 0x15, 0, 0x13, 1, 0, 0x0f, 1, 0x1d, 8, 0x13, 1, 0, 0xb8, 40, 0, 0, 0, 0x0f, 0,
        0xd8, // LTR AX
        0xc6, 5, 0x2b, 0x16, 1, 0,
        0, // change descriptor base after LTR to test the hidden cache
        0xbc, 0, 0x90, 0, 0,
    ];
    for (pa, v) in [
        (0x20000, 0x21007u32),
        (0x21014, 0x5007),
        (0x21018, 0x6003),
        (0x2101c, 0x7007),
        (0x21020, 0x8003),
        (0x21044, 0x11007),
    ] {
        code.extend([0xc7, 5]);
        code.extend((0x80000000u32 | pa).to_le_bytes());
        code.extend(v.to_le_bytes());
    }
    code.extend([
        0xb8, 0, 0, 2, 0, 0x0f, 0x22, 0xd8, // guest page directory
        0x6a, 35, 0x68, 0, 0x80, 0, 0, 0x68, 2, 2, 0, 0, 0x6a, 27, 0x68, 0, 0x11, 1, 0, 0xcf,
    ]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let user = [
        0x66, 0xb8, 35, 0, 0x8e, 0xd8, 0x8e, 0xc0, // user data segments
        0x68, 2, 0x30, 0, 0, 0x9d, 0x9c, 0x58, 0xa3, 0, 0x50, 0, 0, // attempt IOPL=3, IF=0
        0xb9, 0x80, 0x84, 0x1e, 0, 0x49, 0x75, 0xfd, // frame boundary at CPL 3
        0xcd, 48, // enter allowed gate, then IRET to this stack
        0x89, 0x25, 4, 0x50, 0, 0, 0xbf, 32, 0x50, 0, 0, 0xcd,
        49, // forbidden software interrupt
        0xe4, 0x20, // restricted IN also gives #GP
        0xe4, 0x21, 0xa2, 8, 0x50, 0, 0, // permitted IN
        0xa1, 0, 0x60, 0, 0, // supervisor page -> #PF
        0xcd, 50, // exit from ring zero
    ];
    file[0x1100..0x1100 + user.len()].copy_from_slice(&user);
    let entry = [
        0x89, 0x25, 12, 0x50, 0, 0, // record kernel ESP
        0x8b, 0x44, 0x24, 4, 0xa3, 16, 0x50, 0, 0, // saved CS
        0x8b, 0x44, 0x24, 12, 0xa3, 20, 0x50, 0, 0, // saved ESP
        0x8b, 0x44, 0x24, 16, 0xa3, 24, 0x50, 0, 0, 0xcf, // saved SS
    ];
    file[0x1200..0x1200 + entry.len()].copy_from_slice(&entry);
    for (p, length) in [(0x1240, 2), (0x1260, 5)] {
        file[p..p + 7].copy_from_slice(&[0x58, 0xab, 0x83, 4, 0x24, length, 0xcf]);
    }
    file[0x1280..0x1288].copy_from_slice(&STOP);
    file
}

#[test]
fn user_interrupt_switches_stacks_and_enforces_gate_page_and_io_permissions() {
    let mut c = XboxCore::boot(Some(&privilege_guest()), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Running);
    let saved = c.save_state().unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    let words: Vec<u32> = c.ram()[0x5000..0x502c]
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
        .collect();
    assert_eq!(
        words,
        [
            0x202,
            0x8000,
            255,
            0x9000 - 20,
            27,
            0x8000,
            35,
            0,
            49 * 8 + 2,
            0,
            5
        ]
    );
    assert_eq!(c.ram()[0x1162d], 0x8b);
    let expected = c.save_state().unwrap();
    c.load_state(&saved).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert!(c.save_state().unwrap() == expected);
}

#[test]
fn call_gate_copies_all_parameters_and_retf_releases_both_frames() {
    let mut file = privilege_guest();
    file[0x1300] = 63;
    // CPL 3 -> 0 call gate copies 31 dwords to the supervisor-only stack.
    file[0x1630..0x1638].copy_from_slice(&[0, 0x12, 8, 0, 31, 0xec, 1, 0]);
    file[0x1638..0x1640].copy_from_slice(&[0, 0x12, 8, 0, 0, 0x8c, 1, 0]);
    let mut user = vec![
        0x66, 0xb8, 35, 0, 0x8e, 0xd8, 0x8e, 0xc0, 0xbf, 0x10, 0x50, 0, 0,
    ];
    // A forbidden gate and a JMP to an inner level each fault before transfer.
    user.extend([0x9a, 0, 0, 0, 0, 59, 0, 0xea, 0, 0, 0, 0, 51, 0]);
    for i in (1..=31).rev() {
        user.extend([0x6a, i]);
    }
    user.extend([0x9a, 0xab, 0xcd, 0xef, 0x12, 51, 0]); // immediate offset is ignored
    let ret = 0x11100u32 + user.len() as u32;
    user.extend([0x89, 0x25, 4, 0x50, 0, 0, 0xcd, 50]);
    file[0x1100..0x1100 + user.len()].copy_from_slice(&user);
    file[0x1245] = 7; // skip far branch after #GP
    let entry = [
        0x89, 0x25, 0, 0x50, 0, 0, // kernel ESP
        0x89, 0xe6, 0xbf, 0x20, 0x50, 0, 0, 0xb9, 35, 0, 0, 0, 0xf3, 0xa5, // copy frame
        0xca, 124, 0, // RETF 31*4
    ];
    file[0x1200..0x1200 + entry.len()].copy_from_slice(&entry);
    let mut c = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    let words = c.ram()[0x5000..0x50ac]
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        &words[..10],
        &[0x9000 - 140, 0x8000, 0, 0, 56, 8, 0, 0, ret, 27]
    );
    assert!(words[10..41].iter().copied().eq(1..=31));
    assert_eq!(&words[41..], &[0x8000 - 124, 35]);
}

#[test]
fn alignment_faults_only_on_user_operands_and_page_faults_take_priority() {
    let mut file = privilege_guest();
    let setup = [0x0f, 0x20, 0xc0, 0x0d, 0, 0, 4, 0, 0x0f, 0x22, 0xc0]; // CR0.AM
    file.copy_within(0x1000..0x10e0, 0x1000 + setup.len());
    file[0x1000..0x1000 + setup.len()].copy_from_slice(&setup);
    file[0x1488..0x1490].copy_from_slice(&[0x40, 0x12, 8, 0, 0, 0x8e, 1, 0]);
    // Record the #AC error code and preserve the interrupted EAX.
    file[0x1240..0x124a].copy_from_slice(&[0x87, 4, 0x24, 0xab, 0x58, 0x83, 4, 0x24, 5, 0xcf]);
    let user = [
        0x66, 0xb8, 35, 0, 0x8e, 0xd8, 0x8e, 0xc0, 0xbf, 0, 0x50, 0, 0, 0xb8, 1, 2, 3, 4, 0xa3,
        0x21, 0x50, 0, 0, // unaligned store with AC clear
        0x9c, 0x81, 0x0c, 0x24, 0, 0, 4, 0, 0x9d, // EFLAGS.AC
        0xb8, 5, 6, 7, 8, 0xa3, 0x21, 0x50, 0, 0, // #AC before store
        0xa1, 0x21, 0x50, 0, 0, // #AC before load
        0xa3, 0x10, 0x50, 0, 0, // aligned store
        0xa1, 0xff, 0x5f, 0, 0, // #PF on supervisor page
        0xa3, 0xff, 0x5f, 0, 0, // #PF with write bit
        0x0f, 0x10, 5, 0x21, 0x50, 0, 0, // MOVUPS still allowed
        0x89, 0x3d, 0x14, 0x50, 0, 0, 0xcd, 50,
    ];
    file[0x1100..0x1100 + user.len()].copy_from_slice(&user);
    let mut c = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    assert_eq!(
        &c.ram()[0x5000..0x5018],
        [0u32, 0, 5, 7, 0x08070605, 0x5010]
            .map(u32::to_le_bytes)
            .as_flattened()
    );
    assert_eq!(&c.ram()[0x5021..0x5025], &[1, 2, 3, 4]);
    assert_eq!(c.ram()[0x5fff], 0);
}

fn interrupt_guest(sleep: bool) -> XboxCore {
    let mut file = probe::xbe();
    for (i, n) in [44u32, 49, 107, 109, 98, 119, 100, 99]
        .into_iter()
        .enumerate()
    {
        file[0x1800 + i * 4..0x1804 + i * 4].copy_from_slice(&(0x80000000 | n).to_le_bytes());
    }
    let call = |code: &mut Vec<u8>, slot: u8, args: &[u32]| {
        for arg in args.iter().rev() {
            code.push(0x68);
            code.extend(arg.to_le_bytes());
        }
        code.extend([0xff, 0x15, slot * 4, 0x18, 1, 0]);
    };
    const IRQ: u32 = 0x80005100;
    const DPC: u32 = 0x80005200;
    let mut code = vec![];
    call(&mut code, 0, &[3, 0x80005000]); // vector and IRQL
    code.extend([0xa3, 4, 0x50, 0, 0x80]);
    call(&mut code, 2, &[DPC, 0x11300, 0x11223344]);
    call(&mut code, 3, &[IRQ, 0x11200, 0x87654321, 0x33, 23, 0, 1]);
    call(&mut code, 4, &[IRQ]);
    code.extend([0xa3, 8, 0x50, 0, 0x80, 0xa3, 0x40, 1, 0x60, 0xfd]); // enable vblank
    if sleep {
        file[0x1400..0x1408].copy_from_slice(&(-400000i64).to_le_bytes());
        call(&mut code, 7, &[0, 0, 0x11400]);
    } else {
        code.extend([0xb8, 0x78, 0x56, 0x34, 0x12, 0xf4, 0xa3, 12, 0x50, 0, 0x80]);
    }
    call(&mut code, 6, &[IRQ]);
    code.extend([0xa3, 16, 0x50, 0, 0x80]);
    code.extend(STOP);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut isr = vec![
        0xbf, 32, 0x50, 0, 0x80, 0x64, 0x0f, 0xb6, 5, 0x24, 0, 0, 0, 0xab, // IRQL
        0x8b, 0x44, 0x24, 4, 0xab, 0x8b, 0x44, 0x24, 8, 0xab, 0xb8, 1, 0, 0, 0, 0xa3, 0, 1, 0x60,
        0xfd, // W1C
    ];
    call(&mut isr, 5, &[DPC, 55, 66]);
    isr.extend([0xc2, 8, 0]);
    file[0x1200..0x1200 + isr.len()].copy_from_slice(&isr);
    let deferred = [
        0xbf, 48, 0x50, 0, 0x80, 0x64, 0x0f, 0xb6, 5, 0x24, 0, 0, 0, 0xab, 0x8b, 0x44, 0x24, 8,
        0xab, 0x8b, 0x44, 0x24, 12, 0xab, 0x8b, 0x44, 0x24, 16, 0xab, 0xc2, 16, 0,
    ];
    file[0x1300..0x1300 + deferred.len()].copy_from_slice(&deferred);
    XboxCore::boot(Some(&file), RamSize::Retail).unwrap()
}

#[test]
fn kernel_interrupt_dispatches_isr_then_dpc_and_restores_halted_context() {
    for sleep in [false, true] {
        let mut m = interrupt_guest(sleep);
        m.run_frame([Pad::default(); 4]).unwrap();
        let before = m.save_state().unwrap();
        m.load_state(&before).unwrap();
        for _ in 0..if sleep { 2 } else { 1 } {
            m.run_frame([Pad::default(); 4]).unwrap();
        }
        assert_eq!(m.state(), State::Halted);
        let words: Vec<_> = m.ram()[0x5000..0x5200]
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        assert_eq!(&words[0..3], &[23, 0x33, 1]);
        if !sleep {
            assert_eq!(words[3], 0x12345678);
        }
        assert_eq!(words[4], 1);
        assert_eq!(&words[8..11], &[23, 0x80005100, 0x87654321]);
        assert_eq!(&words[12..16], &[2, 0x11223344, 55, 66]);
        assert_eq!(words[68] & 255, 0);
        assert_eq!(words[69], if sleep { 2 } else { 1 });
    }
}

#[test]
fn synchronized_callbacks_defer_the_device_irq_across_save_and_restore() {
    const IRQ: u32 = 0x80005100;
    let mut file = probe::xbe();
    for (i, n) in [109u32, 49, 98, 153, 103, 121].into_iter().enumerate() {
        let slot = 0x1800 + i * 4;
        file[slot..slot + 4].copy_from_slice(&(0x80000000 | n).to_le_bytes());
    }
    let call = |code: &mut Vec<u8>, slot: u8, args: &[u32]| {
        for arg in args.iter().rev() {
            code.push(0x68);
            code.extend(arg.to_le_bytes());
        }
        code.extend([0xff, 0x15, slot * 4, 0x18, 1, 0]);
    };
    let record = |offset| [0xa3, offset, 0x50, 0, 0x80];
    let mut main = Vec::new();
    call(&mut main, 0, &[IRQ, 0x11200, 0, 0x33, 23, 0, 0]);
    call(&mut main, 2, &[IRQ]);
    main.extend([0xa3, 0x40, 1, 0x60, 0xfd]); // enable PCRTC interrupt
    call(&mut main, 3, &[IRQ, 0x11300, 0x12345678]);
    main.extend(record(8));
    call(&mut main, 4, &[]);
    main.extend(record(12));
    main.extend(STOP);
    file[0x1000..0x1000 + main.len()].copy_from_slice(&main);

    // A premature interrupt would observe zero here and clear the status
    // before the synchronized routine can leave its polling loop.
    let mut isr = vec![0xa1, 16, 0x50, 0, 0x80];
    isr.extend(record(20));
    isr.extend([0xb8, 1, 0, 0, 0, 0xa3, 0, 1, 0x60, 0xfd, 0xc2, 8, 0]);
    file[0x1200..0x1200 + isr.len()].copy_from_slice(&isr);

    let mut outer = vec![0x8b, 0x44, 0x24, 4]; // SynchronizeContext
    outer.extend(record(4));
    call(&mut outer, 3, &[IRQ, 0x11400, 7]);
    outer.extend(record(28));
    call(&mut outer, 4, &[]);
    outer.extend(record(24));
    outer.extend([0xb8, 1, 0, 0, 0, 0xc2, 4, 0]);
    file[0x1300..0x1300 + outer.len()].copy_from_slice(&outer);
    let mut inner = Vec::new();
    call(&mut inner, 4, &[]);
    inner.extend(record(0));
    call(&mut inner, 5, &[]); // KeIsExecutingDpc
    inner.extend(record(32));
    inner.extend([0xa1, 0, 1, 0x60, 0xfd, 0x85, 0xc0, 0x74, 0xf7]); // wait for PCRTC
    inner.extend(record(16));
    inner.extend([0xb8, 0, 0xff, 0xff, 0xff, 0xc2, 4, 0]); // FALSE in AL
    file[0x1400..0x1400 + inner.len()].copy_from_slice(&inner);

    let mut m = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(m.state(), State::Running);
    assert_eq!(m.ram()[0x5000], 23);
    assert_eq!(m.ram()[0x5010], 0);
    let pending = m.save_state().unwrap();
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(m.state(), State::Halted);
    let observed: Vec<_> = m.ram()[0x5000..0x5024]
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
        .collect();
    assert_eq!(observed, [23, 0x12345678, 1, 0, 1, 1, 23, 0, 0]);
    let end = m.save_state().unwrap();
    m.load_state(&pending).unwrap();
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(m.save_state().unwrap(), end);
}
