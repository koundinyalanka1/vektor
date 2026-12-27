# Vektor save states

A state captures one machine between calls to `run_frame`. It can also capture the initial loaded machine. The [core](../crates/vektor-core/src/checkpoint.rs) rejects attempts to save a faulted machine. The reader accepts states for the same executable, RAM configuration, DSP and x87 modes. Version 38 adds a bounded stack of up to eight active `KeSynchronizeExecution` calls. Each entry includes the caller CPU, thread ID, original IRQL and device level. Restore checks the thread, FS base, runnable state and level nesting against the scheduler or borrowed callback thread. Older versions restore an empty stack.

Version 37 stores active software exception dispatches per thread, including APC depth, registration position, retry budget and guest record pointers. The handler runs as guest code and the context remains in guest RAM. Earlier checkpoints have no active dispatches.

Version 36 preserves contiguous page marks and pending quick reboots. Reject marks outside contiguous allocations and pending reboot requests on running machines. Older states start without marks or pending reboots.

Version 35 stores a suspension count in the old one-byte suspension field and records thread references and retained contexts. Earlier states have zero or one suspension and no retained thread references. Guest priority and boost fields live in the captured KTHREAD.

Version 34 adds sampler registers for stages 1–3. Older states initialize these banks at reset. Decoded textures and physical generation stamps are discarded on restore.

Version 33 saves created directories and one filtered listing per active directory scan, including its handle, search pattern, entries and next index. Each restored scan continues from the captured listing until the guest requests a restart. Earlier checkpoints have no scans or empty virtual folders.

Version 32 preserves HAL shutdown registrations and PGRAPH setup state, including indexed CRTC and RDI ports, DMA bindings, flip counters and pending notification registers. Older checkpoints start with those fields at reset. XBEs importing MmClaimGpuInstanceMemory now put their main stack below the last 128 KiB of RAM. The PRAMIN alias is derived from the matching XBE. A checkpoint for such an XBE that still has a stack mapped over the instance area requires a fresh boot.

Version 31 adds the ordered interrupt connections, line masks, levels, pending signals, shared-handler positions and active service routine. Earlier states have no connected handlers.

Version 30 records the NV2A master masks, timer phase and alarm, framebuffer configuration and AGP command and latency. Older states start with the retail clock ratio, identity engine mask and no armed alarm. Version 29 stores the display lookup table, mask and partial read and write positions. Earlier states start with an identity ramp. Version 28 stores the DOS drive links, directory handles and targets captured by open symbolic-link handles. Older states start with the default drive assignments. Version 27 records the active task layout and a pending task-switch debug trap per CPU. Older states have no such trap. Version 26 stores initial allocation protection separately from page protections, and distinguishes system allocations from kernel stacks. For older reservations the original protection defaults to read/write. Version 25 records the resident reference count for each XBE section, in ascending virtual-address order. Immutable reload bytes come from the matching boot image. Older states have one reference per section because all sections were loaded eagerly. Version 24 saves the pre-divide position and texture coordinates for each pending transformed vertex. Earlier states retain their projected vertices. Version 23 saves the cached descriptor rights and limits of each CPU segment. Older checkpoints reconstruct flat limits from the saved selectors. Version 22 preserves the cached base and limit of a loaded 32-bit task state segment. Older checkpoints reconstruct that pair from the task register and guest GDT on use. Version 21 stores GP and EP DMA registers, interrupt flags, scatter table addresses, limits and six FIFO rings per processor. Older states leave the DMA controllers idle. Version 20 records pointer-based waits, guest timer deadlines, mutant owners and a deferred callback running while all threads are parked. Earlier states restore with those indexes empty. Version 19 adds fixed-function matrices, viewport state, light and material registers. Restore derives the shader on first use. Older states keep fixed transforms and lighting disabled. Version 18 stores both per-CPU performance counters, their event selectors and previous threshold states. Earlier checkpoints restore with counting disabled. Version 17 stores file synchronization modes, pending read and write descriptors, captured offsets and completion deadlines in FIFO order. Older checkpoints have no pending requests and their open handles keep synchronous behavior. Version 16 saves each thread’s user APC queue, alertable wait marker, delivery flag and nested interrupted CPU contexts. Older checkpoints have no APCs. Version 15 adds alpha and stencil tests, blend constant and color logic. Earlier checkpoints restore with tests and logic disabled and a zero constant. Version 14 saves per-instance 2D copy registers and subchannel bindings. Previous states start with no copy objects. Version 13 captures synthetic console settings, AV controls and SMC state. Older versions receive the factory defaults. Version 12 adds tagged kernel pool pages and block occupancy. Earlier versions contain no pool allocations. Version 11 stores the eight general combiner stages, control register and 16 additional factors. Earlier versions start with those stages disabled. Version 10 records the PCI address, device commands, interrupt controller, HLT and interrupt shadow. Older states resume with IRQs masked at the controller. Version 9 adds segment caches, descriptor tables, control and debug state for each saved CPU. Older states receive the flat boot descriptors and retain their original FS base. Version 8 captures the DSP switch and both processors' memories, registers, loops, subroutine stacks and reset state. Earlier versions require the DSP option disabled. Version 7 adds MCPX voice control registers, fractional phases, linked-list heads and the mix buffer. Older checkpoints restore with the voice processor inactive. Version 6 adds critical section waiters, queued DPC pointers and the interrupted CPU of an active DPC. Earlier versions start with those queues empty. Version 5 records the last x87 opcode and instruction and data pointers for every saved CPU. Versions 1–4 restore those fields as zero. Version 4 adds vertex instructions, constants, input registers and upload cursors. Decoded operations are rebuilt on demand. Versions 1–3 restore with the programmable stage disabled. Version 3 adds semaphore, mutant and timer records and multi-object waits. It reads version 2 states. Version 2 adds the x87 fast-mode bit. To resume a version 1 state use `--fast-fpu` or enable the corresponding Libretro option before loading the guest. Use the same disc or directory. Only the executable is fingerprinted, so modified external assets can affect later reads.

## Wire format

All integers are little-endian. The [Rust codec](../crates/vektor-common/src/snapshot.rs) writes explicit fields in declaration-list order. Boolean and option tags occupy one byte. Floating-point values preserve their bit patterns. Collection sizes use `u32`. Host indices use checked `u64` values. Each new layout requires a version change. No native struct layouts, pointers or machine code cross this boundary.

| Offset | Bytes | Meaning |
|---|---:|---|
| 0 | 8 | ASCII `VEKTOR` and two zeroes |
| 8 | 4 | Version 38 |
| 12 | 4 | Guest RAM size in bytes |
| 16 | 8 | FNV-1a of the XBE, zero for the monitor |
| 24 | 8 | Length including the 40-byte header, excluding optional padding |
| 32 | 8 | FNV-1a of the payload |

These checks identify wrong content and accidental corruption. They do not authenticate a file. Only load trusted states.

1. The core writes the execution mode, a Boolean fast-FPU setting, frame, last EIP, fractional clocks, audio position, 800 stereo sample pairs and 640×480 scanout. The reader cross-checks absolute CPU/GPU time and USB scheduling against the frame.
2. Each 4 KiB physical page starts with a byte. Bits 0–2 encode user read, write and execute permissions. Bit 7 means a page payload follows. All other pages restore as zeroes. The kernel alias is rebuilt. Previously published Libretro RAM addresses remain stable.
3. Device state includes PCRTC, PFIFO registers and incomplete commands, PRAMIN, Kelvin state, vertex data, mixer phases and samples, the AC’97 descriptor, XID reports and OHCI transfer state. Decoded textures last one synchronous draw and need no serialization.
4. The kernel records allocations, TLS templates, events, semaphore counts, mutant owners and recursion, periodic timer deadlines, threads in scheduler order, CPU register files, cached writable files and open streams. Arithmetic flags are materialized. The x87 register file retains raw extended values. Rebuild allocator holes by replaying claims within the original boot range. A wait contains one nonzero handle, or zero followed by a wait-all Boolean and 2–64 handles in argument order. Restore the timer index from armed objects. Validate ownership, limits, waiting handles, stack/TLS allocations and file names. Disc streams reopen through the current content mount. Save roots come from the live frontend.
5. Only a fully decoded candidate replaces the running machine. The CPU block cache restarts with the current XBE’s import list. Traces, queued host audio and hardware rumble are cleared. No host file is written by restore. Cached writable files resume at their saved contents. Subsequent guest writes can replace newer files in the save directory. Keep backups of valuable saves.

## Resource and frontend limits

The CLI writes exactly the used bytes to a new file. Libretro requests a fixed allocation of guest RAM plus 48 MiB, of which up to 32 MiB covers cached writable files. The remaining space covers device and kernel state, including the current display and PRAMIN. The core zeroes unused padding. Save fails if the state exceeds capacity. Restoring constructs a second machine temporarily. Frontend undo, rewind and run-ahead features can add further copies.

RetroArch should have the matching `vektor_libretro.info` in its configured info directory and the library in its configured core directory. The frontend may wrap and compress states. Its automatic load can complete several frames into a new session. Debug logging reports the restored and replaced frame numbers.

## Regression checks

```sh
cargo test --locked -p vektor-core --lib checkpoint
cargo test --locked -p vektor-core --test dpc --test interrupts
cargo test --locked -p vektor-libretro
cargo test --locked -p vektor-nv2a checkpoint_inside_inline_vertex
cargo test --locked -p vektor-kernel restore
```

Desktop CI saves Prism at frame 1 and restores it in a second CLI process before comparing frame 45. Unit tests compare uninterrupted and resumed state bytes, both sides of a split DMA packet, fractional audio replay, RAM address stability and failures after decoding most of a corrupt state. Cross-device state interchange still needs testing on physical ARM64 hardware.
