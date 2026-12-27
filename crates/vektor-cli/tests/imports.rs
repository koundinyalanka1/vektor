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
