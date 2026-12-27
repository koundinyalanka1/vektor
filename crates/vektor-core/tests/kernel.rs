//! Exercise scheduler deadlines via guest imports, including an entire frame
//! with no runnable thread. No direct host calls to dispatch or wake.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

#[test]
fn guest_resumes_wait_any_at_an_armed_timer_after_save() {
    let mut image = probe::xbe();
    image[0x400] |= 1; // section contains guest-owned handle and result slots
    let mut code = Vec::new();
    let mut slot = 0x11800u32;
    let mut call = |n: u32, args: &[u32], handle: bool| {
        for a in args.iter().rev() {
            code.push(0x68);
            code.extend(a.to_le_bytes());
        }
        if handle {
            code.extend([0xff, 0x35, 4, 0x14, 1, 0]);
        } // push [timer]
        code.extend([0xff, 0x15]);
        code.extend(slot.to_le_bytes());
        let i = slot as usize - 0x10000;
        image[i..i + 4].copy_from_slice(&(0x8000_0000 | n).to_le_bytes());
        slot += 4;
    };
    call(193, &[0x11400, 0, 0, 2], false);
    call(194, &[0x11404, 0, 1], false);
    call(229, &[0x11410, 0, 0, 0, 0, 0, 0], true);
    call(235, &[2, 0x11400, 1, 0, 0, 0], false);
    code.extend([0xa3, 0x20, 0x14, 1, 0]); // index of the signaled handle
    code.extend([0xff, 0x15, 0x10, 0x18, 1, 0]); // KeQueryInterruptTime
    code.extend([0xa3, 0x24, 0x14, 1, 0]);
    code.extend([0x6a, 0, 0xff, 0x15, 0x14, 0x18, 1, 0]);
    image[0x1810..0x1814].copy_from_slice(&0x8000_007du32.to_le_bytes());
    image[0x1814..0x1818].copy_from_slice(&0x8000_0031u32.to_le_bytes());
    image[0x1410..0x1418].copy_from_slice(&(-220_000i64).to_le_bytes());
    image[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut machine = XboxCore::boot(Some(&image), RamSize::Retail).unwrap();
    let step = |m: &mut XboxCore| m.run_frame([Pad::default(); 4]).unwrap();
    step(&mut machine);
    assert_eq!(machine.state(), State::Running);
    let state = machine.save_state().unwrap();
    step(&mut machine);
    assert_eq!(machine.state(), State::Halted);
    let word =
        |m: &XboxCore, addr: usize| u32::from_le_bytes(m.ram()[addr..addr + 4].try_into().unwrap());
    assert_eq!(word(&machine, 0x11420), 1);
    let time = word(&machine, 0x11424);
    assert!((220_000..220_100).contains(&time), "wake time {time}");
    let expected = machine.save_state().unwrap();
    machine.load_state(&state).unwrap();
    step(&mut machine);
    assert_eq!(machine.save_state().unwrap(), expected);
}
