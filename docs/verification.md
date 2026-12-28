# Verifying M3 through M5

The [architecture](architecture.md#11-milestones-and-exit-criteria) defines the milestones. The [workflow](../.github/workflows/ci.yml) runs the checks below in separate jobs. Its summary links to downloads for each platform and to the raw ARM64 measurements. Build and test from the repository root. The workspace has no external Rust crate dependencies.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --release --workspace
```

The ordinary test run skips checks that require extra tools or fixtures. Run those explicitly as described below. For an example of the full pipeline, see [the e3fbef6 run](https://github.com/koundinyalanka1/vektor/actions/runs/52072012165).

## M3 · Processor, controller and audio

| Check | Evidence and limits |
|---|---|
| IA-32 | The [opcode map](../crates/vektor-cpu/src/tests/opcode_map.rs) compares 1,826,816 encoding and length cases. [Hardware recordings](cpu-recordings.md) check the defined results of individual instructions on a 386EX. Protected-mode tests cover paging, task transitions, traps, interrupts and restart. |
| x87, MMX and SSE1 | The [numeric tests](../crates/vektor-cpu/src/numeric) check opcode selection and numerical fingerprints. The reference arithmetic samples came from an AMD EPYC. See [precision and remaining validation](architecture.md#processor-coverage-and-remaining-validation) before interpreting a match as evidence about the Pentium III. |
| Branches and self-modifying code | [CPU tests](../crates/vektor-cpu/src/lib.rs) exercise both cache ways, split instructions, page changes and import rebinding. [Flag tests](../crates/vektor-cpu/src/flags.rs) compare all 16 conditions with full EFLAGS materialization. |
| Controller | A [guest](../crates/vektor-core/tests/usb.rs) enumerates XID through OHCI, reads a report across pages and sends rumble. USB0 is at `0xFED00000`. AC’97 is at `0xFEC00000`. |
| Sound | Check stereo 48 kHz output for guest AC’97 and MCPX voices. The [audio tests](../crates/vektor-apu/src) also exercise ADPCM, gain, resampling and clipping. |

```sh
cargo test --locked -p vektor-cpu --lib
cargo test --locked -p vektor-core --test usb --test audio --test interrupts
target/release/vektor --audio-probe --frames 2 --expect-audio 37906ef6ecaf3cf5
target/release/vektor --voice-probe --frames 2 --expect-audio c5eb620b7aa12666
```

## M4 · NV2A and 3D presentation

Build [Orbit](../homebrew/orbit/README.md#build-from-the-repository-root) with the Rust packager. The NXDK job also links the same Rust object with an independent runtime. It builds stock NXDK Triangle and Mesh from the pinned upstream source. External test programs and tools are separate from the core.

```sh
cargo test --locked -p vektor-nv2a --lib
cargo test --locked -p vektor-core --test replay
target/release/vektor --prism --frames 181 --expect-video 8c2ddd779d23f6fd
target/release/vektor target/orbit/orbit.xiso --frames 257 --expect-video 8e2041f7d0e312d3
```

The exact video hashes above check the scalar guest framebuffer. To check **actual GPU submissions**, follow the [RetroArch comparison](vulkan.md#verification). It checks the reported triangle count, dimensions, screenshot error and Vulkan validation log. A fallback to framebuffer transfer fails the draw check. The tests cover the following scenes.

| Scene | Triangles in the checked draw | What to inspect |
|---|---:|---|
| Prism | 318 | Depth, source alpha, expanded primitives and colored facets |
| Orbit | 2,498 | Animated projection, sampled texture and translucent rings |
| NXDK Triangle | 3 | Delayed flip, culling and text counter |
| NXDK Mesh | 432 | Orientation, depth and trailing glyph clears |

Vulkan submission has run on Linux with Mesa. The CPU still maintains guest color and depth. The hardware route adds work. Apple CI compiles translated vertex and fragment shaders for both Apple SDKs. [MoltenVK runtime validation](vulkan.md#run-the-same-comparison-on-apple-silicon) on a Metal device remains open.

### Compare individual frames

The `compare-profiles` job replays Prism, Orbit, a warm shader cache run and the DMA audio probe on Linux ARM64 and x86-64. It compares the six counters and both output hashes for all 457 frames. A transient difference fails the job even when the final frame matches. Download `vektor-ARM64-profile` and `vektor-X64-profile` to inspect the CSV files. The packaged Linux executable repeats the comparison during assembly.

Use a fresh filename with `--frame-hashes`. The hashes are intended to detect regressions. For exact equality, compare the underlying data.

```sh
target/release/vektor --prism --frames 181 --frame-hashes prism.hashes.csv
target/release/vektor --dma-audio-probe --dsp --frames 2 --frame-hashes dma.hashes.csv
```

### ARM64 timing comparison

In a [paired run on a single Neoverse N2](https://github.com/koundinyalanka1/vektor/actions/runs/52323966056/job/161825515881), the same Rust Orbit disc ran for 257 frames per pass. Both builds used the same CLI with frame hashing. The baseline was the emulator at [c838e2a](https://github.com/koundinyalanka1/vektor/tree/c838e2a41c5f14f4856d734723793ad57fec8f44). The candidate used the faster interpreter and NV2A paths. Results appear in execution order.

| Build | First frame (ms) | Median (ms) | p95 (ms) | Frames above 16.67 ms |
|---|---:|---:|---:|---:|
| Baseline | 24.432 | 21.943 | 22.259 | 257 |
| Candidate | 16.391 | 14.409 | 14.684 | 0 |
| Candidate | 16.331 | 14.385 | 14.687 | 0 |
| Baseline | 24.469 | 21.958 | 22.267 | 257 |

The run compared checkpoints byte for byte and matched all guest counters and per-frame audio and video hashes. Reproduce the comparison with the same guest, a fresh process for each pass and a common runner. The times cover emulation and software scanout. They exclude host presentation and file output. Startup was within 0.34 ms of the deadline, so small host variations can cause misses.

## M5 · Bring-up and repeatability

Start with a private test directory. The following Linux commands use the Orbit XISO from M4. A new directory avoids reusing a previous checkpoint or shader cache.

```sh
runner=target/release/vektor
guest=target/orbit/orbit.xiso
work="$(mktemp -d)"
"$runner" --kernel-exports > "$work/exports.csv"
"$runner" --imports "$guest" > "$work/imports.csv"
"$runner" "$guest" --frames 7 --save-state "$work/start.vks"
"$runner" "$guest" --load-state "$work/start.vks" --frames 10 --save-state "$work/resumed.vks"
"$runner" "$guest" --frames 17 --save-state "$work/direct.vks" --expect-video 824640b08fa02cdd
cmp "$work/resumed.vks" "$work/direct.vks"
"$runner" --dma-audio-probe --dsp --frames 2 --expect-audio ab2e0c963c64a553
cargo test --locked -p vektor-nv2a --lib render_to_texture_cpu_store_and_in_place_feedback
cargo test --locked -p vektor-core --test shader_cache --test exceptions --test dpc --test apc
"$runner" "$guest" --frames 257 --profile-csv "$work/orbit.csv" --shader-cache "$work/cache" --expect-video 8e2041f7d0e312d3
"$runner" "$guest" --frames 17 --profile-csv "$work/warm.csv" --shader-cache "$work/cache" --expect-video 824640b08fa02cdd
```

- Compare the [state bodies](states.md) directly. A matching final screenshot alone would miss divergent CPU or device state.
- The feedback test samples rendered pixels, incorporates a CPU store and checks an overlapping source and destination. The Vulkan test separately checks a warm pipeline cache and a corrupted cache file.
- The audio probe transfers samples through the GP and EP interpreters, FIFO and AC’97. The DSP implements a subset of the 56300 instruction set. Compatibility with arbitrary effects programs remains unverified.
- For native AArch64 measurements, use the `arm64-profile` workflow artifact. A 60 Hz frame has 16.67 ms. See the [measured timings](architecture.md#10-five-performance-risks-on-arm64) and their limits. A Linux server result cannot establish sustained mobile performance.

### First trace of an authorized title

Use `--imports` with your own XBE, XISO or extracted directory. A missing data export prevents linking. A missing function blocks a path when the guest calls it. A successful import scan alone says nothing about behavior. Record the first failure with the exact build, content revision, kernel trace, PC and CPU options. Use an isolated save directory and keep guest data, save states and logs private.

```sh
target/release/vektor --imports "$TITLE" > "$work/title-imports.csv"
target/release/vektor "$TITLE" --frames 120 --trace-kernel --save-dir "$work/saves" > "$work/run.log" 2>&1
```

All imports resolve in the five pinned NXDK runtime builds. No commercial title has been verified.
