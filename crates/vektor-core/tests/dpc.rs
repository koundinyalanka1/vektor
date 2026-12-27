//! End-to-end DPC execution through actual Xbox kernel import thunks.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

fn fixture(spins: u32) -> Vec<u8> {
    let mut data = probe::xbe();
    for (i, n) in [107u32, 119, 121, 103, 49, 129, 161]
        .into_iter()
        .enumerate()
    {
        let offset = 0x1800 + i * 4;
        data[offset..offset + 4].copy_from_slice(&(0x80000000 | n).to_le_bytes());
    }
    let call = |i: u8| [0xff, 0x15, 4 * i, 0x18, 1, 0];
    let dpc = 0x80005000u32;
    let mut code = vec![0x6a, 42, 0x68]; // Context and deferred routine
    code.extend(0x11200u32.to_le_bytes());
    code.push(0x68);
    code.extend(dpc.to_le_bytes());
    code.extend(call(0)); // initialize
    code.extend(call(5)); // IRQL 2 prevents immediate dispatch
    code.extend([0x6a, 9, 0x6a, 7, 0x68]);
    code.extend(dpc.to_le_bytes());
    code.extend(call(1)); // insert
    code.extend([0xbb, 0x44, 0x33, 0x22, 0x11]); // EBX must survive the callback
    code.extend([0x31, 0xc9]); // ecx = PASSIVE_LEVEL
    code.extend(call(6));
    code.extend([0x89, 0x1d, 0x18, 0x51, 0, 0x80]); // restored ebx
    code.extend(call(2));
    code.extend([0xa3, 0x1c, 0x51, 0, 0x80]);
    code.extend([0x6a, 0]);
    code.extend(call(4));
    data[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut cb = vec![0x31, 0xdb]; // clobber EBX
    for n in 0..4 {
        cb.extend([0x8b, 0x44, 0x24, 4 + 4 * n, 0xa3, 4 * n, 0x51, 0, 0x80]);
    }
    cb.extend(call(2)); // KeIsExecutingDpc
    cb.extend([0xa3, 0x10, 0x51, 0, 0x80]);
    cb.extend(call(3)); // KeGetCurrentIrql
    cb.extend([0xa3, 0x14, 0x51, 0, 0x80, 0xb9]);
    cb.extend(spins.to_le_bytes());
    cb.extend([0x49, 0x75, 0xfd, 0xc2, 16, 0]); // dec ecx, jnz, ret 16
    data[0x1200..0x1200 + cb.len()].copy_from_slice(&cb);
    data
}
fn verify(core: &XboxCore) {
    assert_eq!(core.state(), State::Halted);
    let results = [0x80005000u32, 42, 7, 9, 1, 2, 0x11223344, 0];
    assert_eq!(
        &core.ram()[0x5100..0x5120],
        results.map(u32::to_le_bytes).as_flattened()
    );
    assert_eq!(core.ram()[0x5002], 0);
}
#[test]
fn deferred_routine_preserves_interrupted_cpu() {
    let mut core = XboxCore::boot(Some(&fixture(1)), RamSize::Retail).unwrap();
    core.enable_kernel_trace();
    core.run_frame([Pad::default(); 4]).unwrap();
    verify(&core);
    let sequence: Vec<_> = core.take_kernel_trace().map(|c| c.ordinal).collect();
    assert_eq!(sequence, [107, 129, 119, 161, 121, 103, 121, 49]);
}
#[test]
fn restore_in_middle_of_callback() {
    let mut core = XboxCore::boot(Some(&fixture(1_600_000)), RamSize::Retail).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Running);
    assert_eq!(core.ram()[0x5114], 2);
    let checkpoint = core.save_state().unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    verify(&core);
    let final_state = core.save_state().unwrap();
    core.load_state(&checkpoint).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    verify(&core);
    assert_eq!(core.save_state().unwrap(), final_state);
}
