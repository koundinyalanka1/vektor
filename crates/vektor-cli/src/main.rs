#![forbid(unsafe_code)]
mod imports;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};
use vektor_common::{AUDIO_FRAMES, AUDIO_HZ, HEIGHT, Pad, RamSize, WIDTH};
use vektor_core::{FrameProfile, XboxCore, prism, probe};

const HELP: &str =
    "vektor [PATH | --probe | --audio-probe | --voice-probe | --dsp-probe | --dma-audio-probe | --prism] [--frames N] [--ram 64|128] [--buttons HEX]
       [--dsp] [--fast-fpu] [--profile] [--profile-csv PATH] [--frame-hashes PATH] [--trace-kernel] [--save-dir PATH] [--system-dir PATH] [--output frame.ppm] [--expect-video HEX]
       [--shader-cache DIR] [--load-state PATH] [--save-state PATH]
       [--audio-output sound.wav] [--expect-audio HEX]
vektor --imports PATH\nvektor --kernel-exports
vektor --make-probe|--make-prism PATH.xbe|PATH.xiso

PATH may be an XBE, an Xbox disc image, or a directory containing default.xbe.
Omit content for the RetroPad monitor. Default duration is one 60 Hz frame.";

const FNV_OFFSET: u64 = 0xcbf29ce484222325;

fn hash_bytes(mut hash: u64, bytes: impl IntoIterator<Item = u8>) -> u64 {
    for byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    hash
}

fn video_hash(pixels: &[u32]) -> u64 {
    hash_bytes(FNV_OFFSET, pixels.iter().flat_map(|p| p.to_le_bytes()))
}

fn wave(path: PathBuf, frames: u64) -> io::Result<io::BufWriter<File>> {
    let size = u32::try_from(frames)
        .ok()
        .and_then(|n| n.checked_mul(AUDIO_FRAMES as u32 * 4))
        .filter(|n| *n <= u32::MAX - 36)
        .ok_or_else(|| io::Error::other("audio exceeds RIFF size limit"))?;
    let mut dest = io::BufWriter::new(File::create_new(path)?);
    dest.write_all(b"RIFF")?;
    dest.write_all(&(size + 36).to_le_bytes())?;
    dest.write_all(b"WAVEfmt ")?;
    for word in [
        16u32,
        0x0002_0001,
        AUDIO_HZ as u32,
        AUDIO_HZ as u32 * 4,
        0x0010_0004,
    ] {
        dest.write_all(&word.to_le_bytes())?;
    }
    dest.write_all(b"data")?;
    dest.write_all(&size.to_le_bytes())?;
    Ok(dest)
}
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
    let mut args = std::env::args().skip(1).peekable();
    if matches!(
        args.peek().map(String::as_str),
        Some("--kernel-exports" | "--imports")
    ) {
        let input = if args.next().as_deref() == Some("--imports") {
            Some(PathBuf::from(
                args.next().ok_or("--imports requires a path")?,
            ))
        } else {
            None
        };
        if args.next().is_some() {
            return Err("inspection does not accept execution options".into());
        }
        return Ok(imports::run(input.as_deref())?);
    }
    let mut path = None;
    let mut frames = 1u64;
    let mut output = None;
    let mut save = None;
    let mut system = None;
    let mut load_state = None;
    let mut save_state = None;
    let mut ram = RamSize::Retail;
    let mut pads = [Pad::default(); 4];
    let mut builtin = None;
    let mut audio_path = None;
    let mut expected_audio = None;
    let mut trace = false;
    let mut profile = false;
    let mut csv_path = None;
    let mut hashes_path = None;
    let mut shader_dir = None;
    let mut dsp = false;
    let mut fast_fpu = false;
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
            "--dsp" => dsp = true,
            "--fast-fpu" => fast_fpu = true,
            "--shader-cache" => shader_dir = Some(PathBuf::from(value()?)),
            "--frame-hashes" => hashes_path = Some(PathBuf::from(value()?)),
            "--profile" => profile = true,
            "--profile-csv" => {
                profile = true;
                csv_path = Some(PathBuf::from(value()?));
            }
            "--frames" => frames = value()?.parse()?,
            "--ram" => {
                ram = match value()?.as_str() {
                    "64" => RamSize::Retail,
                    "128" => RamSize::Debug,
                    _ => return Err("RAM must be 64 or 128".into()),
                }
            }
            "--save-state" => save_state = Some(PathBuf::from(value()?)),
            "--load-state" => load_state = Some(PathBuf::from(value()?)),
            "--system-dir" => system = Some(PathBuf::from(value()?)),
            "--save-dir" => save = Some(PathBuf::from(value()?)),
            "--output" => output = Some(PathBuf::from(value()?)),
            "--buttons" => {
                pads[0].buttons = u16::from_str_radix(value()?.trim_start_matches("0x"), 16)?
            }
            "--expect-video" => {
                expected = Some(u64::from_str_radix(value()?.trim_start_matches("0x"), 16)?)
            }
            "--audio-output" => audio_path = Some(PathBuf::from(value()?)),
            "--expect-audio" => {
                expected_audio = Some(u64::from_str_radix(value()?.trim_start_matches("0x"), 16)?)
            }
            "--probe" | "--prism" | "--audio-probe" | "--voice-probe" | "--dsp-probe"
            | "--dma-audio-probe"
                if builtin.is_none() && path.is_none() =>
            {
                builtin = Some(if arg == "--prism" {
                    prism::xbe()
                } else if arg == "--probe" {
                    probe::xbe()
                } else if arg == "--voice-probe" {
                    probe::voice_xbe()
                } else if arg == "--dsp-probe" {
                    probe::dsp_xbe()
                } else if arg == "--dma-audio-probe" {
                    probe::dma_audio_xbe()
                } else {
                    probe::audio_xbe()
                });
            }
            "--make-probe" | "--make-prism" => {
                let dest = PathBuf::from(value()?);
                let bytes = match dest.extension().and_then(|s| s.to_str()) {
                    Some("xbe") if arg == "--make-prism" => prism::xbe(),
                    Some("iso" | "xiso") if arg == "--make-prism" => prism::xiso(),
                    Some("xbe") => probe::xbe(),
                    Some("iso" | "xiso") => probe::xiso(),
                    _ => return Err("use .xbe, .iso, or .xiso".into()),
                };
                File::create_new(dest)?.write_all(&bytes)?;
                return Ok(());
            }
            s if !s.starts_with('-') && builtin.is_none() && path.is_none() => {
                path = Some(PathBuf::from(s))
            }
            _ => return Err(format!("unexpected argument {arg}\n{HELP}").into()),
        }
    }
    if frames == 0 {
        return Err("frames must be positive".into());
    }
    let mut core = if let Some(image) = builtin {
        XboxCore::boot(Some(&image), ram)?
    } else {
        XboxCore::load_with_saves(path.as_deref(), ram, save.as_deref())?
    };
    core.set_system_directory(system.as_deref())?;
    core.set_fast_fpu(fast_fpu);
    core.set_dsp(dsp);
    core.set_shader_cache(shader_dir.as_deref())?;
    if let Some(path) = load_state {
        let mut data = Vec::new();
        File::open(path)?
            .take(core.state_capacity() as u64 + 1)
            .read_to_end(&mut data)?;
        core.load_state(&data)?;
    }
    if trace {
        core.enable_kernel_trace()
    }
    let mut sound = audio_path.map(|p| wave(p, frames)).transpose()?;
    let mut audio_hash = FNV_OFFSET;
    let mut hashes = hashes_path
        .map(File::create_new)
        .transpose()?
        .map(io::BufWriter::new);
    if let Some(out) = &mut hashes {
        writeln!(out, "frame,video,audio")?;
    }
    let mut csv = csv_path
        .map(File::create_new)
        .transpose()?
        .map(io::BufWriter::new);
    if let Some(out) = &mut csv {
        writeln!(
            out,
            "frame,wall_ns,cpu_ns,kernel_ns,gpu_ns,scanout_ns,instructions,kernel_calls,decodes,chains,dma_words,triangles"
        )?;
    }
    let mut totals = FrameProfile::default();
    let mut timings = Vec::new();
    if profile {
        timings.try_reserve_exact(usize::try_from(frames)?)?;
    }
    for _ in 0..frames {
        let mut parts = FrameProfile::default();
        let counters = |core: &XboxCore| {
            [
                core.decodes(),
                core.chains(),
                core.gpu_work().0,
                core.gpu_work().1,
            ]
        };
        let before = counters(&core);
        let start = profile.then(Instant::now);
        let step = core.run_frame_with_profile(pads, csv.is_some().then_some(&mut parts));
        if let Some(start) = start {
            let elapsed = start.elapsed();
            timings.push(elapsed);
            if let Some(out) = &mut csv {
                totals.cpu += parts.cpu;
                totals.kernel += parts.kernel;
                totals.gpu += parts.gpu;
                totals.scanout += parts.scanout;
                totals.instructions += parts.instructions;
                totals.calls += parts.calls;
                let after = counters(&core);
                let [decode, chain, words, triangles]: [u64; 4] =
                    std::array::from_fn(|i| after[i].wrapping_sub(before[i]));
                writeln!(
                    out,
                    "{},{},{},{},{},{},{},{},{decode},{chain},{words},{triangles}",
                    core.frames(),
                    elapsed.as_nanos(),
                    parts.cpu.as_nanos(),
                    parts.kernel.as_nanos(),
                    parts.gpu.as_nanos(),
                    parts.scanout.as_nanos(),
                    parts.instructions,
                    parts.calls
                )?;
            }
        }
        for line in core.take_debug_log() {
            eprintln!("guest DbgPrint {line}");
        }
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
        let data: [[u8; 2]; AUDIO_FRAMES * 2] =
            std::array::from_fn(|index| core.audio()[index].to_le_bytes());
        let bytes = data.as_flattened();
        audio_hash = hash_bytes(audio_hash, bytes.iter().copied());
        if let Some(out) = &mut hashes {
            let video = video_hash(core.video());
            let audio = hash_bytes(FNV_OFFSET, bytes.iter().copied());
            writeln!(out, "{},{video:016x},{audio:016x}", core.frames())?;
        }
        if let Some(dest) = sound.as_mut() {
            dest.write_all(bytes)?;
        }
    }
    if let Some(out) = &mut csv {
        out.flush()?;
    }
    if let Some(dest) = sound.as_mut() {
        dest.flush()?;
    }
    if let Some(out) = &mut hashes {
        out.flush()?;
    }
    let hash = video_hash(core.video());
    println!(
        "state={:?} frames={} cycles={} eip={:08x} decodes={} chains={} video={hash:016x} audio={audio_hash:016x}",
        core.state(),
        core.frames(),
        core.cycles(),
        core.eip(),
        core.decodes(),
        core.chains()
    );
    if profile {
        report_timings(&mut timings);
        if csv.is_some() {
            let ms = |t: Duration| t.as_secs_f64() * 1000. / frames as f64;
            println!(
                "mean_cpu_ms={:.3} mean_kernel_ms={:.3} mean_gpu_ms={:.3} mean_scanout_ms={:.3} instructions={} kernel_calls={}",
                ms(totals.cpu),
                ms(totals.kernel),
                ms(totals.gpu),
                ms(totals.scanout),
                totals.instructions,
                totals.calls
            );
        }
    }
    if shader_dir.is_some() {
        let stats = core.shader_stats();
        println!(
            "spirv_compiled={} memory_hits={} disk_hits={} cache_errors={} deferred={}",
            stats.compiled, stats.memory_hits, stats.disk_hits, stats.failures, stats.deferred
        );
    }
    let (words, triangles) = core.gpu_work();
    if words != 0 {
        println!("dma_words={words} triangles={triangles}");
    }
    if let Some(dest) = save_state {
        let state = core.save_state()?;
        File::create_new(dest)?.write_all(&state)?;
        println!("state_bytes={}", state.len());
    }
    if let Some(dest) = output {
        let mut file = io::BufWriter::new(File::create_new(dest)?);
        writeln!(file, "P6\n{WIDTH} {HEIGHT}\n255")?;
        for p in core.video() {
            file.write_all(&p.to_be_bytes()[1..])?
        }
        file.flush()?;
    }
    if let Some(v) = expected_audio {
        if v != audio_hash {
            return Err(format!("expected audio {v:016x}").into());
        }
    }
    if let Some(v) = expected {
        if v != hash {
            return Err(format!("expected video {v:016x}").into());
        }
    }
    Ok(())
}

/// Includes guest execution, mixing and software scanout. File I/O by the
/// runner, hashing and host video presentation are outside this interval.
fn report_timings(samples: &mut [Duration]) {
    let first = samples[0];
    samples.sort_unstable();
    let percentile =
        |p: usize| samples[(samples.len() * p).div_ceil(100) - 1].as_secs_f64() * 1000.;
    let missed = samples
        .iter()
        .filter(|d| d.as_nanos() * 60 > 1_000_000_000)
        .count();
    println!(
        "host={}-{} samples={} first_ms={:.3} median_ms={:.3} p95_ms={:.3} p99_ms={:.3} over_budget={missed}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        samples.len(),
        first.as_secs_f64() * 1000.,
        percentile(50),
        percentile(95),
        percentile(99)
    );
}
