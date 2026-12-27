# Dusk

Dusk is a tiny standalone Rust Xbox guest. It animates a sailboat, lake and lighthouse at 640×480. All animation runs on the guest CPU. The background is an original pixel-art asset generated at packaging time by [art.rs](art.rs). There is no Dusk-specific rendering or kernel handling in Vektor.

![Sailboat on a lake at sunset running in Vektor through RetroArch](../../docs/dusk.png)

## Build on Linux x86-64

Run from the repository root with rustup, a stable host Rust compiler and the host linker. The guest, art generator, XBE writer and XDVDFS packer are Rust programs. The primary build needs no SDK, emulator headers, downloaded game data or external packaging tools.

```sh
mkdir -p target
rustup toolchain install 1.85.0 --profile minimal --target i686-pc-windows-msvc
rustc --edition 2024 homebrew/dusk/package.rs -o target/package-dusk
target/package-dusk
```

[package.rs](package.rs) compiles [main.rs](main.rs) as a freestanding IA-32 object for Pentium III using Rust 1.85.0 and Rust's bundled LLD. The [XBE writer](xbe.rs) supplies fifteen ordinal imports, validates the fixed-base PE32 layout and writes an unsigned homebrew XBE with title ID `564B0002`. It supports the output of this build and omits signature and section digest generation. The guest has its own `launch` entry point. The build produces two forms.

- `target/dusk/disc/default.xbe` must retain the sibling `Art/dusk.raw` file.
- `target/dusk/dusk.xiso` includes the executable and the same 1,228,800-byte asset.

The kernel ABI and volatile guest framebuffer operations in this test program are separate from the host Cargo workspace. No SDK runtime library, emulator code or firmware is linked into the guest.

## Run and check

```sh
cargo build --release --locked
target/release/vektor target/dusk/disc --save-dir target/saves --frames 180 --expect-video 99ff346aa6b1c32f
target/release/vektor target/dusk/dusk.xiso --save-dir target/saves --frames 180 --expect-video 99ff346aa6b1c32f
cargo test --release --locked -p vektor-core --test dusk rust_packaged_dusk -- --ignored
retroarch -L target/release/libvektor_libretro.so target/dusk/dusk.xiso
```

The separate integration test is excluded from ordinary workspace tests because it requires these generated files. The CI job builds them twice, checks identical discs, then runs the integration test. The expected frame fingerprints are software regression baselines. No original console capture has been used.

1. The main thread allocates contiguous RAM and starts a worker through `PsCreateSystemThreadEx`.
2. The worker reads `\Device\CdRom0\ART\DUSK.RAW` and sets an auto-reset event. The main thread waits and closes the handles.
3. The guest increments a little-endian DWORD at `U:\visits.dat`. With an empty save root, two launches produce `02 00 00 00` in `vektor/UDATA/564B0002/visits.dat`.
4. The guest selects a linear surface through `AvSetDisplayMode`, draws the boat and waves, and uses relative delays between updates. It stays in `Running`. Missing art or a failed kernel call sends it to `HalReturnToFirmware` before display setup.

For a first-frame diagnostic use `--trace-kernel --frames 1`. The worker should open and read the disc file, signal the event and terminate. The main thread should issue a save write, select the display, and enter a delay. A second boot with the same save root also issues a main-thread file read.

## Optional comparison with NXDK

The CI comparison uses an independent export list and packager. Only this extra check requires Git, make and a C++ compiler for the external NXDK tool. It writes a separate tree under `target/dusk-nxdk`. The two linked PE files must match. XBE layouts may differ and must produce the same frame fingerprints and save transitions.

```sh
git clone --filter=blob:none --no-checkout https://github.com/XboxDev/nxdk.git target/nxdk
git -C target/nxdk sparse-checkout set tools/cxbe lib/xboxkrnl
git -C target/nxdk checkout --detach 112f0f4a52076a6db1f8f67c6ca7b118cc9341e9
make -C target/nxdk/tools/cxbe
target/package-dusk target/nxdk
cmp target/dusk/dusk.exe target/dusk-nxdk/dusk.exe
cargo test --release --locked -p vektor-core --test dusk -- --ignored
```
