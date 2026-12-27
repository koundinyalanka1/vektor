//! Exercise the actual guest encoder alongside synthetic edge cases.
#![forbid(unsafe_code)]
#[path = "../../../homebrew/orbit/program.rs"]
mod orbit;
use vektor_nv2a::{FinalCombiner, vertex::VertexProgram};

fn shaders() -> Vec<Vec<u32>> {
    let mut result = Vec::new();
    let orbit = VertexProgram::decode(&orbit::PROJECTION).unwrap();
    result.push(orbit.spirv());
    result.push(VertexProgram::fixed_matrix().spirv());
    for words in [
        [4, 0x1400],
        [0x08040000, 0x1400],
        [0x04010000, 0x3400],
        [0x0f021804, 0x04081800],
    ] {
        result.push(FinalCombiner::decode(words).unwrap().spirv());
    }
    for select in [0, 0x100] {
        let mut stages = [[0; 4]; 8];
        for (i, row) in stages.iter_mut().enumerate() {
            let map = (i as u32) << 29;
            *row = [
                map | 0x04018c02,
                0x14201c02,
                0xc000 | 0x80000 | 0x0c45,
                0x4000 | 0xdc0,
            ];
        }
        stages[1][2] = 0x330c0;
        result.push(
            FinalCombiner::with_stages([0x0f0e040c, 0x01021ce0], 0x11008 | select, &stages)
                .unwrap()
                .spirv(),
        );
    }
    result.push(
        FinalCombiner::with_stages([12, 0x1c00], 1, &[[0x08040000, 0x14200000, 0xc0, 0xc0]])
            .unwrap()
            .spirv(),
    );
    // Exercise all arithmetic opcodes and both halves of a paired instruction.
    for mac in 0..14 {
        for ilu in 0..8 {
            let op = [
                0,
                (ilu << 25) | (mac << 21) | 0xc001b,
                0x0836186c,
                0x20000000
                    | if mac > 0 && mac < 13 { 0x0f000000 } else { 0 }
                    | if ilu > 0 { 0x000f0000 } else { 0 },
            ];
            let vp = VertexProgram::decode(&[op, [0, 0x002c401b, 0x0c36106c, 0x2070f803]]).unwrap();
            result.push(vp.spirv());
        }
    }
    result
}

#[test]
fn only_vertex_and_fragment_entry_points_are_emitted() {
    assert!(FinalCombiner::decode([3, 0]).is_err());
    let first = shaders();
    assert_eq!(first, shaders());
    for binary in first {
        assert_eq!(binary[..3], [0x07230203, 0x10000, 0]);
        let mut p = 5;
        let mut entries = 0;
        while p < binary.len() {
            let count = (binary[p] >> 16) as usize;
            assert!(count > 0);
            match binary[p] & 65535 {
                17 => assert_eq!(binary[p + 1], 1, "Shader capability only"),
                15 => {
                    entries += 1;
                    assert!(matches!(binary[p + 1], 0 | 4));
                }
                _ => (),
            }
            p += count;
        }
        assert_eq!((p, entries), (binary.len(), 1));
    }
}

#[test]
#[ignore = "requires Khronos spirv-val on PATH"]
fn validate_for_vulkan_1_0() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    for (n, words) in shaders().into_iter().enumerate() {
        let mut tool = Command::new("spirv-val")
            .args(["--target-env", "vulkan1.0", "-"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        tool.stdin.take().unwrap().write_all(&bytes).unwrap();
        assert!(tool.wait().unwrap().success(), "invalid module {n}");
    }
}

#[test]
#[ignore = "requires the SPIRV-Cross validation tool on PATH"]
fn translate_for_macos_and_ios() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let modules = shaders();
    let compile = std::env::var_os("VEKTOR_COMPILE_METAL").is_some();
    let total = modules.len();
    for (n, words) in modules.into_iter().enumerate() {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        for sdk in ["macosx", "iphoneos"] {
            let mut cross = Command::new("spirv-cross");
            cross.args(["-", "--msl", "--msl-version", "20100"]);
            if sdk == "iphoneos" {
                cross.arg("--msl-ios");
            }
            let mut child = cross
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&bytes).unwrap();
            let result = child.wait_with_output().unwrap();
            assert!(result.status.success(), "{sdk} translation of module {n}");
            let source = String::from_utf8(result.stdout).unwrap();
            assert!(
                source.contains("vertex ") || source.contains("fragment "),
                "{sdk} module {n} has no entry point"
            );
            // On an Apple developer host, opt in to actual SDK compilation.
            if compile {
                let mut metal = Command::new("xcrun")
                    .args([
                        "--sdk",
                        sdk,
                        "metal",
                        "-x",
                        "metal",
                        "-c",
                        "-",
                        "-o",
                        "/dev/null",
                    ])
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                metal
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(source.as_bytes())
                    .unwrap();
                assert!(metal.wait().unwrap().success(), "{sdk} rejected module {n}");
            }
        }
    }
    let checked = if compile { "compiled" } else { "translated" };
    eprintln!("{checked} {total} Metal shaders per SDK for macOS and iOS");
}
