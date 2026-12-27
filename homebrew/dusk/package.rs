//! Standalone test builder. Usage from the Vektor root is in README.md.
#![forbid(unsafe_code)]
mod art;
mod xbe;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};
const SECTOR: usize = 2048;
fn put(slice: &mut [u8], at: usize, v: usize) {
    slice[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
}
fn entry(dst: &mut [u8], name: &str, dir: bool, sector: usize, len: usize) {
    put(dst, 4, sector);
    put(dst, 8, len);
    dst[12] = if dir { 0x10 } else { 0x20 };
    dst[13] = name.len() as u8;
    dst[14..14 + name.len()].copy_from_slice(name.as_bytes());
}
fn pack(xbe: &[u8], image: &[u8]) -> Vec<u8> {
    let start = 36 + xbe.len().div_ceil(SECTOR);
    let mut out = vec![0; (start + image.len().div_ceil(SECTOR)).next_multiple_of(32) * SECTOR];
    let desc = &mut out[32 * SECTOR..33 * SECTOR];
    let magic = b"MICROSOFT*XBOX*MEDIA";
    desc[..20].copy_from_slice(magic);
    desc[2028..].copy_from_slice(magic);
    put(desc, 20, 34);
    put(desc, 24, SECTOR);
    let root = &mut out[34 * SECTOR..35 * SECTOR];
    entry(root, "default.xbe", false, 36, xbe.len());
    if !image.is_empty() {
        root[0] = 8;
        entry(&mut root[32..], "Art", true, 35, SECTOR);
        entry(
            &mut out[35 * SECTOR..],
            "dusk.raw",
            false,
            start,
            image.len(),
        );
    }
    out[36 * SECTOR..36 * SECTOR + xbe.len()].copy_from_slice(xbe);
    out[start * SECTOR..start * SECTOR + image.len()].copy_from_slice(image);
    out
}
fn run(command: &mut Command) -> io::Result<()> {
    if !command.status()?.success() {
        return Err(io::Error::other(format!("{command:?} failed")));
    }
    Ok(())
}
fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    let orbit = args.peek().is_some_and(|a| a == "--orbit");
    let (name, title, id) = if orbit {
        args.next();
        ("orbit", "Orbit", 0x564b0004)
    } else {
        ("dusk", "Dusk", 0x564b0002)
    };
    let nxdk = args
        .next()
        .map(PathBuf::from)
        .map(fs::canonicalize)
        .transpose()?;
    if args.next().is_some() {
        return Err(io::Error::other(
            "usage: package-dusk [--orbit] [path-to-nxdk]",
        ));
    }
    let source = Path::new(&format!("homebrew/{name}/main.rs")).canonicalize()?;
    let suffix = if nxdk.is_some() { "-nxdk" } else { "" };
    let dist = PathBuf::from(format!("target/{name}{suffix}"));
    fs::create_dir_all(dist.join("disc"))?;
    env::set_current_dir(dist)?;
    let obj = format!("{name}.obj");
    let exe = format!("{name}.exe");
    // Use a pinned IA-32 backend with a Pentium III instruction ceiling.
    let rustc = || {
        let mut cmd = Command::new("rustc");
        cmd.arg("+1.85.0");
        cmd
    };
    let sys = rustc().args(["--print", "sysroot"]).output()?;
    let host = rustc().arg("-vV").output()?;
    let host = String::from_utf8_lossy(&host.stdout);
    let triple = host
        .lines()
        .find_map(|s| s.strip_prefix("host: "))
        .expect("rustc 1.85.0");
    let linker = Path::new(String::from_utf8_lossy(&sys.stdout).trim())
        .join("lib/rustlib")
        .join(triple)
        .join("bin/rust-lld");
    run(rustc()
        .args([
            "--target",
            "i686-pc-windows-msvc",
            "--edition",
            "2024",
            "--emit=obj",
            "-Cpanic=abort",
            "-Copt-level=z",
            "-Ctarget-cpu=pentium3",
            "-Cno-vectorize-loops",
            "-Cno-vectorize-slp",
            "-o",
            &obj,
        ])
        .arg(source))?;
    let defs = if let Some(nxdk) = &nxdk {
        // LLD's library mode expects a leading underscore on decorated IA-32 names.
        let mut defs = String::new();
        for line in fs::read_to_string(nxdk.join("lib/xboxkrnl/xboxkrnl.exe.def"))?.lines() {
            let trimmed = line.trim_start();
            let name = trimmed.split_whitespace().next().unwrap_or("");
            if !name.starts_with('@') && name.contains('@') {
                defs.push('_')
            }
            defs.push_str(trimmed);
            defs.push('\n');
        }
        defs
    } else {
        xbe::definitions()
    };
    fs::write("exports.def", defs)?;
    run(Command::new(&linker).args([
        "-flavor",
        "link",
        "/lib",
        "/machine:x86",
        "/def:exports.def",
        "/out:xboxkrnl.lib",
    ]))?;
    run(Command::new(&linker).args([
        "-flavor",
        "link",
        "/entry:launch",
        "/nodefaultlib",
        "/subsystem:native",
        "/machine:x86",
        "/timestamp:0",
        "/fixed:no",
        "/base:0x10000",
        "/safeseh:no",
        &format!("/out:{exe}"),
        &obj,
        "xboxkrnl.lib",
    ]))?;
    let xbe = if let Some(nxdk) = nxdk {
        run(Command::new(nxdk.join("tools/cxbe/cxbe")).args([
            "-OUT:disc/default.xbe",
            &format!("-TITLE:{title}"),
            &exe,
        ]))?;
        let mut xbe = fs::read("disc/default.xbe")?;
        // Set this homebrew's own title ID and deterministic package timestamps.
        let word = |at: usize| u32::from_le_bytes(xbe[at..at + 4].try_into().unwrap());
        let cert = (word(0x118) - word(0x104)) as usize;
        // CXBE0 is NUL-terminated in an eight-byte library tag. Clear the two
        // otherwise unspecified padding bytes for reproducible builds.
        assert_eq!(word(0x160), 1);
        let tag = (word(0x164) - word(0x104)) as usize;
        assert_eq!(&xbe[tag..tag + 6], b"CXBE0\0");
        xbe[tag + 6..tag + 8].fill(0);
        put(&mut xbe, 0x114, 0);
        put(&mut xbe, cert + 4, 0);
        put(&mut xbe, cert + 8, id);
        xbe
    } else {
        xbe::build(&fs::read(&exe)?, title, id)?
    };
    fs::write("disc/default.xbe", &xbe)?;
    if orbit {
        return fs::write("orbit.xiso", pack(&xbe, &[]));
    }
    fs::create_dir_all("disc/Art")?;
    let image = art::render();
    fs::write("disc/Art/dusk.raw", &image)?;
    fs::write("dusk.xiso", pack(&xbe, &image))
}
