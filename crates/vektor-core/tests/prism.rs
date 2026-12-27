//! Exercise the same XBE, DMA and scanout path as a user-loaded guest.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, prism};
use vektor_loader::Xbe;

#[test]
fn immediate_mode_guest_drives_dma_color_and_depth() {
    let data = prism::xbe();
    let xbe = Xbe::parse(&data).unwrap();
    assert_eq!(xbe.certificate.unwrap().name, "Prism");
    let mut machine = XboxCore::boot(Some(&data), RamSize::Retail).unwrap();
    machine.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(machine.state(), State::Running);
    assert_eq!(machine.gpu_work(), (3164, 318));
    let center = 240 * 640 + 320;
    let offset = 0x800000 + 4 * center;
    let pixel = u32::from_le_bytes(machine.ram()[offset..offset + 4].try_into().unwrap());
    assert_eq!(machine.video()[center], pixel & 0xffffff);
    let zeta = 0xa00000 + 4 * center;
    let depth = u32::from_le_bytes(machine.ram()[zeta..zeta + 4].try_into().unwrap());
    assert!((1..0xffff_ff00).contains(&depth));
    assert_eq!(&machine.ram()[0xa00000..0xa00004], &[0, 255, 255, 255]);
    let initial = machine.video().to_vec();
    machine.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(machine.gpu_work(), (6328, 636));
    assert_ne!(machine.video(), initial);
}
