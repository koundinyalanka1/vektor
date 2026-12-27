//! Build one DMA descriptor using both guest aliases of instance RAM.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

#[test]
fn gpu_and_cpu_share_physical_instances_after_restore() {
    let mut file = probe::xbe();
    file[0x1800..0x1804].copy_from_slice(&0x800000a8u32.to_le_bytes());
    file[0x1808..0x180c].copy_from_slice(&0x80000063u32.to_le_bytes());
    file[0x1820..0x1828].copy_from_slice(&(-166667i64).to_le_bytes());
    let mut code = vec![
        0x68, 0, 0x51, 0, 0x80, // padding
        0x6a, 0xff, 0xff, 0x15, 0, 0x18, 1, 0, // claim all
        0xa3, 4, 0x51, 0, 0x80, 0xc7, 0, 2, 0, 0, 0, // flags through kernel alias
        0xc7, 0x40, 8, 0, 0x60, 0, 0, // base
    ];
    for (address, value) in [
        (0xfd71_0004u32, 7u32), // limit through PRAMIN
        (0x8000_6000, 0x40050),
        (0x8000_6004, 0x12345678), // SET_REFERENCE
        (0xfd00_2504, 1),
        (0xfd00_3204, 0x100),
        (0xfd00_322c, 0x1000),
        (0xfd00_3250, 1),
        (0xfd00_3220, 1),
        (0xfd00_3200, 1),
        (0xfd00_3240, 8),
    ] {
        if address == 0xfd00_3240 {
            // Suspend before PUT so the descriptor is present at checkpoint.
            code.extend([
                0x68, 0x20, 0x18, 1, 0, 0x6a, 0, 0x6a, 0, 0xff, 0x15, 8, 0x18, 1, 0,
            ]);
        }
        code.extend([0xc7, 5]);
        code.extend(address.to_le_bytes());
        code.extend(value.to_le_bytes());
    }
    code.extend([
        0xa1, 0x48, 0x32, 0, 0xfd, // read reference back
        0xa3, 8, 0x51, 0, 0x80, 0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0,
    ]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    for size in [RamSize::Retail, RamSize::Debug] {
        let mut core = XboxCore::boot(Some(&file), size).unwrap();
        core.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(core.state(), State::Running);
        assert_eq!(core.gpu_work(), (0, 0));
        let state = core.save_state().unwrap();
        core.load_state(&state).unwrap();
        core.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(core.state(), State::Halted);
        assert_eq!(core.gpu_work(), (2, 0));
        let word = |at: usize| u32::from_le_bytes(core.ram()[at..at + 4].try_into().unwrap());
        let base = size.bytes() - 65536;
        assert_eq!(word(0x5100), 65536);
        assert_eq!(word(0x5104), 0x80000000 + base as u32);
        assert_eq!(word(0x5108), 0x12345678);
        assert_eq!((word(base), word(base + 4), word(base + 8)), (2, 7, 0x6000));
    }
}

#[test]
fn firmware_exit_runs_all_registered_callbacks_in_descending_priority() {
    let mut file = probe::xbe();
    file[0x1800..0x1804].copy_from_slice(&0x8000002fu32.to_le_bytes());
    file[0x400] |= 1;
    let mut code = vec![];
    for (index, priority) in [2i32, 7, 9, -1].into_iter().enumerate() {
        let ptr = 0x11400u32 + 16 * index as u32;
        for (offset, value) in [(0u32, 0x11300), (4, priority as u32)] {
            code.extend([0xc7, 5]);
            code.extend((ptr + offset).to_le_bytes());
            code.extend(value.to_le_bytes());
        }
        code.extend([0x6a, 1, 0x68]);
        code.extend(ptr.to_le_bytes());
        code.extend([0xff, 0x15, 0, 0x18, 1, 0]);
    }
    // Remove the third registration. Termination becomes a callback chain.
    code.extend([0x6a, 0, 0x68, 0x20, 0x14, 1, 0, 0xff, 0x15, 0, 0x18, 1, 0]);
    code.extend([0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let callback = [
        0x8b, 0x44, 0x24, 4, // mov eax,[esp+4]
        0x8b, 0x40, 4, // mov eax,[eax+4]
        0xc1, 0x25, 0, 0x51, 0, 0x80, 8, // shl dword [result],8
        8, 0x05, 0, 0x51, 0, 0x80, // or byte [result],al
        0xc2, 4, 0,
    ];
    file[0x1300..0x1300 + callback.len()].copy_from_slice(&callback);
    let mut core = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Halted);
    assert_eq!(&core.ram()[0x5100..0x5104], &[255, 2, 7, 0]);
}
