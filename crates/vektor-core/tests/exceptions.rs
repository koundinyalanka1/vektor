//! Guest-side registration lists for the Xbox RTL software exception ABI.
#![forbid(unsafe_code)]
use vektor_common::{Fault, Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

fn image() -> Vec<u8> {
    let mut data = probe::xbe();
    data[0x400] = 7;
    for (i, n) in [302u32, 49, 99, 265, 303].into_iter().enumerate() {
        let p = 0x1800 + i * 4;
        data[p..p + 4].copy_from_slice(&(0x80000000 | n).to_le_bytes());
    }
    data[0x1500..0x1504].copy_from_slice(&0x12345678u32.to_le_bytes());
    data[0x1560..0x1568].copy_from_slice(&(-200000i64).to_le_bytes());
    let entry = [
        0x68, 0, 0x13, 1, 0, 0x6a, 0xff, // tail handler and end marker
        0x89, 0xe0, 0x68, 0, 0x12, 1, 0, 0x50, // head handler and next
        0x64, 0x89, 0x25, 0, 0, 0, 0, // FS:[0] = ESP
        0x68, 0, 0x15, 1, 0, 0xff, 0x15, 0, 0x18, 1, 0, // RtlRaiseException
        0xa3, 0, 0x16, 1, 0, // record resumed EAX
        0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0,
    ];
    data[0x1000..0x1000 + entry.len()].copy_from_slice(&entry);
    let first = [
        0xff, 0x05, 4, 0x16, 1, 0, // count visits
        0xb8, 1, 0, 0, 0, 0xc3, // ExceptionContinueSearch
    ];
    data[0x1200..0x1200 + first.len()].copy_from_slice(&first);
    let second = [
        0x68, 0x60, 0x15, 1, 0, 0x6a, 0, 0x6a, 0, 0xff, 0x15, 8, 0x18, 1,
        0, // KeDelayExecutionThread for 20 ms
        0x8b, 0x44, 0x24, 12, // eax = context
        0xc7, 0x80, 0x1c, 2, 0, 0, 0xbe, 0xba, 0xfe, 0xca, // context.Eax = 0xcafebabe
        0x31, 0xc0, 0xc3, // ExceptionContinueExecution
    ];
    data[0x1300..0x1300 + second.len()].copy_from_slice(&second);
    data
}
fn word(m: &XboxCore, p: usize) -> u32 {
    u32::from_le_bytes(m.ram()[p..p + 4].try_into().unwrap())
}
fn machine(data: &[u8]) -> XboxCore {
    XboxCore::boot(Some(data), RamSize::Retail).unwrap()
}
#[test]
fn resume_after_second_handler_changes_context_across_save() {
    let guest = image();
    let mut m = machine(&guest);
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(m.state(), State::Running);
    assert_eq!(word(&m, 0x11604), 1);
    assert_eq!(word(&m, 0x1150c), 0x11021);
    let saved = m.save_state().unwrap();
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(m.state(), State::Halted);
    assert_eq!(word(&m, 0x11600), 0xcafebabe);
    let end = m.save_state().unwrap();
    let mut restored = machine(&guest);
    restored.load_state(&saved).unwrap();
    restored.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(restored.save_state().unwrap(), end);
}

#[test]
fn noncontinuable_and_unhandled_exceptions_report_guest_code() {
    let mut guest = image();
    guest[0x1504] = 1;
    let mut m = machine(&guest);
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(
        m.run_frame([Pad::default(); 4]),
        Err(Fault::GuestException {
            code: 0x12345678,
            address: 0x11021
        })
    );
    let code = [0x68, 0x12, 0x34, 0x56, 0x78, 0xff, 0x15, 16, 0x18, 1, 0];
    guest[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut m = machine(&guest);
    assert_eq!(
        m.run_frame([Pad::default(); 4]),
        Err(Fault::GuestException {
            code: 0x78563412,
            address: 0x1100b
        })
    );
}

#[test]
fn capture_has_xbox_control_registers_and_float_image() {
    let mut guest = image();
    let code = [
        0xb8, 0x12, 0x34, 0x56, 0x78, 0xd9, 0xe8, // FLD1
        0x68, 0, 0x19, 1, 0, 0xff, 0x15, 12, 0x18, 1, 0, 0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0,
    ];
    guest[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut m = machine(&guest);
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(word(&m, 0x11900), 0x1000b);
    assert_eq!(word(&m, 0x11900 + 28), 0x1f80);
    assert_eq!(word(&m, 0x11900 + 4 + 32 + 4), 0x80000000);
    assert_eq!(word(&m, 0x11900 + 540), 0x78563412);
    assert_eq!(word(&m, 0x11900 + 548), 0x11012);
    assert_eq!(word(&m, 0x11900 + 552), 8);
    assert_eq!(word(&m, 0x11900 + 564), 16);
}
#[test]
fn cyclic_registration_is_rejected() {
    let mut guest = image();
    // Before returning ContinueSearch, overwrite the current next pointer
    // with the address of the same registration.
    let code = [0x8b, 0x44, 0x24, 8, 0x89, 0x00, 0xb8, 1, 0, 0, 0, 0xc3];
    guest[0x1200..0x1200 + code.len()].copy_from_slice(&code);
    assert_eq!(
        machine(&guest).run_frame([Pad::default(); 4]),
        Err(Fault::Unsupported("invalid Xbox exception frame"))
    );
}

#[test]
fn executive_exports_use_the_registration_chain_and_status_record() {
    let mut guest = image();
    guest[0x1800..0x1804].copy_from_slice(&0x8000001au32.to_le_bytes());
    let mut m = machine(&guest);
    for _ in 0..2 {
        m.run_frame([Pad::default(); 4]).unwrap();
    }
    assert_eq!(m.state(), State::Halted);
    assert_eq!(word(&m, 0x11600), 0xcafebabe);
    guest[0x1800..0x1804].copy_from_slice(&0x8000001bu32.to_le_bytes());
    let code = [0x68, 0x34, 0x12, 0, 0xc0, 0xff, 0x15, 0, 0x18, 1, 0];
    guest[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    let mut m = machine(&guest);
    assert_eq!(
        m.run_frame([Pad::default(); 4]),
        Err(Fault::GuestException {
            code: 0xc0001234,
            address: 0x1100b
        })
    );
}
