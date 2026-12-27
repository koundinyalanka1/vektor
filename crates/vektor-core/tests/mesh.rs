//! Independent NV097 test built from the pinned NXDK toolchain in CI.
#![forbid(unsafe_code)]
use std::path::Path;
use vektor_common::{Pad, RamSize, WIDTH};
use vektor_core::{State, XboxCore};

fn check_mesh(machine: &XboxCore) {
    let pixels = machine.video();
    assert!(
        pixels[..80 * WIDTH]
            .iter()
            .any(|c| c & 0xffffff == 0xffffff)
    );
    let mut shades = std::collections::BTreeSet::new();
    let mut count = 0;
    for y in 120..360 {
        for x in 100..540 {
            let rgb = pixels[y * WIDTH + x] & 0xffffff;
            if rgb != 0x202020 {
                count += 1;
                shades.insert(rgb);
            }
        }
    }
    assert!(count > 6000 && count < 65000, "mesh covered {count} pixels");
    assert!(shades.len() > 100, "mesh used only {} colors", shades.len());
}

#[test]
#[ignore = "requires the unmodified NXDK mesh sample built at target/mesh-runtime"]
fn textured_indexed_mesh_rotates_and_restores_exactly() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/mesh-runtime/default.xbe");
    let mut m = XboxCore::load(Some(&path), RamSize::Retail).unwrap();
    m.enable_replay(true);
    let step = |m: &mut XboxCore, n| {
        for _ in 0..n {
            m.run_frame([Pad::default(); 4]).unwrap();
            assert_eq!(m.state(), State::Running);
            if let Some(pass) = m.render_pass() {
                assert!(pass.valid_modules());
                assert_eq!(pass.vertices.len(), 432 * 3);
                assert!(!pass.trailing_clears.is_empty());
                assert!(pass.image.is_some());
            }
        }
    };
    step(&mut m, 40);
    assert!(m.render_pass().is_some());
    check_mesh(&m);
    let saved = m.save_state().unwrap();
    let first = m.video().to_vec();
    let (_, start) = m.gpu_work();
    step(&mut m, 24);
    assert!(m.render_pass().is_some());
    check_mesh(&m);
    let (words, end) = m.gpu_work();
    assert_eq!(end - start, 432 * 24);
    let changes = m.video()[80 * WIDTH..]
        .iter()
        .zip(&first[80 * WIDTH..])
        .filter(|(a, b)| a != b)
        .count();
    assert!(changes > 5000);
    let result = m.save_state().unwrap();
    eprintln!(
        "Frame 64 consumed {words} words and rendered {end} triangles, {changes} scene pixels changed."
    );
    m.load_state(&saved).unwrap();
    step(&mut m, 24);
    assert!(
        result == m.save_state().unwrap(),
        "restoring the texture cache changed guest execution"
    );
}
