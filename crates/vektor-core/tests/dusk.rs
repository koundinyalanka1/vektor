//! External fixture gate. See homebrew/dusk/README.md for the separate guest build.
#![forbid(unsafe_code)]
use std::{fs, path::Path, time::SystemTime};
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore};

fn fingerprint(surface: &[u32]) -> u64 {
    surface
        .iter()
        .flat_map(|p| p.to_le_bytes())
        .fold(0xcbf29ce484222325u64, |hash, b| {
            (hash ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
}

#[test]
#[ignore = "build the standalone Dusk XBE and disc before running this test"]
fn rust_packaged_dusk() {
    verify("dusk")
}

#[test]
#[ignore = "build the optional NXDK reference package before running this test"]
fn nxdk_packaged_dusk() {
    verify("dusk-nxdk")
}

fn verify(folder: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(folder);
    let bytes = fs::read(root.join("disc/default.xbe")).unwrap();
    let image = vektor_loader::Xbe::parse(&bytes).unwrap();
    let cert = image.certificate.unwrap();
    assert_eq!(cert.title_id, 0x564b0002);
    assert_eq!(cert.name, "Dusk");
    assert_ne!(image.thunk_table, 0);
    let saves = root.join(format!(
        "test-save-{}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&saves).unwrap();
    let visits = saves.join("vektor/UDATA/564B0002/visits.dat");
    let mut previous = None;
    for (launch, path) in ["disc/default.xbe", "dusk.xiso"].into_iter().enumerate() {
        let mut core =
            XboxCore::load_with_saves(Some(&root.join(path)), RamSize::Retail, Some(&saves))
                .unwrap();
        core.enable_kernel_trace();
        core.run_frame([Pad::default(); 4]).unwrap();
        let calls = core.take_kernel_trace().collect::<Vec<_>>();
        assert!(
            calls
                .iter()
                .any(|c| c.thread != 1 && c.ordinal == 219 && c.eax == Some(0))
        );
        assert!(
            calls
                .iter()
                .any(|c| c.thread == 1 && c.ordinal == 233 && c.eax.is_none())
        );
        assert!(calls.iter().any(|c| c.ordinal == 225 && c.eax == Some(0)));
        assert!(calls.iter().any(|c| c.ordinal == 236 && c.eax == Some(0)));
        assert_eq!(
            calls.iter().any(|c| c.ordinal == 219 && c.thread == 1),
            launch == 1
        );
        assert_eq!(
            fs::read(&visits).unwrap(),
            (launch as u32 + 1).to_le_bytes()
        );
        assert_eq!(fingerprint(core.video()), 0x034447af64fa358b);
        assert_eq!(core.video()[202 * 640 + 131], 0xffffc1);
        for _ in 1..180 {
            core.run_frame([Pad::default(); 4]).unwrap()
        }
        assert_eq!(core.state(), State::Running);
        assert_eq!(core.frames(), 180);
        assert_eq!(core.cycles(), 2_199_000_000);
        assert!(core.chains() > 1000);
        assert_eq!(fingerprint(core.video()), 0x99ff346aa6b1c32f);
        if let Some(ref prev) = previous {
            assert_eq!(core.video(), prev)
        } else {
            previous = Some(core.video().to_vec())
        }
    }
    fs::remove_dir_all(saves).unwrap();
}
