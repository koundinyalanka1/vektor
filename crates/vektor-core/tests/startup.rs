//! Thread startup obligations exercised by runtime-linked guests.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

#[test]
fn initial_thread_can_return_while_a_system_startup_routine_reads_stack_tls() {
    let mut bytes = probe::xbe();
    bytes[0x1800..0x1804].copy_from_slice(&0x800000ffu32.to_le_bytes());
    let mut code = vec![];
    for arg in [
        0x80005000u32,
        0,
        16384,
        36,
        0,
        0x11223344,
        0xaabbccdd,
        0,
        0,
        0x11100,
    ]
    .into_iter()
    .rev()
    {
        code.push(0x68);
        code.extend(arg.to_le_bytes());
    }
    code.extend([0xff, 0x15, 0, 0x18, 1, 0, 0xc3]);
    bytes[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let worker = [
        0xbf, 4, 0x50, 0, 0x80, // result cursor
        0x64, 0xa1, 4, 0, 0, 0, 0xab, // TIB.StackBase
        0x64, 0xa1, 0x28, 0, 0, 0, 0x8b, 0x40, 0x28, 0xab, // current KTHREAD.TlsData
        0x8d, 0x48, 4, 0x89, 8, // write aligned self-reference
        0x64, 0xa1, 4, 0, 0, 0, 0x8b, 0x40, 0xdc, 0xab, // reload through index -9
        0x8b, 0, 0xab, // zero fill
        0x89, 0xe0, 0xab, // initial ESP
        0x8b, 0x44, 0x24, 4, 0xab, // StartRoutine
        0x8b, 0x44, 0x24, 8, 0xab, // StartContext
        0xc2, 8, 0,
    ];
    bytes[0x1100..0x1100 + worker.len()].copy_from_slice(&worker);
    let mut c = XboxCore::boot(Some(&bytes), RamSize::Retail).unwrap();
    c.enable_kernel_trace();
    c.run_frame([Pad::default(); 4]).unwrap();
    let result = c.ram()[0x5004..0x5020]
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(result[1] + 36, result[0]);
    assert_eq!(result[2], result[1] + 4);
    assert_eq!(result[2] & 15, 0);
    assert_eq!(result[3], 0);
    assert!(result[4] + 12 <= result[1]);
    assert_eq!(&result[5..], &[0x11223344, 0xaabbccdd]);
    assert_eq!(
        c.take_kernel_trace().filter(|e| e.ordinal == 258).count(),
        2
    );
    assert_eq!(c.state(), State::Halted);
}
