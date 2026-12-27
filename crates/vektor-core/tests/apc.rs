//! Execute real stdcall user APCs in an XBE, including a checkpoint mid-call.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

fn call(code: &mut Vec<u8>, slot: u8, args: &[u32]) {
    for value in args.iter().rev() {
        code.push(0x68);
        code.extend(value.to_le_bytes());
    }
    code.extend([0xff, 0x15, slot * 4, 0x18, 1, 0]);
}

fn fixture() -> Vec<u8> {
    let mut file = probe::xbe();
    for (i, id) in [206u32, 99, 49].into_iter().enumerate() {
        let at = 0x1800 + 4 * i;
        file[at..at + 4].copy_from_slice(&(0x80000000 | id).to_le_bytes());
    }
    let mut code = vec![0xbb, 0x44, 0x33, 0x22, 0x11];
    for (token, spins) in [(11, 1_600_000), (22, 1)] {
        call(
            &mut code,
            0,
            &[u32::MAX - 1, 0x11200, token, spins, token + 1],
        );
    }
    // A non-alertable poll cannot consume either queued job.
    call(&mut code, 1, &[1, 0, 0x80005000]);
    code.extend([0xa1, 0, 0x51, 0, 0x80, 0xa3, 4, 0x51, 0, 0x80]);
    call(&mut code, 1, &[1, 1, 0x80005000]);
    code.extend([0xa3, 8, 0x51, 0, 0x80, 0x89, 0x1d, 12, 0x51, 0, 0x80]);
    call(&mut code, 2, &[0]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let cb = [
        0x31, 0xdb, // scratch EBX
        0x8b, 0x3d, 0, 0x51, 0, 0x80, // EDI = byte index
        0x8b, 0x44, 0x24, 4, 0x89, 0x87, 16, 0x51, 0, 0x80, // first argument
        0x8b, 0x44, 0x24, 12, 0x89, 0x87, 20, 0x51, 0, 0x80, // third
        0x83, 5, 0, 0x51, 0, 0x80, 8, // advance byte index
        0x8b, 0x4c, 0x24, 8, 0x49, 0x75, 0xfd, 0xc2, 12, 0,
    ];
    file[0x1200..0x1200 + cb.len()].copy_from_slice(&cb);
    file
}

#[test]
fn user_apcs_preserve_order_cpu_and_pending_jobs_across_resume() {
    let mut c = XboxCore::boot(Some(&fixture()), RamSize::Retail).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Running);
    assert_eq!(c.ram()[0x5100], 8);
    let saved = c.save_state().unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(c.state(), State::Halted);
    let expected = [16u32, 0, 0xc0, 0x11223344, 11, 12, 22, 23];
    assert_eq!(
        &c.ram()[0x5100..0x5120],
        expected.map(u32::to_le_bytes).as_flattened()
    );
    let final_state = c.save_state().unwrap();
    c.load_state(&saved).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(final_state, c.save_state().unwrap());
}
