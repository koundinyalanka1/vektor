# Orbit

Orbit is a freestanding Xbox program written in Rust. The guest animates a planet with two moons, translucent rings and a field of stars. It generates a new NV2A command buffer on every vertical blank. Its only imports are five public kernel functions.

![Orbit in RetroArch at the first vertical blank](../../docs/orbit.png)

## Build from the repository root

Use Linux x86-64 with rustup. The Rust [packager](../dusk/package.rs) is shared with Dusk. It selects LLVM's Pentium III target, links the guest with Rust's bundled LLD, writes an unsigned homebrew XBE with title ID `564B0004` and packs a small XDVDFS image. The guest and build tools require no proprietary headers, runtime library, firmware or other assets.

```sh
mkdir -p target
rustup toolchain install 1.85.0 --profile minimal --target i686-pc-windows-msvc
rustc --edition 2024 -Dwarnings homebrew/dusk/package.rs -o target/package-dusk
target/package-dusk --orbit
cargo build --release --locked
target/release/vektor target/orbit/disc/default.xbe --frames 17 --expect-video 824640b08fa02cdd
target/release/vektor target/orbit/orbit.xiso --frames 257 --profile --expect-video 8e2041f7d0e312d3
cargo test --release --locked -p vektor-core --test orbit rust_packaged_orbit -- --ignored
retroarch -L target/release/libvektor_libretro.so target/orbit/orbit.xiso
```

## What the test measures

1. The guest reserves contiguous memory and selects linear 640×480 scanout. Its [source](main.rs) initializes RAMHT entries, the Kelvin class, DMA objects and the FIFO channel through MMIO.
2. The guest CPU generates the sphere mesh, computes vertex lighting and moves the moons. A [Rust encoder](program.rs) packs ten NV097 instructions. The guest uploads the program and five constants at slots 96–100 each frame. Kelvin computes tilt, rotation, screen translation and 24-bit depth for the planet and rings. The moons and sky still use screen-space vertices. The surface map is a compile-time Rust array of 128×64 Morton-ordered A8R8G8B8 texels. The first general combiner multiplies the filtered texture by diffuse lighting and independently computes alpha. The final combiner reads both from R0.
3. The guest draws a background, star points and triangle fans. The planet uses triangle strips. Z24S8 testing places the moons and ring segments on either side of the planet. Translucent rings use quad strips, source alpha blending and read-only depth.
4. The guest publishes PUT and waits for GET. It then clears the PCRTC vertical blank bit and polls it between short kernel sleeps. The [test](../../crates/vektor-core/tests/orbit.rs) checks 12,112 FIFO words and 2,498 expanded triangles per display frame, a pair of video fingerprints and exact equality of frames 1 and 257.

The first 257 frames matched the earlier guest CPU projection pixel for pixel in a Linux comparison. The XBE changed, so earlier Orbit save states require the earlier executable. Frame comparisons use Vektor's software renderer. The scene has no sound. The guest's 60 Hz timeline can run slower than real time. Console behavior remains unverified. The optional runtime test below runs the same Rust object through NXDK startup.

## Optional independent packaging check

After preparing the pinned [NXDK comparison tools](../dusk/README.md#optional-comparison-with-nxdk), use the independent kernel export list and CXBE packager on the same Rust guest.

```sh
target/package-dusk --orbit target/nxdk
cmp target/orbit/orbit.exe target/orbit-nxdk/orbit.exe
cargo test --release --locked -p vektor-core --test orbit nxdk_packaged_orbit -- --ignored
```

The two PE32 executables must match byte for byte. The XBE layouts may differ. Both the loose executable and disc must pass the same regression checks.

## Optional NXDK runtime comparison

This test keeps the emulator and Orbit source in Rust. It links an independent copy of the Rust guest object with the stock NXDK CRT, thread startup and libraries. Only the comparison XBE uses those libraries. The normal guest, emulator and download bundles have no SDK dependency.

Start with the Rust build above and the pinned NXDK checkout from the packaging comparison. In Bash on Linux, install Clang, LLD and LLVM with `llvm-lib` and `llvm-dlltool` on PATH. Expand a sparse checkout with `git -C target/nxdk sparse-checkout add bin lib`. Run these commands from Vektor’s root.

```sh
export NXDK_DIR="$PWD/target/nxdk"
export PATH="$NXDK_DIR/bin:$PATH"
git -C "$NXDK_DIR" submodule update --init --depth=1 lib/pdclib lib/net/lwip
mkdir -p target/orbit-runtime
libs=("$NXDK_DIR"/lib/{xboxkrnl,pdclib,winapi,nxdk_hal,nxdk,nxdk_automount_d,xboxrt}.lib)
make -C target/orbit-runtime -f "$NXDK_DIR/Makefile" -j4 "${libs[@]}"
nxdk-link -include:_automount_d_drive -alternatename:_main=_launch \
  -out:target/orbit-runtime/main.exe target/orbit/orbit.obj "${libs[@]}"
"$NXDK_DIR/tools/cxbe/cxbe" -OUT:target/orbit-runtime/default.xbe \
  -TITLE:VektorOrbit target/orbit-runtime/main.exe
cargo test --release --locked -p vektor-core --test orbit nxdk_runtime_orbit -- --ignored
```

The linker resolves the runtime’s `main` reference to Orbit’s `launch` symbol. The initial entry remains the SDK startup routine. The test verifies the XcSHA calls, creation and exit of the launcher thread, the worker's DOS link lookup and AV setup, then checks the same GPU packet counts and video fingerprints as the freestanding guest. It loads the state after frame 17 into a fresh machine before rendering the rest of the rotation. This tests runtime startup and guest pushbuffers. It does not test the full pbkit initialization sequence.
