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

#[test]
fn fixed_function_prism_submits_matrix_constants_and_restores_materials() {
    let xbe = prism::fixed_xbe();
    let mut c = XboxCore::boot(Some(&xbe), RamSize::Retail).unwrap();
    c.enable_replay(true);
    c.run_frame([Pad::default(); 4]).unwrap();
    let pass = c.render_pass().unwrap();
    assert!(pass.valid_modules());
    assert_eq!(pass.vertices.len(), 318 * 3);
    let rows = pass.constants.as_ref().unwrap();
    assert_eq!(rows[96], [0.75, 0., 0., 80.]);
    assert_eq!(rows[97], [0., 0.75, 0., 60.]);
    assert_eq!(c.video()[0], 0);
    assert!(c.video()[240 * 640..241 * 640].iter().any(|&v| v != 0));
    let state = c.save_state().unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    let expected = c.video().to_vec();
    c.load_state(&state).unwrap();
    c.run_frame([Pad::default(); 4]).unwrap();
    assert!(c.render_pass().unwrap().valid_modules());
    assert_eq!(c.video(), expected);
}

#[test]
fn programmable_window_coordinates_normal_input_and_rectangle_texture() {
    let mut machine = XboxCore::boot(Some(&prism::panels_xbe()), RamSize::Retail).unwrap();
    machine.enable_replay(true);
    machine.run_frame([Pad::default(); 4]).unwrap();
    let scene = machine.render_pass().unwrap();
    assert!(scene.valid_modules());
    assert_eq!(scene.vertices.len(), 12);
    let sampler = scene.sampler().unwrap();
    assert!(!sampler.normalized && sampler.linear);
    assert_eq!(scene.vertices[1][3], 2.);
    let pixel = |x: usize| machine.video()[240 * 640 + x] & 0xffffff;
    assert_ne!(pixel(280), 0);
    assert_ne!(pixel(590), 0);
    assert_eq!(pixel(320), 0);
    assert_ne!(pixel(280), pixel(580));
}
