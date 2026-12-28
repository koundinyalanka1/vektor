# Vektor

Vektor is an experimental Original Xbox emulator core for RetroArch and Libretro, written from scratch in Rust. It uses a decoded x86 interpreter, high-level Xbox kernel services, NV2A emulation and optional Vulkan drawing. It needs no BIOS, MCPX dump or virtual hard disk.

**What runs today** · [Dusk](homebrew/dusk/README.md), an original Rust Xbox homebrew demo, runs as a loose XBE and an XISO. It starts a worker thread, reads a scene from disc, animates a sailboat and saves a visit counter between launches. [Prism](crates/vektor-core/src/prism.rs) uses the NV2A command processor to draw a rotating crystal with depth testing, color interpolation and alpha blending. [Orbit](homebrew/orbit/README.md) uploads an NV2A vertex program to project a textured planet and its translucent rings. The 640×480 controller monitor and the eight-band test guest also run.

![Dusk at frame 180 in RetroArch](docs/dusk.png)

[M3–M5 verification guide](docs/verification.md) · [Architecture](docs/architecture.md) · [GitHub builds](https://github.com/koundinyalanka1/vektor/actions/workflows/ci.yml)

**Compatibility** · The interpreter runs IA-32, x87, MMX and SSE1 code. [Hardware replays](docs/cpu-recordings.md) and [opcode matrices](crates/vektor-cpu/src/tests/opcode_map.rs) exercise decoding, arithmetic and guest faults. Exact Coppermine behavior is still under test. The kernel has 215 callable ordinals and 25 data imports. All imports in the five NXDK runtime builds tested in CI resolve. [Orbit](homebrew/orbit/README.md#optional-nxdk-runtime-comparison) completes a 257-frame rotation. The stock Hello, File Find, [Triangle](crates/vektor-core/tests/triangle.rs) and [Mesh](crates/vektor-core/tests/mesh.rs) samples also run. General NXDK compatibility and commercial titles are unverified.

**Devices** · Guest programs can poll USB0 for gamepad input and send dual-motor rumble. Guest audio supports AC’97 PCM and an initial MCPX PCM/ADPCM buffer voice path. The software GPU runs vertex programs and supports single-stage 2D textures, render-to-texture feedback and up to eight general register combiners followed by the final combiner. Save states work in the CLI and Libretro. Guest interrupt gates can receive USB0, vblank and audio IRQs. Guest kernel interrupt handlers can service shared lines and schedule deferred callbacks. MCPX command processing, complete programmable shaders and hardware acceleration remain in development. The [architecture and roadmap](docs/architecture.md) distinguish implemented behavior from planned work.

## Download a test build

Open a successful [GitHub Actions run on main](https://github.com/koundinyalanka1/vektor/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush) while signed in. Download **`vektor-all-platforms`** for all five cores, desktop runners, four homebrew discs, source, profiles and file checksums. Extract the archive and follow [START-HERE.md](docs/start-here.md). Builds expire after 14 days.

For a smaller download, extract the artifact for your platform and `vektor-Dusk-and-Orbit` into one directory. The commands below use this layout.

On a desktop, load the `vektor_libretro` core in RetroArch and open `dusk.xiso`. For a headless check on Linux or macOS, run `chmod +x vektor` after extracting the Actions archive, then run the following command. On Windows use `.\vektor.exe`.

```sh
./vektor dusk.xiso --frames 180 --save-dir saves --expect-video 99ff346aa6b1c32f
```

The mobile downloads contain an Android shared library or an iOS static library for frontend integration. An iOS app needs a signed host build.

## Run the test guest

Install Rust 1.85 or newer with Cargo and the native linker for your host. The ten crates use only Rust's standard library and each other.

```sh
cargo run --release -p vektor-cli -- --probe --expect-video 9db0e3fddeebc725
```

A successful run prints `state=Halted`. The test guest deliberately calls `HalReturnToFirmware` after writing the last pixel. To exercise the file loaders, create a new fixture and run it by path.

```sh
cargo run --release -p vektor-cli -- --make-probe target/probe.xbe
cargo run --release -p vektor-cli -- --make-probe target/probe.xiso
cargo run --release -p vektor-cli -- target/probe.xiso --frames 60 --output target/frame.ppm
```

The runner also accepts a directory containing `default.xbe`. Omit content to display the monitor. `--buttons 0x0100` holds RetroPad A, `--ram 128` selects debug memory and `--help` lists options. Output files must have new names. A guest fault returns a failing exit code with the frame and guest EIP.

With a save directory, user preferences written by an Xbox program persist across titles in `vektor/settings/console.dat`. The simulated console defaults to English, North America, NTSC-M and 4:3. Libretro's Auto aspect option follows the guest widescreen setting.

### Test NV2A drawing

![Orbit rendered by the Libretro core in RetroArch](docs/orbit.png)

[Build Orbit](homebrew/orbit/README.md) or use `orbit.xiso` in the homebrew artifact. On each vertical blank the guest submits 2,498 triangles through PFIFO. A full rotation takes 256 guest frames. The software implementation can take much longer than real time.

```sh
./vektor orbit.xiso --frames 257 --profile --expect-video 8e2041f7d0e312d3
```

![Prism captured at frame 45 in RetroArch](docs/prism.png)

Prism is an original test XBE with a three-second loop of precomputed, screen-space vertices. Its guest code sets up DMA objects, submits one pushbuffer at a time, polls GET and sleeps. The software renderer writes to shared Xbox color and depth surfaces. The desktop artifacts include `prism.xiso`. To create your own copy or run the scene directly, use the commands below.

```sh
cargo run --release -p vektor-cli -- --make-prism target/prism.xiso
cargo run --release -p vektor-cli -- --prism --frames 181 --profile --expect-video 8c2ddd779d23f6fd
```

`--profile` measures each machine step and prints first-frame time, median, p95, p99 and the number over 16.67 ms. It excludes presentation, file capture and hashing. The 60 Hz guest clock is independent of achievable host frame rate.

Use `--frame-hashes trace.csv` to record separate video and audio fingerprints for every completed frame. Each row holds the guest frame number and two 64-bit FNV-1a hashes. Video covers the little-endian framebuffer words. Audio covers that frame’s interleaved little-endian stereo samples. A resumed run continues the guest frame numbers. The final `--expect-audio` check covers all audio produced by the current invocation. Hashing runs outside the step timer.

Use `--profile-csv frames.csv` for per-frame wall times, interpreter and kernel dispatch, NV2A service, scanout, instruction counts, block activity and DMA work. Choose a new output file. These measurements add host clock reads and never advance guest time. The `vektor-ARM64-profile` Actions artifact contains native Linux ARM64 timings and host metadata for Prism, Orbit and a warm module cache run. Cloud runner timings do not predict sustained mobile performance.

### Test guest audio

The audio diagnostic queues 1,000 stereo pairs through the guest AC’97 controller, then checks and clears its completion flags. It has no video output. The audio fingerprint covers all frames in order, including silence. The optional WAV file contains interleaved, signed 16-bit PCM at 48 kHz. The second probe programs a looping stereo ADPCM voice in guest RAM, reads its playback cursor and pauses after 22 ms. The third uploads a nine-word DSP program to halve both front bins. The fourth sends the same samples through GP scratch, the encode processor, a stereo FIFO and the AC’97 master. Both DSP routes should produce the same audio fingerprint. Enable **Experimental MCPX DSP interpreter** on reload in RetroArch or use `--dsp`. Unsupported DSP programs can stop the guest, so this option defaults to disabled.

```sh
cargo run --release -p vektor-cli -- --audio-probe --frames 2 --expect-audio 37906ef6ecaf3cf5 --audio-output target/check.wav
cargo run --release -p vektor-cli -- --voice-probe --frames 2 --expect-audio c5eb620b7aa12666
cargo run --release -p vektor-cli -- --dsp-probe --dsp --frames 2 --expect-audio ab2e0c963c64a553
cargo run --release -p vektor-cli -- --dma-audio-probe --dsp --frames 2 --expect-audio ab2e0c963c64a553
```

### Inspect a title before running it

```sh
cargo run --release -p vektor-cli -- --imports path/to/default.xbe > imports.csv
cargo run --release -p vektor-cli -- --kernel-exports > exports.csv
```

`--imports` also accepts an XISO or a directory. It reads the XBE and reports every kernel thunk in image order, including duplicates, without running guest instructions or creating saves. The title and counts go to standard error. `--kernel-exports` lists all 374 ordinal slots. A `missing_data` entry prevents linking. Calling a `missing_function` or `reserved` slot faults at execution. A listed function can still have unsupported argument combinations. Use `--trace-kernel` during a run to see which calls actually occur.

### Homebrew and saves

The optional system partition uses only the `vektor/C` folder inside RetroArch’s system directory or the CLI’s `--system-dir PATH`. Guests can mount it as read-only `C:`. Keep only files you intend to share with the guest there. The stock NXDK File Find test enumerates an example folder and file and reaches its completion message without a dashboard image.

[Build Dusk](homebrew/dusk/README.md) separately to test a compiler-generated guest. The CLI option `--trace-kernel` reports calls by frame, cycle, thread and ordinal. Pass `--save-dir PATH` for persistent guest files. RetroArch supplies its save directory automatically. Without a save root, writable files last for the current session. The guest sees the directory containing a loose XBE as its read-only D drive. Use a dedicated folder with trusted content.

```sh
target/release/vektor target/dusk/dusk.xiso --frames 180 --save-dir target/saves --expect-video 99ff346aa6b1c32f
```

### Save and resume

Use RetroArch’s **Save State** and **Load State** with the current `vektor_libretro.info` installed. In the CLI, use a new `.vks` filename and the same guest executable, RAM setting, DSP and x87 modes for both runs. The second command advances 44 additional frames.

```sh
./vektor prism.xiso --frames 1 --save-state prism.vks
./vektor prism.xiso --load-state prism.vks --frames 44 --expect-video 15ac8cd8cb85e13c
```

The CLI uses the core’s raw state format. RetroArch wraps the data in its own container. A state may contain guest memory, input and cached save files. Keep it private and load only trusted files. Restore leaves existing files on disk in place. Later guest writes can update them. The current Libretro buffer costs 112 MiB with retail RAM or 176 MiB with debug RAM, before frontend compression. Disable rewind on memory-constrained devices. [Format and limitations](docs/states.md)

## Use RetroArch

```sh
cargo build --release -p vektor-libretro
retroarch -L target/release/libvektor_libretro.so
retroarch -L target/release/libvektor_libretro.so target/probe.xbe
```

The first launch needs no content. Use **Start Core** in the RetroArch menu to open the controller monitor. For a manual installation, copy the shared library into the frontend's core directory under the conventional `vektor_libretro` name with its platform extension. Copy [vektor_libretro.info](vektor_libretro.info) into the core info directory. RAM size, **Cache SPIR-V shaders on disk** and **Use fast f64 x87 arithmetic** take effect on content reload. Aspect selection is live. The CLI equivalent of fast arithmetic is `--fast-fpu`. It can lose precision and change guest results.

**Vulkan scanout** is opt-in. Select the Vulkan video driver in RetroArch and choose **Scanout → vulkan** in the core options, then reload. This mode requires Libretro Vulkan interface v5. It presents the scalar renderer’s finished frame through a Vulkan image. The default **software** option uses the XRGB8888 callback. If the frontend declines negotiation the core logs the fallback. [Tested on Linux](docs/vulkan.md) using Mesa’s software Vulkan driver.

**vulkan-draw** submits eligible Prism, Orbit, stock NXDK Triangle and Mesh frames as Vulkan triangles with depth, blending, guest vertex programs and stage-zero textures. This experimental comparison mode keeps the CPU-rendered guest surfaces coherent. It duplicates rasterization work and does not yet accelerate emulation. Select **Vulkan draw resolution** from 1× to 4× and reload to render these triangles at up to 2560×1920. Guest surfaces and unsupported frames stay at 640×480. Higher settings consume more GPU memory per frame in flight.

The optional `--shader-cache DIR` switch translates shaders used by actual draws and caches Vulkan SPIR-V modules under `DIR/vektor/spirv-v1`. The RetroArch option uses the frontend save root. It defaults to disabled. The CLI reports compilation, memory reuse, disk hits, errors and deferred requests. This prepares shader modules while the scalar renderer draws the frame. In **vulkan-draw** the option also saves [device-specific pipeline data](docs/vulkan.md#native-pipeline-cache) on shutdown. Use a trusted local save directory.

![Vektor running the RetroPad monitor in RetroArch](docs/monitor.png)

| Host | Cargo release output |
|---|---|
| Linux | `libvektor_libretro.so` |
| Windows | `vektor_libretro.dll` |
| macOS | `libvektor_libretro.dylib` |
| Android ARM64 | `aarch64-linux-android/release/libvektor_libretro.so` under `target/` |
| iOS ARM64 | `aarch64-apple-ios/release/libvektor_libretro.a` under `target/`, link into the frontend |

For iOS, install the Rust target and select just the static library. A signed app and Apple tooling are needed for device deployment.

```sh
rustup target add aarch64-apple-ios
cargo rustc --release -p vektor-libretro --target aarch64-apple-ios --crate-type staticlib
```

For Android, set `CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER` to the NDK's `aarch64-linux-android26-clang` for your build host.

```sh
rustup target add aarch64-linux-android
cargo rustc --release -p vektor-libretro --target aarch64-linux-android --crate-type cdylib
```

## Develop and verify

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
```

Start with the [machine loop](crates/vektor-core/src/lib.rs), [test guest](crates/vektor-core/src/probe.rs) and [boot tests](crates/vektor-core/tests/boot.rs). The design guide covers [memory ownership](docs/architecture.md#3-memory-and-coherence), the [CPU](docs/architecture.md#5-interpreter), [kernel](docs/architecture.md#6-kernel), [NV2A](docs/architecture.md#7-nv2a-and-presentation), [frame schedule](docs/architecture.md#9-one-frame-at-60-hz) and [milestones M0–M5](docs/architecture.md#11-milestones-and-exit-criteria).

Keep changes clean-room and JIT-free. Cite public hardware references or reproducible observations for new behavior and include a regression test. Do not submit proprietary SDK code, firmware, games or keys.

## License

[Apache License 2.0](LICENSE). Vektor is an independent project and has no affiliation with Microsoft, NVIDIA or the Libretro project.
