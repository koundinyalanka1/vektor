//! Optional independent check against the NXDK import definition. This file
//! is only a test input. It never supplies any emulator implementation.
#![forbid(unsafe_code)]
use std::{collections::BTreeMap, env, fs, path::PathBuf};
use vektor_kernel::{
    Abi, EXPORTS,
    catalog::{self, Binding},
};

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
        let is_data = fields.any(|field| field == "DATA");
        assert!(symbols.insert(n, (symbol, is_data)).is_none());
    }
    let mut named = 0;
    for sym in catalog::symbols() {
        let Some(&(public, data)) = symbols.get(&(sym.ordinal as usize)) else {
            assert!(matches!(sym.binding, Binding::Reserved));
            continue;
        };
        let name = public.trim_start_matches('@').split('@').next().unwrap();
        assert_eq!(sym.name, name, "ordinal {}", sym.ordinal);
        assert_eq!(
            matches!(sym.binding, Binding::Data | Binding::MissingData),
            data,
            "{name}"
        );
        named += 1;
    }
    assert_eq!(named, 367);
    let mut checked = 0;
    for (n, export) in EXPORTS.iter().enumerate() {
        let Some(export) = export else { continue };
        let expected = match export.abi {
            Abi::Cdecl => export.name.to_owned(),
            Abi::Fastcall => format!("@{}@{}", export.name, export.words * 4),
            Abi::Stdcall => format!("{}@{}", export.name, export.words * 4),
        };
        assert_eq!(
            symbols.get(&n).map(|v| v.0),
            Some(expected.as_str()),
            "xboxkrnl ordinal {n}"
        );
        checked += 1;
    }
    assert!(checked > 100);
    eprintln!("Matched {named} kernel names and kinds, {checked} callable ABIs");
}
