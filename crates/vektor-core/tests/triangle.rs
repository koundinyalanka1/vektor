//! Independent pbkit guest built from the pinned NXDK checkout in CI.
#![forbid(unsafe_code)]
use std::path::Path;
use vektor_common::{Pad, RamSize, WIDTH};
use vektor_core::{State, XboxCore};

fn check_image(core: &XboxCore) {
    let screen = core.video();
    // Exclude the text counter, which depends on guest toolchain timing.
    let hash = screen[80 * WIDTH..]
        .iter()
        .flat_map(|p| {
            let [_, r, g, b] = p.to_be_bytes();
            [r, g, b]
        })
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
    assert_eq!(hash, 0x39c6bf9e76ba6ca1);
    assert!(
        screen[..80 * WIDTH]
            .iter()
            .any(|x| x & 0xffffff == 0xffffff)
    );
}

#[test]
#[ignore = "requires target/triangle-runtime/default.xbe built with NXDK"]
fn stock_triangle_receives_gpu_notifications_and_flips_after_restore() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/triangle-runtime/default.xbe");
    let mut machine = XboxCore::load(Some(&path), RamSize::Retail).unwrap();
    machine.enable_kernel_trace();
    machine.enable_replay(true);
    let mut seen = std::collections::BTreeSet::new();
    let mut step = |machine: &mut XboxCore| {
        machine.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(machine.state(), State::Running);
        for call in machine.take_kernel_trace() {
            assert!(call.result.is_ok());
            seen.insert(call.ordinal);
        }
    };
    for _ in 0..32 {
        step(&mut machine);
    }
    check_image(&machine);
    let pass = machine
        .render_pass()
        .expect("flipped triangle should be replayable");
    assert!(pass.valid_modules());
    assert_eq!(pass.vertices.len(), 9);
    assert!(!pass.trailing_clears.is_empty());
    let first = machine.video().to_vec();
    let (words, drawn) = machine.gpu_work();
    assert!(drawn >= 3 && words > 1024);
    let save = machine.save_state().unwrap();
    for _ in 0..8 {
        step(&mut machine);
    }
    check_image(&machine);
    assert_ne!(machine.video(), first);
    assert_eq!(machine.gpu_work().1, drawn + 24);
    let end = machine.save_state().unwrap();
    machine.load_state(&save).unwrap();
    assert!(machine.render_pass().is_none());
    for _ in 0..8 {
        step(&mut machine);
    }
    assert_eq!(machine.gpu_work().1, drawn + 24);
    assert!(machine.render_pass().is_some());
    assert!(machine.save_state().unwrap() == end, "guest state diverged");
    for ordinal in [44, 47, 98, 109, 119, 168, 205, 233] {
        assert!(seen.contains(&ordinal), "missing ordinal {ordinal}");
    }
    eprintln!(
        "Frame 32 consumed {words} DMA words and rendered {drawn} triangles. Frame 40 replayed exactly."
    );
}
