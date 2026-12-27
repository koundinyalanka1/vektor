//! Guest code verifies XeLoadSection/XeUnloadSection across a save and reload.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

fn image() -> Vec<u8> {
    let mut file = probe::xbe();
    file.resize(0x2020, 0);
    // Deliberately reverse the section order by VA. The second section is
    // initially absent. The third shares the first half of its head page.
    for (at, v) in [
        (0x10c, 0x4000u32),
        (0x11c, 3),
        (0x438, 5),
        (0x43c, 0x12800),
        (0x440, 0x1800),
        (0x444, 0x2000),
        (0x448, 6),
        (0x454, 0x10a40),
        (0x470, 3),
        (0x474, 0x12000),
        (0x478, 0x800),
        (0x47c, 0x2010),
        (0x480, 4),
        (0x490, 0x10a40),
        (0x1800, 0x80000147),
        (0x1804, 0x80000148),
        (0x1808, 0x80000063),
        (0x180c, 0x80000031),
        (0x2010, 0x12345678),
    ] {
        file[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    file[0x2000..0x2006].copy_from_slice(&[0xb8, 1, 2, 3, 4, 0xc3]);
    file[0x1300..0x1308].copy_from_slice(&(-200000i64).to_le_bytes());
    let mut code = vec![0xbf, 0, 0x50, 0, 0x80]; // EDI result cursor
    let section = |v: &mut Vec<u8>, slot: u8, header: u32| {
        v.push(0x68);
        v.extend(header.to_le_bytes());
        v.extend([0xff, 0x15, slot * 4, 0x18, 1, 0, 0xab]);
    };
    let run = |v: &mut Vec<u8>| v.extend([0xba, 0, 0x28, 1, 0, 0xff, 0xd2, 0xab]);
    let counts =
        |v: &mut Vec<u8>| v.extend([0xa1, 0x50, 4, 1, 0, 0xab, 0xa1, 0x40, 0xa, 1, 0, 0xab]);
    let header = 0x10438;
    counts(&mut code);
    section(&mut code, 1, header); // reject underflow
    section(&mut code, 0, header + 4); // reject non-descriptor
    section(&mut code, 0, header);
    run(&mut code);
    code.extend([0xc7, 5, 1, 0x28, 1, 0, 5, 6, 7, 8]); // modify the immediate
    section(&mut code, 0, header);
    counts(&mut code);
    code.extend([
        0x68, 0, 0x13, 1, 0, 0x6a, 0, 0x6a, 0, 0xff, 0x15, 8, 0x18, 1, 0,
    ]); // 20 ms
    section(&mut code, 1, header);
    run(&mut code);
    section(&mut code, 1, header);
    counts(&mut code);
    code.extend([0xa1, 0, 0x20, 1, 0, 0xab]); // neighbor remains resident
    section(&mut code, 0, header);
    run(&mut code);
    counts(&mut code);
    code.extend([0x6a, 0, 0xff, 0x15, 12, 0x18, 1, 0]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    file
}
#[test]
fn nested_loads_preserve_edits_until_final_unload_then_restore_original_code() {
    let bytes = image();
    let boot = || XboxCore::boot(Some(&bytes), RamSize::Retail).unwrap();
    let mut c = boot();
    assert_eq!(&c.ram()[0x12800..0x12806], &[0; 6]);
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Running);
    let saved = c.save_state().unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    let bad = 0xc000000du32;
    let expected = [
        0, 1, bad, bad, 0, 0x04030201, 0, 2, 2, 0, 0x08070605, 0, 0, 1, 0x12345678, 0, 0x04030201,
        1, 2,
    ];
    assert_eq!(
        &c.ram()[0x5000..0x5000 + expected.len() * 4],
        expected.map(u32::to_le_bytes).as_flattened()
    );
    let mut resumed = boot();
    resumed.load_state(&saved).unwrap();
    resumed.run_frame([Pad::default(); 4]).unwrap();
    assert!(resumed.save_state().unwrap() == c.save_state().unwrap());
}

#[test]
fn final_unload_revokes_execution_on_a_shared_page_and_unmaps_private_tail() {
    use vektor_common::Fault;
    for (access, fault) in [
        ([0xba, 0, 0x28, 1, 0, 0xff, 0xd2], Fault::Execute(0x12800)),
        ([0xa1, 0, 0x30, 1, 0, 0x90, 0x90], Fault::Read(0x13000)),
    ] {
        let mut bytes = image();
        let mut code = vec![
            0x68, 0x38, 4, 1, 0, 0xff, 0x15, 0, 0x18, 1, 0, // load
            0xba, 0, 0x28, 1, 0, 0xff, 0xd2, // cache the code
            0x68, 0x38, 4, 1, 0, 0xff, 0x15, 4, 0x18, 1, 0, // unload
        ];
        code.extend(access);
        bytes[0x1000..0x1000 + code.len()].copy_from_slice(&code);
        let mut c = XboxCore::boot(Some(&bytes), RamSize::Retail).unwrap();
        assert_eq!(c.run_frame([Pad::default(); 4]), Err(fault));
        assert_eq!(&c.ram()[0x12000..0x12004], &0x12345678u32.to_le_bytes());
    }
}

#[test]
fn kernel_reports_the_live_image_stack_and_current_thread() {
    let mut bytes = probe::xbe();
    for (i, id) in [217u32, 181, 256, 174, 49].into_iter().enumerate() {
        let at = 0x1800 + 4 * i;
        bytes[at..at + 4].copy_from_slice(&(0x80000000 | id).to_le_bytes());
    }
    let out = 0x80005000u32;
    let mut code = vec![
        0xbf, 0, 0x50, 0, 0x80, 0xc7, 0x47, 28, 36, 0, 0, 0, 0xc7, 0x47, 64, 12, 0, 0, 0,
    ];
    for (slot, args) in [
        (0, vec![0x11032, out]),
        (1, vec![out + 28]),
        (2, vec![out + 64]),
        (3, vec![0x11000]),
        (4, vec![0]),
    ] {
        for p in args.into_iter().rev() {
            code.push(0x68);
            code.extend(p.to_le_bytes());
        }
        code.extend([0xff, 0x15, slot * 4, 0x18, 1, 0, 0x89, 0x47, 76 + slot * 4]);
    }
    bytes[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut c = XboxCore::boot(Some(&bytes), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    let stats = c.ram()[0x5000..0x505c]
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        &stats[..9],
        &[
            0x11000, 0x10000, 0x20, 4096, 0x1000, 0x20, 0x1000000, 36, 16384
        ]
    );
    assert_eq!(&stats[14..], &[16, 2, 12, 1, 0, 0, 0, 0, 1]);
}
