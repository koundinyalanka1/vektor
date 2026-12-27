#![forbid(unsafe_code)]
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};
use vektor_common::{Pad, RamSize};
use vektor_core::{ShaderStats, XboxCore, prism};

#[test]
fn shader_cache_is_host_local_and_survives_state_replacement() {
    let root = std::env::temp_dir().join(format!(
        "vektor-shaders-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let image = prism::xbe();
    let boot = || XboxCore::boot(Some(&image), RamSize::Retail).unwrap();
    let step = |m: &mut XboxCore| m.run_frame([Pad::default(); 4]).unwrap();
    let mut core = boot();
    let start = core.save_state().unwrap();
    step(&mut core);
    let expected = core.save_state().unwrap();
    assert!(!root.exists());
    assert_eq!(core.shader_stats(), ShaderStats::default());
    core.load_state(&start).unwrap();
    core.set_shader_cache(Some(&root)).unwrap();
    step(&mut core);
    assert_eq!(core.shader_stats().compiled, 2);
    assert_eq!(expected, core.save_state().unwrap());
    let hits = core.shader_stats().memory_hits;
    core.load_state(&start).unwrap();
    step(&mut core);
    assert!(core.shader_stats().memory_hits > hits);
    assert_eq!(core.shader_stats().compiled, 2);
    drop(core);
    let mut warm = boot();
    warm.set_shader_cache(Some(&root)).unwrap();
    step(&mut warm);
    assert_eq!(
        (warm.shader_stats().disk_hits, warm.shader_stats().compiled),
        (2, 0)
    );
    assert_eq!(expected, warm.save_state().unwrap());
    fs::remove_dir_all(root).unwrap();
}
