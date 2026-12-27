#![forbid(unsafe_code)]
use std::{
    fs,
    process::{self, Command},
};
use vektor_core::probe;

#[test]
fn xbe_folder_and_xiso_report_the_same_thunks() {
    let dir = std::env::temp_dir().join(format!("vektor-imports-{}", process::id()));
    fs::create_dir(&dir).unwrap();
    let xbe = dir.join("default.xbe");
    let xiso = dir.join("game.xiso");
    fs::write(&xbe, probe::xbe()).unwrap();
    fs::write(&xiso, probe::xiso()).unwrap();
    for path in [&xbe, &dir, &xiso] {
        let output = Command::new(env!("CARGO_BIN_EXE_vektor"))
            .arg("--imports")
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "slot,ordinal,name,binding,abi,parameter_words\n0x00011800,3,AvSetDisplayMode,function,Stdcall,6\n0x00011804,49,HalReturnToFirmware,function,Stdcall,1\n"
        );
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("title_id=564b0001")
        );
    }
    let mut data = probe::xbe();
    data[0x1800..0x1804].copy_from_slice(&0x8000_0066u32.to_le_bytes());
    fs::write(&xbe, data).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_vektor"))
        .arg("--imports")
        .arg(&xbe)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("102,MmGlobalData,missing_data,,")
    );
    assert_eq!(dir.read_dir().unwrap().count(), 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn export_inventory_covers_the_supported_ordinal_range() {
    let output = Command::new(env!("CARGO_BIN_EXE_vektor"))
        .arg("--kernel-exports")
        .output()
        .unwrap();
    assert!(output.status.success());
    let csv = String::from_utf8(output.stdout).unwrap();
    assert_eq!(csv.lines().count(), 375);
    assert!(csv.contains(",157,KeTimeIncrement,data,,"));
    assert!(csv.contains(",373,,reserved,,"));
    assert!(csv.contains(",374,MmDbgAllocateMemory,missing_function,,"));
}

#[test]
fn guest_debug_print_reaches_cli_through_a_cdecl_import() {
    let path = std::env::temp_dir().join(format!("vektor-debug-{}.xbe", process::id()));
    let mut data = probe::xbe();
    data[0x1800..0x1804].copy_from_slice(&0x8000_0008u32.to_le_bytes());
    let fmt = b"slot %d: %%s\n\0";
    data[0x1400..0x1400 + fmt.len()].copy_from_slice(fmt);
    let code = [
        0x6a, 42, 0x68, 0, 0x14, 1, 0, // value, format
        0xff, 0x15, 0, 0x18, 1, 0, // DbgPrint
        0x83, 0xc4, 8, // caller cleans both parameters
        0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0, // HalReturnToFirmware
    ];
    data[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    fs::write(&path, data).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_vektor"))
        .arg(&path)
        .output()
        .unwrap();
    fs::remove_file(path).unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{log}");
    assert!(log.contains(r"guest DbgPrint slot 42: %s\n"), "{log}");
}
