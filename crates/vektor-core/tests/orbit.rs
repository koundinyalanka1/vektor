//! The standalone IA-32 guest in homebrew/orbit builds its own pushbuffer.
#![forbid(unsafe_code)]
use std::{fs, path::Path};
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore};
use vektor_loader::Xbe;

#[test]
#[ignore = "build the Orbit fixture using homebrew/dusk/package.rs --orbit"]
fn rust_packaged_orbit() {
    verify("orbit");
}
#[test]
#[ignore = "build the optional NXDK reference version of Orbit"]
fn nxdk_packaged_orbit() {
    verify("orbit-nxdk");
}

fn verify(folder: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(folder);
    let data = fs::read(root.join("disc/default.xbe")).unwrap();
    let image = Xbe::parse(&data).unwrap();
    let cert = image.certificate.unwrap();
    assert_eq!(cert.title_id, 0x564b0004);
    assert_eq!(cert.name, "Orbit");
    for (file, ram, frames) in [
        ("disc/default.xbe", RamSize::Debug, 17),
        ("orbit.xiso", RamSize::Retail, 257),
    ] {
        verify_frames(&root.join(file), ram, frames, false);
    }
}

#[test]
#[ignore = "requires an independent NXDK build with the stock CRT and the Rust Orbit object"]
fn nxdk_runtime_orbit() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/orbit-runtime/default.xbe");
    verify_frames(&path, RamSize::Retail, 257, true);
}
fn verify_frames(path: &Path, ram: RamSize, frames: u64, runtime: bool) {
    let mut machine = XboxCore::load(Some(path), ram).unwrap();
    machine.enable_replay(true);
    if runtime {
        machine.enable_kernel_trace();
    }
    let mut first = Vec::new();
    for n in 1..=frames {
        machine.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(machine.state(), State::Running);
        assert_eq!(machine.gpu_work(), (12112 * n, 2498 * n), "frame {n}");
        let pass = machine.render_pass().unwrap();
        assert_eq!(pass.vertices.len(), 2498 * 3);
        assert_eq!(pass.materials.len(), 3);
        assert!(pass.image.is_some() && pass.constants.is_some());
        if n == 1 {
            assert!(pass.valid_modules());
            first.extend_from_slice(machine.video());
        }
        if runtime && n == 1 {
            let trace: Vec<_> = machine.take_kernel_trace().collect();
            let call = |ordinal| trace.iter().find(|e| e.ordinal == ordinal).unwrap();
            for ordinal in [335, 336, 337, 255, 258, 203, 3] {
                assert!(call(ordinal).result.is_ok());
            }
            assert_eq!(call(255).thread, call(258).thread);
            assert_ne!(call(255).thread, call(3).thread);
            assert_eq!(call(203).eax, Some(0));
        }
        if runtime && n == 17 {
            let state = machine.save_state().unwrap();
            let mut restored = XboxCore::load(Some(path), ram).unwrap();
            restored.load_state(&state).unwrap();
            restored.enable_replay(true);
            machine = restored;
        }
        if n == 257 {
            assert_eq!(machine.video(), first);
        }
        if n == 1 || n == 17 {
            let hash = machine
                .video()
                .iter()
                .flat_map(|p| p.to_le_bytes())
                .fold(0xcbf29ce484222325u64, |h, b| {
                    (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
                });
            assert_eq!(
                hash,
                if n == 1 {
                    0x8e2041f7d0e312d3
                } else {
                    0x824640b08fa02cdd
                }
            );
        }
    }
}
