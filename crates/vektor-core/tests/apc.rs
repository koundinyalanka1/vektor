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

#[test]
fn pending_write_survives_save_then_read_wakes_alertable_delay() {
    let mut file = probe::xbe();
    for (i, id) in [190u32, 189, 236, 233, 219, 99, 49].into_iter().enumerate() {
        let at = 0x1800 + 4 * i;
        file[at..at + 4].copy_from_slice(&(0x80000000 | id).to_le_bytes());
    }
    let name = br"U:\async";
    for (at, v) in [
        (0x1404, 0x11410u32),
        (0x1410, name.len() as u32 * 0x10001),
        (0x1414, 0x11420),
        (0x1430, 0x11223344),
    ] {
        file[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    file[0x1420..0x1420 + name.len()].copy_from_slice(name);
    file[0x1440..0x1448].copy_from_slice(&(-162000i64).to_le_bytes());
    file[0x1448..0x1450].copy_from_slice(&(-200000i64).to_le_bytes());
    let out = 0x80005200;
    let mut code = Vec::new();
    call(
        &mut code,
        0,
        &[out, 0xc0000000, 0x11400, out + 8, 0, 0, 0, 3, 0x40],
    );
    call(&mut code, 1, &[out + 4, 0, 1, 1]); // create initially signalled auto-reset event
    call(&mut code, 5, &[0, 0, 0x11440]); // submit near end of first frame
    call(&mut code, 2, &[4, 8, 0, 0, out + 16, 0x11430, 4, 0]);
    code.extend([0xa3, 24, 0x52, 0, 0x80]);
    call(&mut code, 3, &[8, 0, 0]); // waits for write completion
    code.extend([0xa3, 28, 0x52, 0, 0x80]);
    call(
        &mut code,
        4,
        &[4, 0, 0x11300, 0x5678, out + 32, out + 40, 4, 0x11450],
    );
    code.extend([0xa3, 44, 0x52, 0, 0x80]);
    call(&mut code, 5, &[1, 1, 0x11448]);
    code.extend([0xa3, 48, 0x52, 0, 0x80]);
    call(&mut code, 6, &[0]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut callback = Vec::new();
    for i in 0..3 {
        callback.extend([0x8b, 0x44, 0x24, 4 + 4 * i, 0xa3, 52 + 4 * i, 0x52, 0, 0x80]);
    }
    callback.extend([0xc2, 12, 0]);
    file[0x1300..0x1300 + callback.len()].copy_from_slice(&callback);
    let mut core = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    let words = |c: &XboxCore| {
        c.ram()[0x5200..0x5240]
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect::<Vec<_>>()
    };
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(&words(&core)[..8], &[4, 8, 0, 2, 0x103, 0, 0x103, 0]);
    let pending = core.save_state().unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Halted);
    assert_eq!(
        words(&core),
        [
            4,
            8,
            0,
            2,
            0,
            4,
            0x103,
            0,
            0,
            4,
            0x11223344,
            0x103,
            0xc0,
            0x5678,
            out + 32,
            0
        ]
    );
    let complete = core.save_state().unwrap();
    core.load_state(&pending).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.save_state().unwrap(), complete);
}

#[test]
fn timer_dpc_can_wake_the_only_waiter_across_two_checkpoints() {
    let mut file = probe::xbe();
    for (i, id) in [108u32, 113, 107, 149, 159, 145, 49, 0]
        .into_iter()
        .enumerate()
    {
        let at = 0x1800 + i * 4;
        let word = if id == 0 { 0 } else { 0x80000000 | id };
        file[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
    let event = 0x80005300;
    let timer = event + 32;
    let dpc = event + 80;
    let mut code = Vec::new();
    call(&mut code, 0, &[event, 1, 0]);
    call(&mut code, 1, &[timer, 0]);
    call(&mut code, 2, &[dpc, 0x11300, event]);
    call(&mut code, 3, &[timer, (-300000i32) as u32, u32::MAX, dpc]);
    call(&mut code, 4, &[event, 0, 0, 0, 0]);
    code.extend([0xa3, 120, 0x53, 0, 0x80]);
    call(&mut code, 6, &[0]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut cb = vec![
        0x8b, 0x44, 0x24, 8, 0xa3, 112, 0x53, 0, 0x80, // save context
        0xb9,
    ];
    cb.extend(900_000u32.to_le_bytes());
    cb.extend([0x49, 0x75, 0xfd]);
    call(&mut cb, 5, &[event, 0, 0]);
    cb.extend([0xa3, 116, 0x53, 0, 0x80, 0xc2, 16, 0]);
    file[0x1300..0x1300 + cb.len()].copy_from_slice(&cb);
    let mut c = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    let step = |c: &mut XboxCore| c.run_frame([Pad::default(); 4]).unwrap();
    let read = |c: &XboxCore, i: usize| {
        u32::from_le_bytes(c.ram()[0x5300 + i..0x5304 + i].try_into().unwrap())
    };
    step(&mut c);
    assert_eq!(read(&c, 32), 0x010a0008);
    let waiting = c.save_state().unwrap();
    step(&mut c);
    assert_eq!(c.state(), State::Running);
    assert_eq!(read(&c, 112), event);
    let active = c.save_state().unwrap();
    step(&mut c);
    assert_eq!(c.state(), State::Halted);
    assert_eq!(
        [read(&c, 4), read(&c, 36), read(&c, 116), read(&c, 120)],
        [0, 1, 0, 0]
    );
    let done = c.save_state().unwrap();
    c.load_state(&waiting).unwrap();
    step(&mut c);
    assert!(c.save_state().unwrap() == active);
    c.load_state(&active).unwrap();
    step(&mut c);
    assert!(c.save_state().unwrap() == done);
}

#[test]
fn storage_calls_through_stdcall_publish_metadata_before_completion() {
    let mut file = probe::xbe();
    for (i, id) in [190u32, 226, 211, 210, 218, 198, 189, 196, 233, 49, 0]
        .into_iter()
        .enumerate()
    {
        let at = 0x1800 + 4 * i;
        let import = if id == 0 { 0 } else { 0x80000000 | id };
        file[at..at + 4].copy_from_slice(&import.to_le_bytes());
    }
    let name = br"U:\saved";
    for (at, v) in [
        (0x1404, 0x11410u32),
        (0x1410, name.len() as u32 * 0x10001),
        (0x1414, 0x11420),
        (0x1430, 777),
        (0x1438, 63),
    ] {
        file[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    file[0x1420..0x1420 + name.len()].copy_from_slice(name);
    let mut code = Vec::new();
    let out = 0x80005200;
    let io = out + 8;
    call(
        &mut code,
        0,
        &[out, 0xc0000000, 0x11400, io, 0, 0, 0, 3, 0x60],
    );
    call(&mut code, 1, &[4, io, 0x11430, 8, 20]);
    call(&mut code, 1, &[4, io, 0x11438, 8, 14]);
    call(&mut code, 2, &[4, io, out + 16, 8, 14]);
    call(&mut code, 2, &[4, io, out + 24, 24, 5]);
    call(&mut code, 3, &[0x11400, out + 48]);
    call(&mut code, 4, &[4, io, out + 104, 24, 3]);
    call(&mut code, 5, &[4, out + 128]);
    call(&mut code, 6, &[out + 4, 0, 1, 0]);
    call(
        &mut code,
        7,
        &[4, 8, 0, 0, io, 0x70000, 0, 0, out + 136, 24],
    );
    call(&mut code, 8, &[8, 0, 0]);
    call(&mut code, 9, &[0]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut core = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Halted);
    let result = core.ram()[0x5200..0x52a0]
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(&result[..12], &[4, 8, 0, 24, 63, 0, 16384, 0, 777, 0, 1, 0]);
    assert_eq!(&result[20..26], &[16384, 0, 777, 0, 0x80, 0]);
    assert_eq!(
        &result[26..],
        &[2048, 0, 2047, 0, 32, 512, 0, 0, 2048, 0, 12, 1, 32, 512]
    );
}
