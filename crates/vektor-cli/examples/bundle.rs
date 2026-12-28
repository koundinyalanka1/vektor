//! Assemble the per-platform Actions downloads and check deterministic counters.
//! This example uses only the standard library and never executes a downloaded file.
#![forbid(unsafe_code)]

use std::error::Error;
use std::path::Path;
use std::{env, fs};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HEADER: &str = "frame,wall_ns,cpu_ns,kernel_ns,gpu_ns,scanout_ns,instructions,kernel_calls,decodes,chains,dma_words,triangles";

fn counters(csv: &str, count: usize) -> Result<Vec<[u64; 6]>> {
    let mut rows = csv.lines();
    if rows.next() != Some(HEADER) {
        return Err("unexpected Vektor profile columns".into());
    }
    let mut frames = Vec::new();
    for (index, row) in rows.enumerate() {
        let fields = row
            .split(',')
            .map(str::parse::<u64>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if fields.len() != 12 || fields[0] != index as u64 + 1 {
            return Err(format!("malformed profile at frame {}", index + 1).into());
        }
        // Wall, CPU, kernel, GPU and scanout durations are host-specific.
        frames.push(fields[6..].try_into()?);
    }
    if frames.len() != count {
        return Err(format!("expected {count} frames, found {}", frames.len()).into());
    }
    Ok(frames)
}

fn compare(arm: &str, desktop: &str, count: usize) -> Result<()> {
    let arm = counters(arm, count)?;
    let desktop = counters(desktop, count)?;
    for (index, (a, b)) in arm.iter().zip(&desktop).enumerate() {
        if a != b {
            let frame = index + 1;
            return Err(format!("frame {frame} differs, ARM64 {a:?}, x86-64 {b:?}").into());
        }
    }
    Ok(())
}

fn copy(src: &Path, dst: &Path, name: &str) -> Result<()> {
    let source = src.join(name);
    let meta = source.symlink_metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("invalid bundle input {}", source.display()).into());
    }
    fs::copy(source, dst.join(name))?;
    Ok(())
}

fn assemble(input: &Path, output: &Path, revision: &str) -> Result<()> {
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected a full commit SHA".into());
    }
    let profile = input.join("vektor-ARM64-profile");
    let summary = fs::read_to_string(profile.join("summary.txt"))?;
    if summary.lines().next() != Some(revision) {
        return Err("ARM64 profile belongs to a different commit".into());
    }
    // Require a fresh destination to avoid shipping stale files from older runs.
    fs::create_dir(output)?;
    fs::write(output.join("REVISION.txt"), format!("{revision}\n"))?;
    copy(Path::new("."), output, "LICENSE")?;
    fs::copy("docs/start-here.md", output.join("START-HERE.md"))?;
    let homebrew = output.join("Homebrew");
    fs::create_dir(&homebrew)?;
    for name in ["dusk.xiso", "orbit.xiso"] {
        copy(&input.join("vektor-Dusk-and-Orbit"), &homebrew, name)?;
    }
    let linux = input.join("vektor-Linux-X64");
    for name in ["probe.xiso", "prism.xiso"] {
        copy(&linux, &homebrew, name)?;
        let reference = fs::read(homebrew.join(name))?;
        for other in ["vektor-Windows-X64", "vektor-macOS-ARM64"] {
            if fs::read(input.join(other).join(name))? != reference {
                return Err(format!("{other} generated a different {name}").into());
            }
        }
    }
    for (platform, library, runner) in [
        ("Linux-X64", "vektor_libretro.so", Some("vektor")),
        ("Windows-X64", "vektor_libretro.dll", Some("vektor.exe")),
        ("macOS-ARM64", "vektor_libretro.dylib", Some("vektor")),
        ("Android-ARM64", "vektor_libretro.so", None),
        ("iOS-ARM64", "libvektor_libretro.a", None),
    ] {
        let src = input.join(format!("vektor-{platform}"));
        let dst = output.join(platform);
        fs::create_dir(&dst)?;
        copy(&src, &dst, "vektor_libretro.info")?;
        copy(&src, &dst, library)?;
        if let Some(name) = runner {
            copy(&src, &dst, name)?;
        }
    }
    let arm = output.join("Profile/ARM64");
    fs::create_dir_all(&arm)?;
    for name in ["summary.txt", "orbit.csv", "warm.csv", "prism.csv"] {
        copy(&profile, &arm, name)?;
    }
    fs::create_dir(output.join("Profile/X64"))?;
    Ok(())
}

fn check(output: &Path) -> Result<()> {
    let profile = output.join("Profile");
    for (name, count) in [("prism.csv", 181), ("orbit.csv", 257), ("warm.csv", 17)] {
        let arm = fs::read_to_string(profile.join("ARM64").join(name))?;
        let desktop = fs::read_to_string(profile.join("X64").join(name))?;
        compare(&arm, &desktop, count).map_err(|error| format!("{name} {error}"))?;
        println!("{name} matched across both CPUs for {count} frames");
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [input, output, revision] => assemble(Path::new(input), Path::new(output), revision),
        [flag, output] if flag == "--check" => check(Path::new(output)),
        _ => Err("usage: bundle INPUT OUTPUT COMMIT or bundle --check OUTPUT".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_timings_can_differ_but_every_counter_must_match() {
        let first = format!("{HEADER}\n1,2,3,4,5,6,7,8,9,10,11,12\n");
        let other = format!("{HEADER}\r\n1,9,8,7,6,5,7,8,9,10,11,12\r\n");
        compare(&first, &other, 1).unwrap();
        for column in 6..12 {
            let mut values: Vec<_> = (1..=12).collect();
            values[column] = 0;
            let fields = values
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let changed = format!("{HEADER}\n{fields}");
            assert!(compare(&first, &changed, 1).is_err());
        }
    }

    #[test]
    fn profile_must_have_the_expected_columns_and_exact_frame_sequence() {
        let row = "1,2,3,4,5,6,7,8,9,10,11,12";
        assert!(counters(&format!("{HEADER}\n{row}\n{row}"), 2).is_err());
        assert!(counters(&format!("{HEADER}\n{row}"), 2).is_err());
        assert!(counters(&format!("{HEADER}\n{row}"), 0).is_err());
        assert!(counters(&format!("{HEADER}\n{row},0"), 1).is_err());
        assert!(counters(&format!("{HEADER}\n1,2"), 1).is_err());
        assert!(counters(&format!("unknown\n{row}"), 1).is_err());
    }
}
