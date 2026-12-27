#![forbid(unsafe_code)]
use std::{
    fs::File,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};
use vektor_common::{HEIGHT, Pad, RamSize, WIDTH};
use vektor_core::{XboxCore, probe};

const HELP: &str = "vektor [PATH | --probe] [--frames N] [--ram 64|128] [--buttons HEX]
       [--trace-kernel] [--save-dir PATH] [--output frame.ppm] [--expect-video HEX]
vektor --make-probe PATH.xbe|PATH.xiso

PATH may be an XBE, an Xbox disc image, or a directory containing default.xbe.
Omit content for the RetroPad monitor. Default duration is one 60 Hz frame.";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("vektor: {e}");
            ExitCode::FAILURE
        }
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let mut frames = 1u64;
    let mut output = None;
    let mut save = None;
    let mut ram = RamSize::Retail;
    let mut pads = [Pad::default(); 4];
    let mut builtin = false;
    let mut trace = false;
    let mut expected = None;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "--trace-kernel" => trace = true,
            "--frames" => frames = value()?.parse()?,
            "--ram" => {
                ram = match value()?.as_str() {
                    "64" => RamSize::Retail,
                    "128" => RamSize::Debug,
                    _ => return Err("RAM must be 64 or 128".into()),
                }
            }
            "--save-dir" => save = Some(PathBuf::from(value()?)),
            "--output" => output = Some(PathBuf::from(value()?)),
            "--buttons" => {
                pads[0].buttons = u16::from_str_radix(value()?.trim_start_matches("0x"), 16)?
            }
            "--expect-video" => {
                expected = Some(u64::from_str_radix(value()?.trim_start_matches("0x"), 16)?)
            }
            "--probe" if !builtin && path.is_none() => builtin = true,
            "--make-probe" => {
                let dest = PathBuf::from(value()?);
                let bytes = match dest.extension().and_then(|s| s.to_str()) {
                    Some("xbe") => probe::xbe(),
                    Some("iso" | "xiso") => probe::xiso(),
                    _ => return Err("use .xbe, .iso, or .xiso".into()),
                };
                File::create_new(dest)?.write_all(&bytes)?;
                return Ok(());
            }
            s if !s.starts_with('-') && !builtin && path.is_none() => path = Some(PathBuf::from(s)),
            _ => return Err(format!("unexpected argument {arg}\n{HELP}").into()),
        }
    }
    if frames == 0 {
        return Err("frames must be positive".into());
    }
    let mut core = if builtin {
        XboxCore::boot(Some(&probe::xbe()), ram)?
    } else {
        XboxCore::load_with_saves(path.as_deref(), ram, save.as_deref())?
    };
    if trace {
        core.enable_kernel_trace()
    }
    for _ in 0..frames {
        let step = core.run_frame(pads);
        if trace {
            for call in core.take_kernel_trace() {
                let value = call
                    .eax
                    .map_or_else(|| "--------".to_string(), |v| format!("{v:08x}"));
                eprintln!(
                    "frame={} cycle={} thread={} ordinal={} {} eax={} {:?}",
                    call.frame,
                    call.cycles,
                    call.thread,
                    call.ordinal,
                    call.name,
                    value,
                    call.result
                );
            }
        }
        if let Err(f) = step {
            return Err(format!("frame {} EIP={:08x}: {f}", core.frames(), core.eip()).into());
        }
    }
    let mut hash = 0xcbf29ce484222325u64;
    for pixel in core.video() {
        for byte in pixel.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        }
    }
    println!(
        "state={:?} frames={} cycles={} eip={:08x} decodes={} chains={} video={hash:016x}",
        core.state(),
        core.frames(),
        core.cycles(),
        core.eip(),
        core.decodes(),
        core.chains()
    );
    if let Some(dest) = output {
        let mut file = io::BufWriter::new(File::create_new(dest)?);
        writeln!(file, "P6\n{WIDTH} {HEIGHT}\n255")?;
        for p in core.video() {
            file.write_all(&p.to_be_bytes()[1..])?
        }
        file.flush()?;
    }
    if let Some(v) = expected {
        if v != hash {
            return Err(format!("expected video {v:016x}").into());
        }
    }
    Ok(())
}
