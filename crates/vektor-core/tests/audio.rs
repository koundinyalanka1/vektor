#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

#[test]
fn guest_programs_ac97_and_acknowledges_completion_after_sleep() {
    let mut machine = XboxCore::boot(Some(&probe::audio_xbe()), RamSize::Retail).unwrap();
    let mut expected = [0; 1600];
    for block in expected.chunks_exact_mut(800) {
        block[0] = 4096;
        block[201] = -8192;
        block[798] = -2048;
        block[799] = 2048;
    }
    machine.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(machine.audio(), &expected);
    assert_eq!(machine.state(), State::Running);
    assert!(machine.aci_irq());
    machine.run_frame([Pad::default(); 4]).unwrap();
    expected[400..].fill(0);
    assert_eq!(machine.audio(), &expected);
    assert_eq!(machine.state(), State::Halted);
    assert_eq!(
        &machine.ram()[0x230000..0x230008],
        &[15, 0, 0, 0, 2, 0, 0, 0]
    );
    assert!(!machine.aci_irq());
    machine.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(machine.audio(), [0; 1600]);
}
