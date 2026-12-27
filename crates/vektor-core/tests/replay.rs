#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{XboxCore, prism, probe};

#[test]
fn prism_captures_full_depth_and_blend_pass_without_changing_guest_ram() {
    let xbe = prism::xbe();
    let mut machine = XboxCore::boot(Some(&xbe), RamSize::Retail).unwrap();
    let mut reference = XboxCore::boot(Some(&xbe), RamSize::Retail).unwrap();
    machine.enable_replay(true);
    let mut profile = vektor_core::FrameProfile::default();
    for _ in 0..2 {
        profile.instructions = u64::MAX;
        machine
            .run_frame_with_profile([Pad::default(); 4], Some(&mut profile))
            .unwrap();
        assert!(profile.instructions > 0 && profile.instructions < u64::MAX);
        reference.run_frame([Pad::default(); 4]).unwrap();
        let frame = machine.render_pass().unwrap();
        assert_eq!(frame.vertices.len(), 318 * 3);
        assert_eq!(frame.batches.iter().map(|b| b.count).sum::<u32>(), 318 * 3);
        assert!(frame.batches.iter().any(|b| b.pipeline.blend));
        assert!(
            frame
                .batches
                .iter()
                .any(|b| b.pipeline.depth && b.pipeline.write)
        );
        assert_eq!(machine.ram(), reference.ram());
        assert_eq!(machine.video(), reference.video());
        assert_eq!(machine.cycles(), reference.cycles());
        assert_eq!(machine.audio(), reference.audio());
    }
    let saved = machine.save_state().unwrap();
    machine.load_state(&saved).unwrap();
    assert!(machine.render_pass().is_none());
    machine.run_frame([Pad::default(); 4]).unwrap();
    assert!(machine.render_pass().is_some());
}
#[test]
fn skip_direct_scanout() {
    let mut machine = XboxCore::boot(Some(&probe::xbe()), RamSize::Retail).unwrap();
    machine.enable_replay(true);
    machine.run_frame([Pad::default(); 4]).unwrap();
    assert!(machine.render_pass().is_none());
}
