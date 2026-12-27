# Vulkan presentation

Vektor can hand a frame to RetroArch through Libretro Vulkan interface v5. Choose the Vulkan video driver and **Scanout → vulkan** in core options, then reload content. The default is software. A rejected hardware request logs a warning and retains XRGB8888. Once the frontend has accepted the request, the core requires a working interface. A failed context or frame reports a diagnostic and requests frame duplication.

The [adapter](../crates/vektor-libretro/src/vulkan/mod.rs) owns only the objects it creates. It uses the frontend's instance and device procedure resolvers. No Vulkan loader link dependency is introduced. The [ABI declarations](../crates/vektor-libretro/src/vulkan/abi.rs) follow [libretro_vulkan.h](https://github.com/libretro/RetroArch/blob/master/libretro-common/include/libretro_vulkan.h) and Vulkan 1.0. All foreign calls remain inside the Libretro crate.

1. During `retro_load_game` request `RETRO_HW_CONTEXT_VULKAN`. On context reset check interface type, version and required function pointers, then query memory types. A reset without destroy means the old device was lost.
2. On first use of each frontend sync index allocate a host-visible coherent buffer, an optimal 640×480 mutable-format BGRA8 image with transfer and sample usage, an image view, a command pool and a primary buffer. Each index owns independent resources.
3. Wait on the current index before mapping, resetting the pool or reusing the image. Convert the ignored X byte to opaque alpha. Transition the whole image through transfer destination to shader read. Supply the command buffer and stable image descriptor to the frontend, then call the video callback with `RETRO_HW_FRAME_BUFFER_VALID`. Keep the descriptor address stable for screenshot and paused-frame duplication.
4. Lock the queue and wait for device idle on shutdown. Destroy each slot's command pool, image view, image and buffer before freeing the corresponding memory. No device object is serialized.

## Experimental draw submission

Choose **vulkan-draw** for host rasterization of supported frames. The [capture](../crates/vektor-nv2a/src/replay.rs) starts with a full depth/stencil clear of distinct 640×480 color and depth surfaces. When color is preserved, copy the original pixels after the clear and load them into the host attachment before drawing. The capture verifies both surfaces' page versions between draws and at same-frame presentation. Keep one completed frame for guests that flip at the next vblank. For a delayed flip, validate the selected color buffer again. Its original depth clear and draws reproduce the host depth buffer even if the next guest frame has already reused that memory. A reset, state restore or replay mode change drops both captures. Adjacent triangles sharing shader, depth, culling, write and blend settings form one batch. Unsupported draws discard the pass and present the authoritative scalar image. The frame limit is 65,536 vertices and 1,024 batches.

For separate depth and color clears, a full color clear before drawing replaces the preserved background. After drawing, up to 4,096 rectangular full-channel clears can draw bitmap text in submission order. The adapter clips and scales each rectangle and records `vkCmdClearAttachments` inside the render pass. Check the prior page versions before each clear. Another draw after these rectangles invalidates the replay. Map all eight depth comparisons, winding and face masks to the Vulkan pipeline. Stencil is eligible only if it cannot reject fragments. Guest stencil writes still go to the unified RAM image.

The [graphics adapter](../crates/vektor-libretro/src/vulkan/graphics.rs) builds Vulkan 1.0 pipelines from vertex and fragment SPIR-V. Inputs are pretransformed positions or vertex program registers v0, v2, v3 and v9. Each 64-byte vertex carries position, diffuse, TEX0 and normal. Fixed-function matrix draws use a generated DP4 program with per-vertex diffuse light evaluated on the CPU. The adapter binds 192 vector constants and two normalization vectors at binding 0, two final and sixteen general combiner factors at 1 and an optional texture at 2. For a pitched rectangle texture the shader divides TEX0.xy by the width and height before sampling. BGRA8 pixels are uploaded after guest format conversion. The sampler handles repeat, mirrored repeat and clamp to edge with nearest or linear filtering. A pass can use up to 16 shader pairs, one set of constants and a single texture up to 512×512. Changes to the sampler, load operation or shader list retire graphics resources on the next reuse of that idle slot. The rasterizer supports interpolated diffuse color, optional LESS depth testing, depth writes and source-alpha blending. The shader binaries must match the translator's output before creating modules. Color uses BGRA8 and depth uses D32 float. Render only with attachment and blend support. A pipeline barrier makes color writes visible before frontend sampling. Graphics objects and pipeline variants live per sync index. The frontend keeps queue ownership.

The CPU reference still renders to unified RAM so the guest sees its own stores, including during a save or a later texture read. This experimental path duplicates work. It establishes graphics execution and comparison before implementing deferred guest readback. Unsupported combinations, including incompatible changes of uniforms or textures, use transfer presentation.

### Internal resolution

`vektor_scale` selects 1×, 2×, 3× or 4× for eligible draws at load time. The frontend receives a 640×480 base size, scaled maximum dimensions and the real attachment size on each video callback. Scale the color and depth attachments, viewport, scissor and render area together. The projection normalization still uses 640×480. Expand any preserved background by repeating the original pixels in both axes before attachment load. Geometry then rasterizes at the new sample positions. Guest addresses, texture coordinates, pitch, scalar output and checkpoints are unchanged.

A sync index can own one slot at native resolution for transfers and one at the chosen draw scale. At 4× each draw slot requires about 60 MiB for the two attachments and upload area before textures, driver alignment and pipeline objects. The 1× default minimizes that cost. Transfers always present at native resolution.

## Native pipeline cache

The **Cache shaders and Vulkan pipelines on disk** option enables a [VkPipelineCache](../crates/vektor-libretro/src/vulkan/cache.rs) in `vulkan-draw`. Each device context owns one cache shared across its sync slots. The driver derives pipeline keys from shaders, layouts and fixed state. Uniform values and texture pixels change independently. No guest memory or checkpoint contains driver data.

On normal teardown, read the cache only after the queue is idle. Limit the opaque payload to 16 MiB, verify the Vulkan v1 header and replace `vektor/vulkan-v1/<os>-<arch>.vpc` via a temporary file under the save root. Vektor checks the file version, driver version, pointer width, length, checksum, GPU vendor and device IDs and pipeline cache UUID before reuse. A rejected cache starts cold. If the driver returns fewer than 32 bytes, retry once with extra capacity. Mesa 26.2.4 on Ubuntu 26.04 has returned only 20 bytes with a successful status. If the retry is also short, discard the result and check that the next launch starts cold. Set `VEKTOR_REQUIRE_CACHE=1` in tests to require a driver that can export a complete header. If cache creation fails altogether, drawing continues without it. A driver can accept a cache but reuse no compiled work.

Use a trusted local directory. The checksum detects accidental damage and cannot authenticate opaque driver data. Do not import other users' cache files. The cache is disposable and separate from guest storage.

## Verification

The Linux [integration test](../crates/vektor-libretro/tests/vulkan.rs) starts separate RetroArch processes with the Vulkan video driver. It feeds Prism through software scanout and through the Vulkan core interface. Each run presents 12 frames to exercise index reuse. It requires a Khronos validation layer, checks for errors and compares the full PNG files for software and transfer. Three additional Prism runs require a 318-triangle Vulkan draw, identical screenshots and the expected cache behavior on first use, restart and after truncating the file. Set `VEKTOR_ORBIT` to the built Orbit XISO path to also require a 2,498-triangle textured submission as in Linux CI. The fixed-function Prism fixture compares the scalar and Vulkan results after transforming and lighting every vertex. Another three launches check submitted dimensions and a change in the rendered image at 2× through 4×. Install RetroArch, Mesa Vulkan drivers, Vulkan validation layers, Xvfb and xauth.

```sh
cargo build --locked --release -p vektor-libretro
export VK_ICD_FILENAMES="$(find /usr/share/vulkan/icd.d -name 'lvp*json' -print -quit)"
VEKTOR_PIXEL_COMPARE=1 VEKTOR_ORBIT="$PWD/target/orbit/orbit.xiso" \
  xvfb-run -a cargo test --locked -p vektor-libretro --test vulkan vulkan_scanout -- --ignored --nocapture
```

With `VEKTOR_PIXEL_COMPARE=1` the test also uses ImageMagick's `compare` tool on the full RGB screenshots at frame 12. It requires a normalized root mean square error below 0.02. This regression threshold detects major differences while allowing edge and sampling variations. With the general combiner enabled in Orbit, the local Mesa software Vulkan run measured 0.00145 for Prism and 0.00814 for Orbit. Both Linux CI jobs perform the comparison.

Run the second test with the filter `pbkit_delayed` in place of `vulkan_scanout`. It takes `VEKTOR_NXDK_SAMPLES` pointing to the parent of `triangle-runtime` and `mesh-runtime`. It runs both stock samples for 40 frames through software and Vulkan draw modes, requires 3 and 432 submitted triangles respectively and uses the same 0.02 RGB error limit. With Mesa llvmpipe on Linux x86-64 the measured errors were 0.00092 for Triangle and 0.00102 for Mesh, including their text counters. The NXDK job builds the inputs from the pinned public toolchain.

On Linux x86-64, RetroArch 1.20.0 with Mesa 25.0.7 llvmpipe matched the CLI at Prism frame 45 and Orbit frames 2 and 17. These comparisons cover the Vulkan transfer, synchronization and presentation path. A separate Prism frame 45 comparison using actual Vulkan triangles had a normalized RGB root mean square error of 0.00145 relative to scalar output. The same comparison at Orbit frame 17 with programmable projection and bilinear sampling measured 0.00798. Expect differences in interpolation, depth precision and blending. The ARM64 job repeats the Prism and Orbit decisions on Linux Mesa. Physical mobile GPU execution and MoltenVK remain unverified.

## Run the same comparison on Apple Silicon

The macOS test uses the same Rust core and Vulkan interface. RetroArch must support Vulkan, use MoltenVK through the Vulkan loader, and load cores from the selected path. Use an interactive macOS session with the Khronos validation layer installed and visible to the loader. Install ImageMagick for the RGB comparison and build [Orbit](../homebrew/orbit/README.md) first. Adjust the executable path for the installed frontend.

```sh
cargo build --locked --release -p vektor-libretro
export VEKTOR_RETROARCH="/Applications/RetroArch.app/Contents/MacOS/RetroArch"
export VEKTOR_ORBIT="$PWD/target/orbit/orbit.xiso"
export VEKTOR_PIXEL_COMPARE=1
cargo test --locked -p vektor-libretro --test vulkan vulkan_scanout -- --ignored --nocapture
```

Set `VEKTOR_CORE` to override the default `target/release/libvektor_libretro.dylib`. To check the stock samples, set `VEKTOR_NXDK_SAMPLES` as above and use the `pbkit_delayed` filter. The test requires both MoltenVK and the validation layer library to appear in the log and fails on validation errors or a missing hardware submission. A frontend that links MoltenVK directly without a loader cannot run this validation procedure. A failed run leaves its temporary directory with logs and screenshots. The Apple CI job compiles shader translations with the macOS and iOS SDKs. This separate runtime check still requires a Metal device.
