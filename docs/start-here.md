# Vektor quick start

This archive contains the same Rust Xbox emulator for five platforms. `REVISION.txt` identifies the Git commit. `source.zip` contains that revision, including the architecture guide and test instructions.

## First launch

1. Extract the archive and open the directory for your host.
2. On desktop, choose **Load Core** in RetroArch and select the `vektor_libretro` library. Copy `vektor_libretro.info` to the core info directory.
3. Choose **Load Content** and open `Homebrew/prism.xiso`. Expect a rotating crystal. To check the gamepad alone, start the core without content.

| Folder | Contents |
|---|---|
| `Windows-X64` | Libretro DLL and command-line runner |
| `Linux-X64` | Shared library and command-line runner |
| `macOS-ARM64` | Apple Silicon dynamic library and command-line runner |
| `Android-ARM64` | ARM64 shared library for a frontend with local core loading |
| `iOS-ARM64` | Static library for linking into a signed frontend build |

## Homebrew

- **Prism** shows depth testing and blending.
- **Orbit** draws a textured planet with a guest vertex program. It can run below 60 Hz.
- **Dusk** animates a sailboat and records visits in the save directory.
- **Probe** draws eight color bands and halts intentionally.

The default renderer is software. The experimental `vulkan-draw` option requires a Vulkan frontend. Reload content after switching. Vektor still renders guest surfaces on the CPU for coherent reads. Commercial games and physical mobile GPU execution remain unverified.

## Command-line checks

Run these commands from the extracted directory on Linux. On Apple Silicon replace `Linux-X64` with `macOS-ARM64`. On Windows use `.\Windows-X64\vektor.exe` and skip the permission command.

```sh
chmod +x Linux-X64/vektor
./Linux-X64/vektor Homebrew/probe.xiso --expect-video 9db0e3fddeebc725
./Linux-X64/vektor Homebrew/orbit.xiso --frames 17 --expect-video 824640b08fa02cdd
./Linux-X64/vektor --dma-audio-probe --dsp --frames 2 --expect-audio ab2e0c963c64a553
```

On Linux, `sha256sum -c SHA256SUMS.txt` checks the extracted files. The `Profile` directory holds frame timings and guest counters from Linux x86-64 and ARM64. CI compares the counters and both audio and video fingerprints for every frame. To reproduce the short Orbit trace, run the following command from the extracted directory on Linux.

```sh
./Linux-X64/vektor Homebrew/orbit.xiso --frames 17 --frame-hashes orbit.csv
diff Profile/ARM64/warm.hashes.csv orbit.csv
```

An empty diff means all 17 frames matched. Use a fresh output filename on each run. Timings depend on each host.
