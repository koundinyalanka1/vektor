//! Optional Linux and macOS integration tests. Compare the exact same RetroArch Vulkan
//! driver, swapchain and guest with the two different core scanout routes.
#![forbid(unsafe_code)]
#![cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use vektor_core::prism;

fn core_path() -> PathBuf {
    env::var_os("VEKTOR_CORE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/release")
                .join(format!("libvektor_libretro.{}", env::consts::DLL_EXTENSION))
        })
        .canonicalize()
        .expect("build the release core or set VEKTOR_CORE to its path")
}

fn render(
    home: &Path,
    content: &Path,
    library: &Path,
    mode: &str,
    triangles: u32,
    scale: u32,
) -> Vec<u8> {
    render_frames(home, content, library, mode, triangles, scale, 12)
}

fn render_frames(
    home: &Path,
    content: &Path,
    library: &Path,
    mode: &str,
    triangles: u32,
    scale: u32,
    frames: u32,
) -> Vec<u8> {
    let cfg = home.join("test.cfg");
    let png = home.join(format!("{mode}.png"));
    let options = home.join("options.cfg");
    let config = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/RetroArch")
    } else {
        home.join(".config/retroarch")
    };
    let per_core = config.join("config/Vektor");
    fs::create_dir_all(&per_core).unwrap();
    fs::create_dir_all(home.join("saves")).unwrap();
    fs::write(
        &options,
        format!("vektor_scale = \"{scale}x\"\nvektor_renderer = \"{mode}\"\nvektor_shader_cache = \"enabled\"\n"),
    )
    .unwrap();
    fs::copy(&options, per_core.join("Vektor.opt")).unwrap();
    fs::write(
        &cfg,
        format!(
            r#"
config_save_on_exit = "false"
video_driver = "vulkan"
video_vsync = "false"
video_scale = "1.0"
video_fullscreen = "false"
video_threaded = "false"
video_font_enable = "false"
video_shader_enable = "false"
video_smooth = "false"
video_gpu_screenshot = "true"
audio_driver = "{}"
audio_device = "null"
input_driver = "null"
input_joypad_driver = "null"
menu_driver = "rgui"
menu_show_start_screen = "false"
midi_driver = "null"
rewind_enable = "false"
libretro_log_level = "0"
rgui_config_directory = "{}"
core_options_path = "{}"
sort_savefiles_enable = "false"
sort_savefiles_by_content_enable = "false"
savefile_directory = "{}"
"#,
            if cfg!(target_os = "macos") {
                "null"
            } else {
                "alsa"
            },
            config.join("config").display(),
            options.display(),
            home.join("saves").display()
        ),
    )
    .unwrap();
    let binary = env::var_os("VEKTOR_RETROARCH").unwrap_or_else(|| "retroarch".into());
    let mut frontend = Command::new(binary);
    #[cfg(target_os = "macos")]
    frontend.env("MVK_CONFIG_LOG_LEVEL", "3");
    let output = frontend
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("VK_INSTANCE_LAYERS", "VK_LAYER_KHRONOS_validation")
        .env("VK_LOADER_DEBUG", "layer")
        .args(["-v", "-c"])
        .arg(cfg)
        .arg(format!("--max-frames={frames}"))
        .arg("--max-frames-ss")
        .arg(format!("--max-frames-ss-path={}", png.display()))
        .arg("-L")
        .arg(library)
        .arg(content)
        .output()
        .unwrap();
    let log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let logfile = home.join(format!("{mode}.log"));
    fs::write(&logfile, &log).unwrap();
    let check = |condition: bool| assert!(condition, "see {}", logfile.display());
    check(output.status.success());
    check(log.contains(&format!(
        "libVkLayer_khronos_validation.{}",
        env::consts::DLL_EXTENSION
    )));
    #[cfg(target_os = "macos")]
    check(log.contains("MoltenVK"));
    check(!log.contains("Validation Error") && !log.contains("VUID-"));
    check(!log.contains("guest stopped") && !log.contains("Vulkan command failed"));
    check(log.contains("Vulkan v5 context ready") == (mode != "software"));
    if mode == "vulkan-draw" {
        let (w, h) = (640 * scale, 480 * scale);
        check(log.contains(&format!(
            "Vulkan draw submitted {triangles} triangles at {w}x{h}"
        )));
    }
    let bytes = fs::read(png).unwrap();
    check(bytes.len() > 10_000 && bytes.starts_with(b"\x89PNG"));
    bytes
}

// The transfer path must be byte-identical. The draw path uses Vulkan's
// sampling and coverage rules. Measure all RGB pixels after presentation.
fn compare_draw(home: &Path) {
    if env::var_os("VEKTOR_PIXEL_COMPARE").is_none() {
        return;
    }
    let result = Command::new("compare")
        .env("LC_ALL", "C")
        .args(["-metric", "RMSE", "-channel", "RGB"])
        .arg(home.join("software.png"))
        .arg(home.join("vulkan-draw.png"))
        .arg("null:")
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&result.stderr);
    assert!(matches!(result.status.code(), Some(0 | 1)), "{output}");
    let error = output
        .rsplit_once('(')
        .and_then(|(_, s)| s.split(')').next())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(f64::NAN);
    eprintln!("{} normalized RGB RMSE {error}", home.display());
    assert!(
        error < 0.02,
        "unexpected Vulkan output in {} ({output})",
        home.display()
    );
}

#[test]
#[ignore = "requires a release core, display, RetroArch, Vulkan and Khronos validation layers"]
fn vulkan_scanout_matches_software_after_swapchain_reuse() {
    let home = env::temp_dir().join(format!(
        "vektor-retro-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&home).unwrap();
    let content = home.join("prism.xiso");
    fs::write(&content, prism::xiso()).unwrap();
    let library = core_path();
    let software = render(&home, &content, &library, "software", 318, 1);
    let vulkan = render(&home, &content, &library, "vulkan", 318, 1);
    assert!(
        software == vulkan,
        "screenshots differ, see {}",
        home.display()
    );
    let draw = |expected: &str| {
        let image = render(&home, &content, &library, "vulkan-draw", 318, 1);
        let log = fs::read_to_string(home.join("vulkan-draw.log")).unwrap();
        assert!(
            log.contains(&format!("Vulkan pipeline cache {expected}"))
                && !log.contains("cache write failed"),
            "expected {expected} in {}\n{}",
            home.display(),
            log.lines()
                .filter(|l| l.contains("[Vektor]") || l.contains("SAVE_DIRECTORY"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let truncated = log.contains("Discarded truncated Vulkan pipeline cache header");
        (image, truncated)
    };
    let (cold, truncated) = draw("cold");
    let saves = home.join("saves");
    let file = format!("{}-{}.vpc", env::consts::OS, env::consts::ARCH);
    let paths = [saves.join("Vektor"), saves].map(|p| p.join("vektor/vulkan-v1").join(&file));
    if truncated {
        // Mesa 26.2.4 on Ubuntu 26.04 can return 20 bytes on success.
        // A restart must remain cold. A partial blob may never reach disk.
        assert!(
            env::var_os("VEKTOR_REQUIRE_CACHE").is_none(),
            "driver cache unavailable"
        );
        assert!(!paths.iter().any(|p| p.exists()));
        let (retry, short) = draw("cold");
        assert!(short && retry == cold && !paths.iter().any(|p| p.exists()));
        eprintln!("driver returned a truncated header, verified clean cold restart");
    } else {
        assert!(cold == draw("restored").0);
        let path = paths.iter().find(|p| p.exists()).unwrap();
        fs::write(path, b"truncated").unwrap();
        assert!(cold == draw("cold").0);
    }
    compare_draw(&home);
    if let Some(orbit) = env::var_os("VEKTOR_ORBIT") {
        let orbit = PathBuf::from(orbit).canonicalize().unwrap();
        let sub = home.join("orbit");
        if env::var_os("VEKTOR_PIXEL_COMPARE").is_some() {
            render(&sub, &orbit, &library, "software", 2498, 1);
        }
        render(&sub, &orbit, &library, "vulkan-draw", 2498, 1);
        compare_draw(&sub);
    }
    let panels = home.join("panels.xbe");
    fs::write(&panels, prism::panels_xbe()).unwrap();
    let sub = home.join("panels");
    render(&sub, &panels, &library, "software", 4, 1);
    render(&sub, &panels, &library, "vulkan-draw", 4, 1);
    compare_draw(&sub);
    let fixed = home.join("fixed.xbe");
    fs::write(&fixed, prism::fixed_xbe()).unwrap();
    let sub = home.join("fixed");
    let reference = render(&sub, &fixed, &library, "software", 318, 1);
    assert!(
        reference != software,
        "fixed transform did not change the frame"
    );
    render(&sub, &fixed, &library, "vulkan-draw", 318, 1);
    compare_draw(&sub);
    let clipped = home.join("clipped.xbe");
    fs::write(&clipped, prism::clipped_xbe()).unwrap();
    let sub = home.join("clipped");
    let cut = render(&sub, &clipped, &library, "software", 318, 1);
    assert!(cut != reference, "near plane did not change the frame");
    render(&sub, &clipped, &library, "vulkan-draw", 318, 1);
    compare_draw(&sub);
    for scale in 2..=4 {
        let sub = home.join(format!("prism-{scale}x"));
        let large = render(&sub, &content, &library, "vulkan-draw", 318, scale);
        assert!(
            large != cold,
            "{scale}x draw unchanged at {}",
            sub.display()
        );
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
#[ignore = "requires the two NXDK runtime samples, a release core, RetroArch and validation"]
fn pbkit_delayed_flips_and_trailing_text() {
    let root = env::var_os("VEKTOR_NXDK_SAMPLES").expect(
        "set VEKTOR_NXDK_SAMPLES to the directory containing triangle-runtime and mesh-runtime",
    );
    let root = PathBuf::from(root).canonicalize().unwrap();
    let library = core_path();
    let home = env::temp_dir().join(format!(
        "vektor-pbkit-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    for (name, count) in [("triangle", 3), ("mesh", 432)] {
        let sub = home.join(name);
        let content = root.join(format!("{name}-runtime/default.xbe"));
        for mode in ["software", "vulkan-draw"] {
            render_frames(&sub, &content, &library, mode, count, 1, 40);
        }
        compare_draw(&sub);
    }
    fs::remove_dir_all(home).unwrap();
}
