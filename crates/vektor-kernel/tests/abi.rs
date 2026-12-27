//! Optional independent check against the NXDK import definition. This file
//! is only a test input. It never supplies any emulator implementation.
#![forbid(unsafe_code)]
use std::{collections::BTreeMap, env, fs, path::PathBuf};
use vektor_kernel::{Abi, EXPORTS};

#[test]
#[ignore = "requires an NXDK checkout, set NXDK_DIR to its root"]
fn kernel_exports_match_public_import_abi() {
    let root = PathBuf::from(env::var_os("NXDK_DIR").expect("NXDK_DIR"));
    let text = fs::read_to_string(root.join("lib/xboxkrnl/xboxkrnl.exe.def")).unwrap();
    let mut symbols = BTreeMap::new();
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(symbol) = fields.next() else {
            continue;
        };
        if fields.next() != Some("@") {
            continue;
        }
        let n: usize = fields.next().unwrap().parse().unwrap();
        assert!(symbols.insert(n, symbol).is_none());
    }
    let mut checked = 0;
    for (n, export) in EXPORTS.iter().enumerate() {
        let Some(export) = export else { continue };
        let expected = match export.abi {
            Abi::Cdecl => export.name.to_owned(),
            Abi::Fastcall => format!("@{}@{}", export.name, export.words * 4),
            Abi::Stdcall => format!("{}@{}", export.name, export.words * 4),
        };
        assert_eq!(
            symbols.get(&n).copied(),
            Some(expected.as_str()),
            "xboxkrnl ordinal {n}"
        );
        checked += 1;
    }
    assert!(checked > 100);
    eprintln!("Matched {checked} callable kernel imports");
}
