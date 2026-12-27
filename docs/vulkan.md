# Vulkan presentation

Vektor can hand a frame to RetroArch through Libretro Vulkan interface v5. Choose the Vulkan video driver and **Scanout → vulkan** in core options, then reload content. The default is software. A rejected hardware request logs a warning and retains XRGB8888. Once the frontend has accepted the request, the core requires a working interface. A failed context or frame reports a diagnostic and requests frame duplication.

The [adapter](../crates/vektor-libretro/src/vulkan/mod.rs) owns only the objects it creates. It uses the frontend's instance and device procedure resolvers. No Vulkan loader link dependency is introduced. The [ABI declarations](../crates/vektor-libretro/src/vulkan/abi.rs) follow [libretro_vulkan.h](https://github.com/libretro/RetroArch/blob/master/libretro-common/include/libretro_vulkan.h) and Vulkan 1.0. All foreign calls remain inside the Libretro crate.

1. During `retro_load_game` request `RETRO_HW_CONTEXT_VULKAN`. On context reset check interface type, version and required function pointers, then query memory types. A reset without destroy means the old device was lost.
2. On first use of each frontend sync index allocate a host-visible coherent buffer, an optimal 640×480 mutable-format BGRA8 image with transfer and sample usage, an image view, a command pool and a primary buffer. Each index owns independent resources.
3. Wait on the current index before mapping, resetting the pool or reusing the image. Convert the ignored X byte to opaque alpha. Transition the whole image through transfer destination to shader read. Supply the command buffer and stable image descriptor to the frontend, then call the video callback with `RETRO_HW_FRAME_BUFFER_VALID`. Keep the descriptor address stable for screenshot and paused-frame duplication.
4. Lock the queue and wait for device idle on shutdown. Destroy each slot's command pool, image view, image and buffer before freeing the corresponding memory. No device object is serialized.

## Verification

The Linux [integration test](../crates/vektor-libretro/tests/vulkan.rs) starts two separate RetroArch processes with the Vulkan video driver. It feeds Prism through software scanout and through the Vulkan core interface. Each run presents 12 frames to exercise index reuse. It requires a Khronos validation layer, checks for errors and compares the full PNG files. Install RetroArch, Mesa Vulkan drivers, Vulkan validation layers, Xvfb and xauth.

```sh
cargo build --locked --release -p vektor-libretro
export VK_ICD_FILENAMES="$(find /usr/share/vulkan/icd.d -name 'lvp*json' -print -quit)"
xvfb-run -a cargo test --locked -p vektor-libretro --test vulkan -- --ignored
```

On Linux x86-64, RetroArch 1.20.0 with Mesa 25.0.7 llvmpipe matched the CLI at Prism frame 45 and Orbit frames 2 and 17. These comparisons cover the Vulkan transfer, synchronization and presentation path. NV097 rasterization still runs in Rust on the CPU. The generated vertex and fragment modules have independent SPIR-V validation. Physical GPU execution, ARM64 driver behavior and MoltenVK remain unverified.
