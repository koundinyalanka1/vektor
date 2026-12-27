//! Original guest allocates three pages, persists them, then clears the
//! middle page. The replacement XBE receives only the outer two pages.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

fn launch(routine: u8) -> Vec<u8> {
    let mut data = probe::xbe();
    for (i, n) in [165u32, 178, 164, 49, 4, 180, 1].into_iter().enumerate() {
        let p = 0x1800 + i * 4;
        data[p..p + 4].copy_from_slice(&(0x80000000 | n).to_le_bytes())
    }
    let code = [
        0x68, 0, 0x30, 0, 0, 0xff, 0x15, 0, 0x18, 1, 0, // MmAllocateContiguousMemory
        0x89, 0xc3, // ebx = pointer
        0xc7, 0x03, 0x11, 0, 0, 0, 0xc7, 0x83, 0, 0x10, 0, 0, 0x22, 0, 0, 0, 0xc7, 0x83, 0, 0x20,
        0, 0, 0x33, 0, 0, 0, 0x8b, 0x0d, 8, 0x18, 1, 0, 0x89, 0x19, // *LaunchDataPage = ebx
        0x53, 0xff, 0x15, 0x10, 0x18, 1, 0, // AvSetSavedDataAddress
        0x6a, 1, 0x68, 0, 0x30, 0, 0, 0x53, 0xff, 0x15, 4, 0x18, 1, 0, 0x6a, 0, 0x68, 0, 0x10, 0,
        0, 0x8d, 0x83, 0, 0x10, 0, 0, 0x50, 0xff, 0x15, 4, 0x18, 1, 0, 0x6a, routine, 0xff, 0x15,
        12, 0x18, 1, 0,
    ];
    data[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    data
}
fn word(core: &XboxCore, p: usize) -> u32 {
    u32::from_le_bytes(core.ram()[p..p + 4].try_into().unwrap())
}
fn machine(data: &[u8]) -> XboxCore {
    XboxCore::boot(Some(data), RamSize::Retail).unwrap()
}
#[test]
fn requested_quick_reboot_and_checkpoint_restore_have_distinct_memory_semantics() {
    let guest = launch(2);
    let mut m = machine(&guest);
    let cold = m.save_state().unwrap();
    m.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(m.state(), State::Halted);
    assert!(m.quick_reboot_requested());
    let variable = word(&m, 0x11808) as usize & 0x7fff_ffff;
    let target = word(&m, variable);
    let pa = target as usize & 0x7fff_ffff;
    assert!(pa > 0);
    assert_eq!(word(&m, pa + 4096), 0x22);
    let requested = m.save_state().unwrap();
    m.load_state(&requested).unwrap();
    assert_eq!(m.save_state().unwrap(), requested);
    m.load_state(&cold).unwrap();
    assert_eq!(word(&m, variable), 0);
    assert_eq!(word(&m, pa), 0);
    m.load_state(&requested).unwrap();
    let ram = m.ram_ptr();
    m.reset(machine(&guest)).unwrap();
    assert!(!m.quick_reboot_requested());
    assert_eq!(m.ram_ptr(), ram);
    assert_eq!(word(&m, variable), target);
    assert_eq!(word(&m, pa), 0x11);
    assert_eq!(word(&m, pa + 4096), 0);
    assert_eq!(word(&m, pa + 8192), 0x33);
    m.reset(machine(&guest)).unwrap();
    assert_eq!(word(&m, variable), 0);
    assert_eq!(word(&m, pa), 0);
    m.load_state(&requested).unwrap();
    m.reset(machine(&launch(0))).unwrap();
    assert_eq!(word(&m, variable), 0);
    assert_eq!(word(&m, pa), 0);
}

#[test]
fn ordinary_firmware_exit_stays_cold() {
    let guest = launch(1);
    let mut m = machine(&guest);
    m.run_frame([Pad::default(); 4]).unwrap();
    assert!(!m.quick_reboot_requested());
    let variable = word(&m, 0x11808) as usize & 0x7fff_ffff;
    assert_ne!(word(&m, variable), 0);
    m.reset(machine(&guest)).unwrap();
    assert_eq!(word(&m, variable), 0);
}
