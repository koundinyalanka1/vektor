Warning: truncated output (original token count: 25159)
Total output lines: 511

Warning: truncated output (original token count: 25096)
Total output lines: 509

Warning: truncated output (original token count: 25186)
Total output lines: 508

Warning: truncated output (original token count: 25193)
Total output lines: 504

# Vektor architecture

**Target** · Original Microsoft Xbox · `vektor_libretro` · Apache-2.0 · Rust 2024

Vektor boots a title at its XBE entry point. Native Rust services supply the kernel ABI. The guest CPU always interprets data. The graphics boundary is NV2A register traffic, so titles built with different graphics libraries see the same device. There is no guest D3D8 library identification pass, host x86 execution mode, MCPX ROM, flash BIOS, or disk image prerequisite.

**Implementation boundary.** The controller monitor, a synthetic color-band probe, [Prism](../crates/vektor-core/src/prism.rs) [Orbit](../homebrew/orbit/README.md) and [Dusk](../homebrew/dusk/README.md) run today. Dusk is a separately compiled Rust guest with a standalone Rust XBE writer. An independent NXDK packaging path verifies the same imports, output frames and saves. It exercises the M2 boot, display, worker, file and save paths without the NXDK runtime. CI also builds an independent copy of the stock NXDK Hello sample outside the workspace sources and checks the resulting display. Descriptions marked **Planned** are contracts for subsequent work. General homebrew and commercial compatibility remain unverified. See the [acceptance criteria](#11-milestones-and-exit-criteria).

1. [Workspace and ownership](#1-workspace-and-ownership)
2. [Host boundary](#2-host-boundary)
3. [Memory and coherence](#3-memory-and-coherence)
4. [Boot and storage](#4-boot-and-storage)
5. [CPU](#5-interpreter)
6. [Kernel](#6-kernel)
7. [Graphics](#7-nv2a-and-presentation)
8. [Audio and input](#8-mcpx-audio-and-xid)
9. [One frame](#9-one-frame-at-60-hz)
10. [Performance](#10-five-performance-risks-on-arm64)
11. [Milestones](#11-milestones-and-exit-criteria)
12. [Verification](#12-verification-and-debugging)

## 1. Workspace and ownership

```text
Cargo.toml   Cargo.lock   LICENSE   README.md   vektor_libretro.info
.github/workflows/ci.yml
docs/{architecture.md,monitor.png,dusk.png}
homebrew/dusk/       README.md   {art,main,package}.rs
crates/
  vektor-common/    src/lib.rs
  vektor-mem/       src/lib.rs
  vektor-cpu/       src/{lib,decode,flags}.rs
  vektor-loader/    src/{lib,media}.rs
  vektor-kernel/    src/{lib,memory,storage,threads}.rs
  vektor-nv2a/      src/lib.rs
  vektor-apu/       src/lib.rs
  vektor-core/      src/{lib,monitor,probe}.rs   tests/{boot,dusk}.rs
  vektor-libretro/  src/{lib,abi}.rs
  vektor-cli/       src/main.rs
```

Every crate has its own `Cargo.toml`. All dependencies are workspace paths. The emulator needs Rust's standard library and the platform toolchain. Dusk uses Rust’s bundled LLD to link a 32-bit guest. The optional comparisons use the external NXDK CXBE packager. A separate [runtime test](../homebrew/orbit/README.md#optional-nxdk-runtime-comparison) also links Orbit’s Rust object against NXDK startup libraries. The standard build and distributed guests use only Rust.

| Crate | Direct Vektor dependencies | Owns |
|---|---|---|
| common | none | Bus contract, faults, clocks, RAM size, pad reports |
| mem | common | Physical arena, translations, dirty stamps, MMIO routing |
| cpu | common | Architectural context, decoder, lazy flags and reusable code cache |
| loader | common, mem | Checked image views and installation, bounded asset reads from disc and loose files |
| kernel | common, cpu, mem, loader | Export signatures, scheduler, allocation and system time |
| nv2a | common, mem | PCRTC, PFIFO parser, draws, scanout and backend contract |
| apu | common | Voice state and mixer |
| core | all seven above | Machine lifecycle, time ordering and device adapters |
| libretro | common, core | C layouts, exported symbols, frontend services |
| cli | common, core | Arguments, headless stepping, guest fixtures and frame comparison |

A machine has exactly one owner. `XboxCore` temporarily lends RAM and the device set to `CpuBus<'_, Devices>`. The CPU knows only `Bus`. The memory crate forwards device operations to `Mmio` implemented in core. A device receiving an MMIO write latches registers and queues work. After the CPU borrow ends, core lends `&mut XboxMemory` to the DMA consumer. A kernel call likewise returns a typed `Effect`. No device owns another device, a back-pointer to the CPU, or a shared RAM mutex.

The only process-wide lock protects Libretro's single session. The CLI can construct multiple independent machines. Keep instruction tables in CPU, hardware constants in devices, and frontend types in Libretro. Edit and test a leaf with `cargo test -p vektor-cpu`. Development builds use Cargo's incremental defaults. Thin LTO and single-unit code generation are release settings. Add shader compiler modules behind the NV2A boundary so CPU edits do not rebuild a graphics SDK.

## 2. Host boundary

The [adapter](../crates/vektor-libretro/src/lib.rs) exports all 25 Libretro API v1 entry points. Rust `repr(C)` declarations describe the ABI. The crate emits a `cdylib` and `staticlib`. On iOS select just the static target and link it into the frontend. On Android select the shared target using the NDK's AArch64 linker. Apple desktop, Windows and Linux use a dynamic core.

- `retro_set_environment` registers no-content support and legacy core variables. `retro_init` obtains the logger. `retro_get_system_info` requests full UTF-8 paths for `xbe|iso|xiso`. This avoids copying a full disc through Libretro.
- `retro_load_game(NULL)` starts the monitor. A valid path constructs a fresh machine before publishing a session. Reject a frontend that declines XRGB8888. Invalid content fails loading. A runtime guest fault freezes execution, logs once, shows the failing address and sends silent samples until reset.
- `retro_get_system_av_info` advertises 640×480, 60 Hz, 48 kHz. The video callback borrows a native-endian `u32` surface until it returns. Batch audio counts stereo pairs. A sample callback handles frontends without batch support.
- `SET_MEMORY_MAPS` publishes one system RAM descriptor at physical zero with a stable base and the actual 64 or 128 MiB size. `retro_get_memory_data/size(RETRO_MEMORY_SYSTEM_RAM)` expose the same bytes. The first 64 MiB are the retail view. This gives achievements clients a memory surface. Game identification and achievements support require separate validation.
- Reset reloads the path, preserves the arena address and drops all derived state. Unload drops the session. [State serialization](states.md) uses a fixed Libretro buffer and a length-delimited body. Restore validates a complete replacement before swapping it in. Unsupported special loading and cheats have no effect.
- Callbacks must obey the public ABI, including valid pointers and no concurrent modification of RAM. `try_lock` rejects recursive machine entry. `catch_unwind` fences mutable entry points. Constant-return and simple C-struct writes have no fallible Rust operations. Host aborts and invalid caller pointers cannot be recovered by a panic fence.

**Safety and W^X.** Every workspace crate outside Libretro forbids unsafe Rust. Only the adapter dereferences foreign pointers or invokes callbacks. There are no runtime code pages, executable heap allocations, mapping permission changes, guest function pointer casts, or native instruction emitters. Host GPU shader modules are submitted as data through the graphics API. Future raw host graphics calls belong to the Libretro boundary. Any future unsafe arena access or interpreter dispatch needs a documented invariant, a checked reference implementation, differential tests and profiling evidence. Safe offsets and enum dispatch remain the baseline.

| Variable | Values | Effect and activation |
|---|---|---|
| `vektor_ram` | 64, 128 | Live option, requires reload. Resize arena, descriptor and page inventory together. |
| `vektor_aspect` | Auto, 4:3, 16:9 | Live option, update geometry during run. Auto follows the guest XC_VIDEO widescreen bit, initially 4:3. |
| `vektor_fast_fpu` | disabled, enabled | Default to software extended arithmetic. Enabling the option selects binary64 for basic x87 arithmetic at the next content load. |
| `vektor_scale` | 1x–4x | On content reload, scale eligible Vulkan draws up to 2560×1920. Preserve guest pitch, the 640×480 base geometry and native-resolution transfer frames. |
| `vektor_renderer` | software, vulkan, vulkan-draw | Select XRGB8888, [Libretro Vulkan v5 presentation](vulkan.md) or experimental host draw submission on reload. |
| `vektor_shader_cache` | enabled, disabled | Opt in on reload for SPIR-V modules and device pipelines in Vulkan draw mode. |
| `vektor_dsp` | disabled, enabled | Experimental DSP56300 interpretation on reload. Default disabled. |

Only working options are advertised. Unsupported hardware requests must be reported, never silently changed into successful guest work.

## 3. Memory and coherence

The [actual memory type](../crates/vektor-mem/src/lib.rs) contains a fixed `Box<[u8]>`, three tables of 1,048,576 entries and one 64-bit write generation per physical page. The hot lookup is `table[va >> 12] | (va & 4095)` after checking the sentinel. Each entry is the byte offset of a page in the arena, a compressed host address. This takes 12 MiB for all three tables on ARM64. Three raw pointer tables would take 24 MiB. `u32::MAX` forces a fault or device path. The implementation uses checked slices and little-endian loads. A direct-pointer specialization can derive `arena_base + offset` within the memory accessor if benchmarks justify it. Never store host pointers in state files.

```rust
pub trait Bus {
    fn fetch8(&self, va: u32) -> GuestResult<u8>;
    fn stamp(&self, va: u32) -> GuestResult<CodeStamp>;
    fn read_bytes(&self, va: u32, out: &mut [u8]) -> GuestResult<()>;
    fn write_bytes(&mut self, va: u32, data: &[u8]) -> GuestResult<()>;
    fn read32(&mut self, va: u32) -> GuestResult<u32>;
    fn write32(&mut self, va: u32, value: u32) -> GuestResult<()>;
}
```

| Guest address | Current meaning |
|---|---|
| Low virtual pages | Identity mappings for loaded image and stack. Null page and stack guard unmapped. |
| `0x8000_0000 + pa` | Kernel RAM alias over installed physical memory. Data accesses use RAM. Control transfers to reserved ordinal addresses trap before fetch. |
| `0xFD00_0000..0xFDFF_FFFF` | NV2A. PCRTC start, interrupt and interrupt-enable implemented. |
| `0xFE80_0000..0xFE87_FFFF` | APU aperture, routed and currently faults. |
| `0xFEC0_0000..0xFEC0_0FFF` | ACI (AC’97 audio). PCM-out bus master starts at offset `0x110`. |
| `0xFED0_0000..0xFED0_0FFF` | USB0 OHCI. The [Xbox hardware map](https://xboxdevwiki.net/Memory) places this controller one MiB above ACI. |

A crossing write validates both fragments before changing RAM. CPU stores, loader copies, kernel data writes and future DMA writes go through the same physical write path. The block stamp is `(mapping epoch, physical page, generation)`. An alias store invalidates code fetched through the original VA. A changed mapping invalidates translations even when physical bytes are identical. Future DMA must validate the entire transfer and split by page. Readback of host-rendered data also bumps the affected generations. Frontend RAM inspection is read-only under the descriptor contract.

[The memory manager](../crates/vektor-kernel/src/memory.rs) maintains coalescing free extents and distinguishes internal allocations, contiguous physical runs and virtual reservations. Reserve holds a physical identity range, commit zeroes newly accessible pages, decommit revokes user access and release returns the run. Protect changes guest permissions and the translation epoch. Thread termination reclaims private context and stack regions independently of handle lifetime. Contiguous callers can request an alignment and inclusive physical bounds.

**[Guest page tables](../crates/vektor-mem/src/paging.rs).** The bootstrap uses the HLE tables while CR3 has a zero base. A guest-installed nonzero directory enables hardware-style CPU translation. Resolve ordinary 4 KiB pages and PSE 4 MiB mappings, or the four-entry PAE directory pointer table with 4 KiB and 2 MiB leaves. Combine user and write permissions at both levels and apply CR0.WP to supervisor stores. Mark traversed descriptors accessed. A crossing store probes every destination page before dirtying leaves or writing data. Deliver faults with the failing linear address and present, write, user and reserved bits. Mapped MMIO reaches its device by physical address. The block cache rechecks the physical page and generation after remaps. There is no simulated TLB.

The [page-switch guest](../crates/vektor-core/tests/interrupts.rs) remaps a called function, services a missing page from a guest IDT handler and retries the store. HLE reads return addresses and stack arguments through the active translation. Other kernel pointer accesses still use the bootstrap mappings. Guests replacing their directories must retain those mappings when invoking HLE functions. A directory at physical zero, PAE register-load checks, physical memory beyond installed RAM and nested paging exceptions need further work.

**Planned.** Generalize beyond identity-backed reservations and track frame references, cache policy and active DMA pins. Reclaim only after outstanding GPU/audio work retires.

## 4. Boot and storage

1. [Open the content](../crates/vektor-loader/src/lib.rs) as a regular XBE, a loose directory with a case-insensitive `default.xbe`, or a seekable disc. Limit the executable to 128 MiB. Probe an extracted partition at byte zero and an original Xbox game partition at `0x1830_0000`. Read sector 32 in 2,048-byte units. Check both `MICROSOFT*XBOX*MEDIA` markers at offsets 0 and `0x7EC`.
2. Validate root table sector and byte length at `+0x14/+0x18`. Walk directory nodes iteratively with a visited set and a 256 KiB root cap. Left/right offsets are 16-bit DWORD indices relative to the table. File sector and length are 32-bit fields at `+4/+8`. Attributes and name length occupy bytes 12 and 13. Read only a validated file extent. A generic ISO9660 image is outside this format.
3. Check `XBEH`, image base, header span, image span and the array of 56-byte section descriptors. Use checked VA-to-header subtraction for `0x118` certificate and `0x120` section pointers. Decode the title ID and up to 40 UTF-16 title characters. Bound the TLS directory at `0x12C` to 24 initialized bytes. Capture template, index, callback address, zero fill and alignment. Thread setup copies the template into private RAM. Nonempty callback lists currently fail loading.
4. Pair the encoded entry at `0x128` with the import-table field at `0x158`. Retail XOR masks are `A8FC57AB / 5B6D40B6`. Debug masks are `94859D4B / EFB1F152`. Accept an executable entry and an aligned in-section thunk table or decoded zero. Validate each raw and virtual extent, sort sections, reject overlaps and zero-fill tails by installing into fresh RAM. The loader stages the image for linking and TLS setup before selecting resident sections. Certificate parsing makes no signature authenticity claim.
5. Bound the zero-terminated import walk to its section and 4,096 slots. Resolve high-bit ordinal tokens, reserve the stack from the top of RAM, leave a guard page and publish the initial thread. There is no execution of guest kernel bytes. Failure discards the new machine.
6. Create the initial thread, its FS-relative control records and the TLS template. Populate a separate stack, control records and private TLS for each worker. CPU dispatch uses the current thread's FS base, including in cached blocks. TLS callbacks and complete thread metadata remain planned.
7. The [section manager](../crates/vektor-kernel/src/sections.rs) retains the original descriptor addresses across sorting and caches the linked bytes of each section. Preload sections and those containing startup code, imports or TLS data start with one reference. Other sections start absent. The first load zeroes the virtual extent, copies linked bytes, restores permissions and updates shared edge counts in the header. Further loads only increment the reference count. The final unload clears only this section’s bytes and recomputes access per page from surviving regions, including the header. Changes invalidate cached instruction blocks. The [guest regression](../crates/vektor-core/tests/sections.rs) edits executable bytes, saves between nested loads and checks reload, protection and the adjacent section. The implementation reserves the full image span at boot. Unloading does not return physical space to the allocator.

### Virtual storage

Libretro copies `GET_SAVE_DIRECTORY` at load. The CLI uses `--save-dir`. An absent root selects volatile writable storage for this session. Use the eight-digit hexadecimal title ID, with a content-derived fallback for missing or zero IDs. System-directory settings remain planned.

| Guest mount | Backing and lifetime |
|---|---|
| `D:`, `\Device\CdRom0` | Read-only XDVDFS view or loose-content root. Maintain an open disc handle for later reads. |
| `T:` | `<save>/vektor/TDATA/<id>/`, persistent title data |
| `U:` | `<save>/vektor/UDATA/<id>/`, persistent user saves |
| `X:`, `Y:`, `Z:` | `<save>/vektor/<volume>/<id>/`, title-scoped scratch. Automatic eviction is pending. |
| Machine settings (planned) | `<system>/vektor/` for optional configuration, with writable overrides in `<save>/vektor/` |

[Synchronous storage](../crates/vektor-kernel/src/storage.rs) resolves counted ANSI strings, normalizes separators and folds ASCII case. Components reject NULs, traversal, alternate streams and reserved device names. Loose-content lookup rejects symlinks, reparse points and ambiguous case matches. Save writes stage a sibling file before rename. Use a trusted, dedicated mount without concurrent host-side path changes. These standard-library path checks do not provide OS-enforced containment against a racing local writer.

Each handle has independent access, share flags and cursor. Calls preflight guest buffers, return NTSTATUS and fill IO_STATUS_BLOCK. The implementation caps individual transfers and save files at 8 MiB, cached writable data at 32 MiB and cached names at 1,024 per session. Relative root handles, directory enumeration, general renames and non-ASCII filenames remain open.

## 5. Interpreter

[CPU state and cache](../crates/vektor-cpu/src/lib.rs) · [decoder](../crates/vektor-cpu/src/decode.rs) · [flags](../crates/vektor-cpu/src/flags.rs) · [integer execution](../crates/vektor-cpu/src/integer.rs) · [numeric execution](../crates/vektor-cpu/src/numeric/mod.rs)

The interpreter starts in flat 32-bit protected mode and can switch to segmented 16-bit and 32-bit execution. Register order is EAX, ECX, EDX, EBX, ESP, EBP, ESI, EDI. It supports selected 8/16/32-bit MOV, MOVSX, MOVZX, LEA, stack operations, carry arithmetic, logic, shifts, rotates, implicit and explicit multiply, divide, bit scans and tests, atomic exchanges, conditional moves, SETcc, loops and branches. MOVS, STOS, LODS, CMPS and SCAS with repeat prefixes retire one element per budget unit so they can be interrupted and resumed. Unsupported prefixes, widths and opcodes stop at the faulting EIP. Each thread holds a separate architectural context. The machine shares the block cache across threads.

```rust
// Abbreviated private layouts. The linked modules are the compiled contracts.
struct X86Cpu { eip: u32, fs_base: u32, gpr: [u32; 8], tsc: u64, flags: LazyFlags, numeric: NumericState }
struct LazyFlags { bits: u32, pending: Option<Pending> }
struct Pending { kind: Kind, sign: u32, a: u32, b: u32, r: u32 }
struct Address { fs: bool, base: u8, index: u8, shift: u8, disp: u32 }
struct MicroOp { op: Op, width: Width, dst: Source, src: Source, next: u32 }
struct DecodedBlock {
    epoch: u64, successors: [Option<Link>; 2], start: u32, last: u32, stamps: [CodeStamp; 2], ops: Box<[MicroOp]>,
}
struct BlockCache {
    blocks: Vec<Option<DecodedBlock>>, imports: Vec<(u32, u16)>, decodes: u64,
}
```

**Decode once.** A 2,048-slot two-way set-associative cache compares full EIP and page stamps on every lookup. Each block holds up to 32 fixed-size micro-ops. Decode ModR/M and SIB into base, index, shift and sign-extended displacement. Register 8 denotes absent. LEA computes a wrapping 32-bit address without a read. Terminate on control flow, potential stores including pushes, or the first instruction that ends on another page. Stamp both ends of a crossing instruction. Speculative failure after a valid prefix of instructions ends the block. Report the failure only when execution reaches it.

**Execute.** `X86Cpu::run(bus, cache, budget)` returns retired instructions and `Exit::Budget` or `Exit::Kernel(n)`. The hot loop first checks the reserved kernel control range, obtains a valid block, executes its slice using a Rust enum match and checks the exact budget after each retirement. Instructions commit EIP after successful effects. A store always returns through cache validation before the next instruction. The caller releases the bus borrow, accounts time and dispatches any guest call. No host-stack recursion is used for guest calls or block transitions.

**Flags.** Record the last operation, both inputs and the width-masked result. Materialize CF, PF, AF, ZF, SF and OF at a reader such as Jcc. Compute parity on the low byte, use unsigned carry/borrow for CF and sign-bit tests for OF. INC/DEC preserve CF. Shifts handle carry separately. ADC and SBB materialize the incoming carry, then distinguish the carry-in and borrow-in cases in the pending operation. Bit operations preserve unrelated flags. PUSHF, LAHF, exception entry and debugger reads must see fully materialized bits. Ignore architecturally undefined bits in conformance masks.

**Address and operand sizes.** The default flat model uses 32-bit operands, addresses and stack pointers. Prefix `66` overrides the code descriptor's operand size, including near control transfers. Prefix `67` overrides its address size. Both overrides work in either direction. Wrap the offset before adding the selected data segment base. LEA returns only the offset. With 16-bit addresses, LOOP and JCXZ use CX. REP updates the low half of each active index and count after one successful element. XLAT and MASKMOVQ also honor the address override. ENTER stages up to 31 enclosing frames before publishing ESP and EBP. Packed and unpacked decimal adjustment run in the interpreter, including nondecimal AAM/AAD bases.

**[Protected-mode dispatch](../crates/vektor-cpu/src/protected.rs).** Start each thread with ring-zero code and stack selectors 8 and 16 and FS selector 48. Cache data-segment bases, [limits and access rights](../crates/vektor-cpu/src/protected/segments.rs) from GDT or LDT entries when loading selectors. Mask address-size overrides before checking the final operand byte. Handle null and read-only data selectors and expand-down limits. A fault during REP leaves the untransferred element at the current indices. Address prefixes and implicit BP or SP defaults select the base at execution time. String writes always use ES. The code descriptor selects the fetch base, inclusive offset limit, operand and addressing defaults. Keep EIP relative to CS. Reject a branch or return outside its limit before modifying the stack. Cache entries and chained links validate the base, limit, default size and both linear page stamps. Restrict HLE sentinels to the flat 32-bit code model. Stack addresses use the cached SS base, access rights and limit. SS.B controls implicit pointer arithmetic independently of operand size. A short stack preserves the high half of ESP. Preflight every interrupt or gate frame slot before writing any of them, including when the stack pointer wraps between slots. Restore the original SS cache, ESP and page permissions on a failed transition. Support same-level far branches, 16-bit and 32-bit call, interrupt and trap gates, far returns, LAR/LSL, ARPL, VERR/VERW, task-register loading, and table loads/stores. Stage the entire EIP, CS and EFLAGS frame before changing ESP. INT, INT3 and INTO save the following PC. Divide, BOUND and invalid-opcode faults restart at the current PC. IRET restores the saved flags. Read, write and execute failures from the HLE translation tables enter vector 14. CR2 records the failing address. The stack carries a present/protection bit and access type with the fault PC and RF set for a restart. The Pentium III has no fetch-specific error bit. Without a matching installed gate the interpreter returns a fault. The HLE scheduler currently saves descriptor state per thread.

**[Privilege changes](../crates/vektor-cpu/src/protected/privilege.rs).** Use supervisor accesses to read GDT, IDT and TSS entries. LTR caches the 32-bit task segment and sets its descriptor busy. Check the gate privilege on software interrupts. A far CALL through a gate checks both selectors and uses the gate’s own offset and width. Across privilege levels, read up to 31 caller parameters with the old page permissions before copying them into the new stack. A far JMP through a gate cannot change privilege. RETF with an immediate skips the copied arguments and advances the restored caller’s stack by the same byte count. When entering a more privileged handler, use the target SS and ESP pair from the TSS and push the original SS and ESP below the flags, CS and PC frame. A fault may add an error word. Validate the whole new stack before changing selectors. Check outer returns from IRET and RETF before restoring the old stack. Restrict POPF writes to IF and IOPL and consult the TSS bitmap for each covered port byte. The [privilege test](../crates/vektor-core/tests/interrupts.rs) saves at CPL 3 after modifying the TSS descriptor, then enters a kernel handler and verifies denied software interrupts, port reads and supervisor-page reads.

**Nested exceptions.** The delivery loop distinguishes benign exceptions, contributory exceptions and page faults. A second contributory exception during a contributory exception enters vector 8 with error zero. A page fault followed by a page fault or a contributory exception also takes vector 8. Update CR2 for each faulting access. A fault during double-fault delivery stops the machine with a `TripleFault` diagnostic at the original instruction. With no guest IDT, retain the original fault for the HLE debugger.

**[Virtual-8086 execution](../crates/vektor-cpu/src/protected/privilege/v86.rs).** A kernel IRETD or hardware task switch with EFLAGS.VM set creates six 64 KiB segments at paragraph bases. Every segment value including zero is valid. Use CPL 3 for paging, alignment and privileged instructions regardless of CS low bits. Always check the TSS bitmap for port access. On interrupt entry push GS, FS, DS and ES before the outer stack frame, clear their protected-mode selectors and run the handler on the ring-zero stack. CR4.VME enables 16-bit PUSHF, POPF, IRET, virtual IF and the TSS interrupt-redirection map at low IOPL. CR4.PVI enables virtual CLI and STI for protected user code. The [guest cases](../crates/vektor-cpu/src/tests/integer.rs) exercise both entry paths, redirected interrupts, interrupt blocking, far calls and privilege faults.

**[Hardware tasks](../crates/vektor-cpu/src/protected/privilege/task.rs).** A far CALL or JMP can select a 16-bit or 32-bit TSS directly or via a task gate. An IDT task gate enters a nested task. Save the outgoing return EIP, EFLAGS, registers and selectors. Validate the incoming TSS, CR3-dependent descriptor reads, LDT, stack, CS, data selectors and outgoing writes before publishing a switch. Maintain the busy flags and backlink, set CR0.TS, clear local debug enables and honor nested IRET. A task with the T bit set raises vector 1 with DR6.BT before its first instruction, even across a save. The HLE thread scheduler uses its own contexts. The current implementation stages failures before commit. Hardware can fault partway through a switch with state already installed. Matching those intermediate states remains open. The 286 layout uses word slots, preserves CR3 and omits the I/O bitmap, FS, GS and the debug field.

**[Guest ports and interrupts](../crates/vektor-core/src/ports.rs).** IN and OUT use immediate ports or DX. INS and OUTS support REP and address-size overrides. Each iteration is restartable. Validate an INS destination before reading the port. Unknown ports fault without host I/O. PCI configuration mechanism 1 reports 13 functions using device IDs and fixed resource addresses from the [Xbox PCI tables](https://xboxdevwiki.net/PCI). Command and line bytes are writable. BAR relocation, command gating and IRQ rerouting are pending. Presence in the configuration table does not imply a working peripheral.

The cascaded PIC starts fully masked. It supports four-word initialization, fixed priority, service and request reads, line masks, automatic and explicit end of interrupt. USB0, PCRTC and ACI assert level lines 1, 3 and 6. With an IDT loaded, the CPU checks IF and interruptibility between blocks. STI and SS loads inhibit delivery through the next instruction. Only acknowledge a vector after successfully building its stack frame. HLT skips guest execution until an interrupt or device deadline. The [guest tests](../crates/vektor-core/tests/interrupts.rs) verify masking, latched and delayed delivery, IRET, state restoration and PCI access. Edge-triggered lines, priority rotation, interrupt objects and full HAL dispatch are pending.

**Alignment checks.** When CR0.AM and EFLAGS.AC are both set at CPL 3, the instrumented bus checks data operand alignment. It probes page permissions before raising vector 17 with error code zero, so an unaligned store crossing a protected page raises the write page fault before modifying either page. Descriptor reads bypass this check. MOVUPS permits unaligned vectors. Aligned SSE and FXSAVE operands retain their own general protection check.

**Control and debug state.** Control-register transfers preserve the paged protected-mode HLE boundary. CR3 selects the CPU translation mode described in the memory section. CR0.TS invokes vector 7 on numeric use until CLTS. CR0.EM and CR4.OSFXSR restrict numeric execution. Debug-register moves implement the DR4/5 aliases and fixed bits. [Debug execution](../crates/vektor-cpu/src/protected/debug.rs) compares DR0–DR3 with the guest instruction address before execution, then checks successful data and CR4.DE-enabled I/O accesses for overlaps. DR7 controls byte, word and dword watches and general detect. Deliver vector 1 with DR6 causes, suppress repeat execution breakpoints with RF, and sample TF before the instruction. SS loads inhibit the debug trap through the following instruction. ICEBP enters vector 1. Simultaneous exception priorities and task-switch breakpoints need hardware checks. RDMSR and WRMSR expose the virtual timestamp offset and three SYSENTER registers. SYSENTER and SYSEXIT load the Intel flat selector, PC and SP pairs. [Two 40-bit P6 counters](../crates/vektor-cpu/src/protected/counters.rs) expose RDPMC, MSRs 0xC1–0xC2 and 0x186–0x187. Count guest instruction retirement, branches or synthetic unhalted cycles under a shared enable bit, privilege filter and event threshold. REP counts as one completed instruction. Counter programming writes are excluded. Other event codes do not advance, and overflow interrupts are pending. CR4.PCE and CR4.TSD control access outside ring zero. Other MSRs raise a protection fault with error code zero. These registers currently travel with the thread.

**Integer and context operations.** [Integer helpers](../crates/vektor-cpu/src/integer.rs) validate division by zero and quotient overflow before writing either destination. With an IDT installed, division faults enter guest vector 0 at the original EIP. A LOCK prefix requires a supported read-modify-write memory form. A single CPU instruction retires without guest interleaving or device DMA. FXSAVE and FXRSTOR use logical ST order, a physical tag mask and aligned 32-bit-mode storage. The legacy environment and FX image retain the last instruction, data pointers and opcode. CPUID supplies a fixed Coppermine family/model and a conservative feature bitmap. RDTSC reads the guest cycle count including scheduler time spent in other threads.

**Linking.** A `CALL [disp32]` at a linked import receives `Op::Import(n)` at decode. Read the current slot, push the guest return address and trap if the value is unchanged. A patched target executes normally. Indirect calls and tail jumps also trap on EIP in `0x8000_0001..=0x8000_0176`. A data slot contains an address, never an HLE code token.

**Guarded chaining.** Each decoded block can remember two successor links. Each carries the expected EIP, slot and insertion epoch. A cached link is followed only if the target still has the right epoch, EIP, mapping and code generations. Misses and evictions take the ordinary two-way lookup. No guest value becomes a host pointer. Each element still checks the retirement budget.

### Current numeric execution

The [software x87 arithmetic](../crates/vektor-cpu/src/numeric/wide.rs) keeps a 64-bit significand and aligns arithmetic in 128 bits. Normalize around bit 126, reserve bit 127 for a carry and preserve a sticky low bit when shifting. Add, subtract, multiply, divide, square root and rounding to integer respect the control word. Explicit binary32 and binary64 stores round once at the destination precision. The optional `--fast-fpu` mode narrows basic arithmetic to host binary64. Unmasked arithmetic exceptions set ES and B. A waiting x87 instruction or FWAIT then delivers vector 16. FNSTSW and FNCLEX let a guest inspect or clear the pending condition first.

The [arithmetic fingerprint](../crates/vektor-cpu/src/numeric/wide.rs) checks the raw ten-byte result and status bits `0x023F` for 719,988 finite-input operations across 24, 53 and 64 significand bits and all four rounding directions. The baseline came from the host x87 on an AMD EPYC 7763. This checks common x87 semantics. Processor-specific Pentium III behavior needs separate hardware evidence.

The [SSE reference](../crates/vektor-cpu/src/numeric/sse.rs) checks a second hardware fingerprint over 560,000 scalar operations. It includes all four rounding modes with flush-to-zero enabled and disabled. Each lane returns a value and exception flags. The instruction merges the flags and checks masks before committing its destination. PREFETCH does not read the bus. MOVNTPS and MOVNTQ commit synchronously. MASKMOVQ preflights only enabled lanes before issuing stores.

The [transcendental path](../crates/vektor-cpu/src/numeric/wide/transcendental.rs) reduces finite angles with a 66-bit approximation to π/2 and uses extended polynomial and series evaluation. Inputs with magnitude at least 2^63 leave the argument in place and set C2 for software range reduction. With an AMD EPYC 7763 reference in default extended mode, finite randomized samples of FSIN, FCOS, FPATAN, F2XM1, FYL2X and FYL2XP1 differed by at most 1, 2, 4, 2, 3 and 4 units of the last significand bit respectively. Those observed differences are not error bounds. The [hardware fingerprint](../crates/vektor-cpu/src/numeric/wide/special.rs) checks exact results for 19,459 completed reductions of each remainder kind and 20,000 FSCALE operations. Pentium III validation is still needed.

Each thread owns eight x87 slots with explicit 64-bit significands and 16-bit sign/exponents, a nonempty mask, TOP, control and status, eight four-lane XMM registers and MXCSR. Decode identifies the instruction family, primary operation, register field, r/m location and optional immediate. Numeric memory operands end the block conservatively. A faulting store leaves the x87 stack intact.

| Family | Working subset | Limits |
|---|---|---|
| x87 | FLD, FST(P), FILD, FIST(P), stack and control operations, constants, basic arithmetic, compare, square root and rounding. FCMOVcc uses lazy integer flags. Packed BCD, FXAM, FXTRACT, FSCALE and partial FPREM/FPREM1 operate on extended values. Legacy 14/28-byte environments and 94/108-byte FSAVE images use physical tags with logical register ordering. Decode binary32 and binary64 memory operands as raw fields before widening to distinguish subnormals and signaling NaNs. An unmasked denormal FLD still completes the push. An unmasked invalid load preserves TOP. Ten-byte loads, moves and stores preserve all bits. FIST(P) uses integer rounding directly on the stored significand. | The default integer x87 backend handles precision control, rounding and masked arithmetic exceptions. FSIN, FCOS, FSINCOS, FPTAN, FPATAN, F2XM1, FYL2X and FYL2XP1 use integer extended approximations. Masked stack overflow and underflow set IE and SF and provide an indefinite result. Transcendental rounding, exception priorities and partial completion rules still need hardware checks. |
| MMX | MOVD/Q, packed comparisons, wrapping and saturating arithmetic, multiplication, PMADDWD, logic, pack, unpack and shifts. SSE-era integer extensions include shuffle, min/max, average, PSADBW and masked byte stores. MMX writes set the physical slot exponent to all ones. EMMS empties the tag mask. | [52 packed operations](../crates/vektor-cpu/src/tests/numeric.rs) match 8,192 input pairs per opcode on an AMD EPYC 7763. The tests decode the register form between MOVQ loads and a store, followed by EMMS. Pentium III hardware and memory fault ordering need separate checks. |
| SSE1 | Packed and scalar moves, arithmetic, square root, comparisons, min/max, logic, shuffle, unpack, mask extraction, conversions and MXCSR transfer. MOVSS reads only four bytes. MOVAPS checks alignment before the bus access. | MXCSR rounding, sticky exceptions and FTZ are modeled. SIMD traps enter vector 19 or vector 6 according to CR4.OSXMMEXCPT, before destination writes. RCP/RSQRT use bounded approximations and may differ in low bits from Coppermine. SSE2 prefixes fault. |

[Instruction tests](../crates/vektor-cpu/src/tests/numeric.rs) execute raw guest bytes through the decoder and cache. A [mixed guest](../crates/vektor-core/tests/boot.rs) computes pixels using all three families and checks the scanout after a kernel halt. Hardware differential testing is still needed.

### Completing the Pentium III

| State | Planned semantics and checks |
|---|---|
| Protected IA-32 | Extend breakpoints, privilege transitions, page-fault delivery, task-switch fault ordering and the remaining fault error codes. Check invalid encodings and fault ordering against hardware. |
| x87 | Eight 80-bit registers with explicit significand and sign/exponent, TOP, tag word, control and status, last opcode and pointers. Implement integer guard/round/sticky arithmetic with selectable precision and all four rounding directions. Handle denormals, NaNs, masked exceptions, unmasked pending exceptions and stack faults. Fast f64 is opt-in and may round differently. Store canonical 80-bit bytes at memory and state boundaries. |
| MMX | Alias the low 64 bits of the eight physical x87 slots. Apply the MMX tag transition and restore empty tags on EMMS. Check packed overflow, saturation, lane order and shift counts. |
| SSE1 | Eight 128-bit XMM registers plus MXCSR. Preserve upper lanes for scalar operations where specified. Validate aligned MOVAPS before access. Implement exception masks, rounding, flush-to-zero and NaN selection in the guest model. Gate features on the emulated CPUID. Do not expose SSE2. |

Use scalar integer and floating-point reference paths first. Validate rounding and exceptions independently of host FP state. Avoid host compiler contraction or architecture-dependent approximations in deterministic mode.

## 6. Kernel

The [kernel crate](../crates/vektor-kernel/src/lib.rs) implements `KernelState { scheduler, cycles, memory, storage, objects }` and `ThreadScheduler { queue: VecDeque<Thread> }`. Each runnable record carries ID, priority, IRQL, CPU, suspension state, optional wait handle and an absolute wake cycle. Boot starts one thread. The scheduler scans for the highest ready priority and preserves FIFO order among ties. A relative delay converts negative 100 ns units to cycles with upward rounding. Idle time advances to the next wake or frame edge.

The `exports!` macro builds a constant ordinal-indexed array of optional signatures sized `0x177`, including reserved slot zero. The range accommodates build differences around the roughly 366 known exports. The table is sparse. Unknown functions fail with their ordinal. Known unsupported data imports fail at link time. The [ABI check](../crates/vektor-kernel/tests/abi.rs) compares every implemented callable entry with the public NXDK import definition in CI. It checks the decorated name, argument bytes and ordinal. Behavioral coverage needs separate tests.

```rust
exports! {
    3   => AvSetDisplayMode(Stdcall, 6),
    126 => KeQueryPerformanceCounter(Stdcall, 0),
    166 => MmAllocateContiguousMemoryEx(Stdcall, 5),
}
```

| Live ordinal | Behavior and current limits |
|---|---|
| 1, 2, 4 | Save and retrieve the AV data pointer, query encoder settings, blank output and retain filter controls. |
| 3 | Return a display effect with format, pitch and physical address. Fixed 640×480 mode. |
| 9, 24, 29, 45, 50, 366 | Fixed loaded tray, user preferences, factory properties and selected SMBus and SMC registers. |
| 14, 15, 17, 23 | Allocate tagged and untagged kernel pool blocks, free by exact address and return block capacity. |
| 19–21, 32–34, 51–58 | Interlocked integer and list operations. The single guest CPU performs a whole call before another scheduled thread can observe its writes. |
| 46 | HalReadWritePCISpace dispatches a bounded configuration transaction to the same PCI device seen at ports 0xCF8 and 0xCFC. The GPU’s 256-byte configuration aperture at 0xFD001800 aliases PCI 01:00.0, including the latency timer and AGP command. |
| 49 | Stop on HalReturnToFirmware, retain the last frame. |
| 67, 69, 201, 203, 208, 215 | Create, delete, open and query virtual drive links. Open and enumerate the DOS devices directory. |
| 97, 108, 110, 112, 113, 123, 131, 132, 138, 145, 149, 150, 158, 159 | Guest-memory events, mutants, semaphores, timers with optional DPCs and single or multiple object waits. |
| 99, 103, 104, 129, 160, 161, 238 | Delay, current IRQL and thread, raise to DPC level, raise/lower IRQL, yield. A thread at IRQL 2 or above retains the CPU across slices. |
| 101, 122, 277, 278, 291, 294, 295, 306 | Critical region nesting and recursive RTL critical sections with blocking, nonblocking entry and combined region operations. |
| 107, 119, 121, 137 | Initialize, insert, query execution and cancel a queued DPC. |
| 120, 125–128, 154, 156 | Interrupt and system time, counter and frequency at 3,375,000 Hz, millisecond tick at kernel alias + `0x800`. |
| 165, 166, 171, 173, 179, 180 | Contiguous allocation/free, address lookup and allocation queries. |
| 167, 169, 170, 172, 174, 181 | System memory, kernel stacks, address validity and physical page accounting. |
| 184, 199, 204, 217 | Virtual reserve, commit, decommit, release, protection changes and queries for user allocations. |
| 256 | Query live thread and open handle counts. |
| 187, 190, 202, 219, 236 | Close, create, open, read and write with event and APC completion. |
| 196, 198, 210, 211, 218, 226 | Device geometry and verification, flush, path attributes, file and volume information, seek and change end of file. |
| 186, 189, 205, 209, 225 | Create, clear, pulse, query and set manual or auto-reset events. |
| 192, 193, 213, 214, 221, 222 | Create, query and release recursive mutants and bounded counting semaphores. |
| 185, 194, 216, 229 | Cancel, create, query and arm notification and synchronization timers. No timer APC or wake-from-suspend support. |
| 206 | Queue a user APC to a thread handle or the current thread pseudo-handle. |
| 230, 233–235 | Signal and wait, single-object wait, wait-any and wait-all on up to 64 handles. User-mode alertable waits and ordinary waits with poll, relative, absolute or indefinite timeout. |
| 224, 254, 255, 258 | Resume, start, start with custom context, and terminate. Optional guest system routines receive the start function and context. |
| 260–263, 270–276, 279, 280, 286, 287, 289, 290, 296, 299, 300, 308, 310, 311, 313–317 | Counted string initialization, allocation, append, copy, comparison, case mapping, multibyte conversion and release. |
| 267–269, 281–285, 292, 293, 297, 298, 307, 309, 318, 320 | Memory primitives, integer conversion, 64-bit arithmetic, generic access masks and fastcall byte swaps. |
| 304, 305 | Convert NT ticks and 16-byte Gregorian TIME_FIELDS structures. Accept nonnegative signed NT timestamps and truncate submillisecond fields. |
| 164, 249, 259, 322, 324, 326 | Data exports for the cold-boot launch pointer, symbolic link and thread type identities, hardware flags, a synthetic 1.0.5838.1 kernel version tuple and an ANSI_STRING for `\\Device\\CdRom0\\default.xbe`. |
| 327, 328 | Load and unload a validated XBE section by its header address. |
| 335–337 | Initialize, update and finalize a SHA-1 context in guest memory. |
| 329–334 | Read and write byte, word and dword port buffers through the device bus. Preflight up to 8 MiB of memory. |

**Runtime startup.** A thread returning from its initial entry goes to PsTerminateSystemThread. The other threads continue. For an explicit TLS request reserve space below the top of the worker stack. FS:[4] and KTHREAD.StackBase point just past the block. KTHREAD.TlsData gives its address. This permits a startup routine to install an aligned self-reference at a negative index. Guest clock calibration reads the 5.5× processor ratio from MSR 0x2A and the 8:1 bus PLL from PCI 00:00.3 offset 0x6C.

**[Digest calls](../crates/vektor-kernel/src/digest.rs).** The 116-byte context uses an opaque little-endian representation with a 64-bit bit count and partial block. Finalize a copy, returning 20 bytes in network order. A guest can copy the context or resume an update after a save. Verify against standard empty, three-byte, two-block and million-byte vectors. These exports support legacy guest code. The simulated clock and settings provide no secure entropy.

**[Synthetic console settings](../crates/vektor-kernel/src/console.rs).** Index 0xFFFF returns the same 256-byte synthetic image exposed on SMBus. The standard AV pack reports NTSC-M, a North American region and English language by default. Querying factory identifiers returns synthetic values. The 19 user indices cover timezone, language, video, audio, parental controls, network, miscellaneous and DVD region settings. The guest can query them through the kernel and read their [public EEPROM offsets](https://xboxdevwiki.net/EEPROM) through SMBus. Only user settings persist, at `<save>/vektor/settings/console.dat` across titles. Without a save root they stay in memory. The 84-byte file contains a `VKTCONF1` header and nineteen little-endian words. Restoring a state changes the live settings without rewriting disk. A later explicit guest save commits the live settings. Invalid file length or magic selects defaults.

**[Memory queries](../crates/vektor-kernel/src/memory/information.rs).** NtQueryVirtualMemory reports a 28-byte record from the requested page through the next change in allocation, commitment or protection. Retain each reservation's initial protection through decommit and reprotect. Image, stack and user allocations use the HLE page tables. MmQueryStatistics counts physical pages from the configured RAM size, free lists, resident image mappings, stacks, pool and guest virtual reservations. File cache storage remains on the host. System memory and standalone kernel stacks use separate allocation types with page rounding and zeroing. Their free calls verify the allocation type and extent. The kernel alias remains read/write. Cache policy and guard pages for standalone stacks are pending.

**[Runtime library](../crates/vektor-kernel/src/rtl.rs).** Descriptor lengths and capacities count bytes. UTF-16 storage uses little-endian code units. The single-byte path maps 0–255 directly and replaces unrepresentable output with `?`. Exact Xbox code-page and casing tables are pending. Snapshot sources before overlapping moves. Preflight all destination pages. The [pool allocator](../crates/vektor-kernel/src/memory.rs) shares the physical inventory with contiguous and virtual allocations. Subpage blocks use power-of-two size classes from 32 bytes. Larger requests reserve complete pages. Track allocation tags outside guest memory and rebuild the partial-page index on restore.

**Call discipline.** Read the return address at ESP and preflight stack arguments using checked addresses. For stdcall pop the return address and argument words. For cdecl pop only the return address. For fastcall consume eligible leading DWORDs in ECX and EDX, then pop remaining stack arguments and return address. Marshal 64-bit returns in EDX:EAX. Retain the raw `u32` for NTSTATUS and interpret success by signed comparison. KfRaiseIrql and KfLowerIrql take the low byte of ECX and update FS + `0x24`. Future signatures must distinguish argument widths, fastcall eligibility, input/output buffer lengths, optional pointers, guest handles and data exports. Validate every touched page and alignment before committing state. Convert ordinary bad application pointers into the specified guest status or exception. An unimplemented service remains a visible emulator fault.

**Dispatcher objects.** [Waits](../crates/vektor-kernel/src/threads/waits.rs) validate the entire handle list a…159 tokens truncated…e counted name per success. Host paths are never serialized or reported to the title.

Volume handles accept drive roots and the corresponding device names. Partition 1 selects the current title’s U mapping and partitions 3–5 select X–Z. The model reports one shared 32 MiB live cache with 16 KiB allocation units and 512-byte sectors. Its available count reflects cached files only. XDVDFS reports the mounted image length after the partition offset, rounded down to 2,048-byte sectors, or synthetic single-layer capacity for a directory. Device controls expose synthetic geometry, partition information, length and media verification. They never reach the host device. Results and byte counts precede optional event signaling. Device-control APCs and raw volume reads remain unsupported.

**[Deferred I/O](../crates/vektor-kernel/src/storage/requests.rs).** On an asynchronous file, a read or write with an event or completion routine captures the byte offset, reserves any APC slot, resets the event and returns STATUS_PENDING. The 64-entry FIFO uses a synthetic one-millisecond delay. Stop the CPU at its next deadline, recheck guest buffers, perform the transfer and publish status and byte count before signaling the event. Queue the completion routine on the requesting thread with the context, IO_STATUS_BLOCK pointer and zero. A terminated owner cancels pending transfers. Close rejects in-use file and event handles. The host call itself runs on the emulator thread, so slow media can still stall presentation. Transfers without a notification complete inline. Synchronous handles allow an event and reject completion routines.

**[User APCs](../crates/vektor-kernel/src/apc.rs).** Queue up to 256 requests per thread. An alertable user-mode wait or delay at IRQL 0 checks the queue before blocking. An object already available wins. A request arriving later can wake the waiter with STATUS_USER_APC (0xC0). An expired deadline retains its result. Dispatch the oldest routine with three arguments on the thread's own stack. RET 12 returns through the callback trampoline. Restore the interrupted CPU and drain pending jobs in order. Keep up to eight active contexts for nested alertable calls. A DPC can preempt a user APC. The [boot test](../crates/vektor-core/tests/apc.rs) restores during a callback with a second job queued.

**[Critical sections and DPCs](../crates/vektor-kernel/src/deferred.rs).** The 28-byte RTL structure carries an event header, signed lock count, recursion depth and owner KTHREAD. Contention parks threads by physical address, so both guest aliases refer to the same queue. A final leave transfers ownership to the oldest waiter before it runs. Critical regions update the signed KernelApcDisable at KTHREAD + `0x68`. Kernel APC delivery is pending.

The 28-byte KDPC carries an inserted flag, links, routine, context and two arguments. The FIFO holds up to 1,024 entries. Below IRQL 2 the scheduler can interrupt the selected thread at a slice boundary. When all threads are blocked, borrow an interruptible thread’s unused stack, retaining its original wait record in the queue. The [timer callback test](../crates/vektor-core/tests/apc.rs) saves before expiry and during a DPC that wakes the sole waiter. Dequeue first, save the interrupted CPU and push four stdcall arguments and return address `0x80000177`. Run the guest callback at IRQL 2 until RET 16 reaches that reserved address. Validate the stack and restore the interrupted thread. A [boot test](../crates/vektor-core/tests/dpc.rs) saves during a long callback and compares the entire resumed state. Kernel interrupt objects and timer APCs are separate work.

**Time.** The deterministic cold boot epoch is November 15, 2001 at midnight UTC. Interrupt time counts elapsed 100 ns intervals. System time adds the epoch in NT units from 1601. The data imports point to 12-byte KSYSTEM_TIME records with both high halves at kernel offsets `0x820` and `0x830`. The scheduler rounds relative and absolute deadlines up to whole guest cycles. Expired absolute times return immediately.

### Planned kernel services

- **Threads and synchronization.** `PsCreateSystemThreadEx` allocates guarded stacks, TLS and a guest startup frame. Use 32 priority queues plus a ready bitmap. Track Running, Ready, Waiting, Suspended and Terminated. Wait blocks record object IDs, wait-any/all, alertability, timeout and a cancellation generation. Consume auto-reset events, semaphore counts and mutant recursion atomically. Release abandoned mutants on termination. Critical sections use guest-visible ownership plus a contention wait queue.
- **Interrupts and timers.** Order events by cycle, source priority and insertion sequence. Retain pending IRQs while masked. Deliver ISRs at their device IRQL, DPCs at DISPATCH_LEVEL, and eligible APCs at APC_LEVEL or below. Defer dispatch while above the scheduling threshold. Kernel callbacks enter guest code via a saved continuation. Convert absolute deadlines against a configured virtual epoch. Tick, interrupt time, performance counter and system time all derive from the same clock.
- **Objects and I/O.** Use typed, generation-tagged handles with independent reference counts. Normalize paths through the mount contract. Implement `NtCreateFile`, `NtReadFile`, `NtWriteFile` and `NtDeviceIoControlFile` with validated OBJECT_ATTRIBUTES, IO_STATUS_BLOCK and output buffers. Synchronous operations block the guest thread. Asynchronous submissions return STATUS_PENDING and complete at an ordered guest event, writing status and transferred bytes before signaling events or APCs. Stage host I/O separately. If data is late, pause wall-clock progress at the due event.
- **AV, hardware and settings.** Model the encoder's flicker and softening filters, additional packs, resolutions, tray transitions and SMBus subscriptions. Implement required `Hal*`, `Xe*` and `Xc*` services using documented behavior and public interoperability vectors. Do not ship console secrets or firmware.
- **State persistence.** The [version 27 codec](states.md) captures outstanding file requests and CPU callbacks. Future asynchronous GPU readbacks need a frame barrier.

## 7. NV2A and presentation

### Stage 1 · working software scanout

[Nv2aState](../crates/vektor-nv2a/src/lib.rs) owns the PCRTC start, byte pitch, interrupt latch, mask, elapsed GPU ticks and a packet decoder. `AvSetDisplayMode` accepts linear A8R8G8B8 and X8R8G8B8. `0xFD60_0800` sets the physical scanout start. Use 64-bit arithmetic to check the final row against RAM before copying. Skip pitch padding, convert little-endian words and clear alpha. Vblank sets bit 0 at `0xFD60_0100`. Writes acknowledge asserted bits. `0xFD60_0140` gates the IRQ line. IRQ3 reaches a guest-installed interrupt gate when enabled.

### Stage 2 · working software path

- [PFIFO](../crates/vektor-nv2a/src/dma.rs) exposes one active DMA channel, a 1 MiB PRAMIN aperture, CACHE1 and USER GET/PUT/reference registers. DMA contexts supply base, adjustment and inclusive limit. The RAMHT lookup hashes the handle with the channel and checks valid entries over a bounded probe sequence. Eight subchannels bind objects independently. The CPU yields after a submitting block. The machine then lends exclusive RAM access to PFIFO before running another guest block.
- Incrementing and non-incrementing packets survive PUT boundaries. Both jump formats and one-level CALL/RETURN are decoded only between packets. The walker retains GET on a failing word, suspends DMA and latches the pusher error. One service reads up to 4,096 words. The reference implementation also limits consecutive control transfers, total words and raster work per frame to bound hostile lists. These are safety limits. Timing is approximate.
- [Master interrupts and timer](../crates/vektor-nv2a/src/master.rs) combine enabled PFIFO, PGRAPH, video, timer and PCRTC sources at `0xFD000100`. The master interrupt enable gates IRQ3 independently of the source masks. The timer advances at slice boundaries using the 14:1 PLL and a programmable ratio, initially 31.25 MHz. The low register has five zero bits. A low-word match sets the alarm status until acknowledged. Its deadline can wake the scheduler from idle. Save the fractional remainder to preserve timing across slice boundaries and reload.
- [Display gamma](../crates/vektor-nv2a/src/dac.rs) uses byte registers at `0xFD6813C6–C9`. The 256-entry direct-color LUT maps the red, green and blue channels independently without mutating RAM. An identity ramp keeps the original renderer eligible. A custom ramp uses corrected software scanout and Vulkan transfer. The stock NXDK Hello regression checks frame 15 against `4ab2677fbaa25355`.
- [Copy engines](../crates/vektor-nv2a/src/blit.rs) keep method state by PRAMIN instance when a subchannel is rebound. Class 0x39 transfers byte rows at independent signed input and output pitches. Classes 0x42 and 0x62 supply DMA regions, offsets, pitches and formats to 0x5F and 0x9F image blits. The source-copy operation handles linear 8-, 16- and 32-bit pixels. Validate the first and last rows against inclusive DMA limits before any write. Stage source rows to define overlapping copies deterministically, then update physical page generations. Hardware overlap behavior, notifications, raster operations and non-unit byte strides are pending.
- [Kelvin](../crates/vektor-nv2a/src/graph.rs) accepts screen-space vertices, diffuse colors, clears, winding and selected depth and blend state. The [array reader](../crates/vektor-nv2a/src/array.rs) handles DMA A/B with stride, inline attributes, sequential draws and 16/32-bit indices. In fixed mode it consumes position, normal, diffuse color and TEX0. Programmable draws can read all 16 input attributes. Array accesses must fit the bound region. Partial inline data persists across PUT boundaries. Triangle lists, strips, fans, quads, quad strips, convex polygons and square points expand to triangles. Points keep their supplied UV. Automatic point sprite coordinates are pending. The [scalar rasterizer](../crates/vektor-nv2a/src/raster.rs) samples pixel centers using four subpixel bits and the top-left rule. It intersects edge inequalities once per row. Signed color gradients retain their integer remainders, preserving the result of per-pixel barycentric division. Untextured color spans without depth testing borrow a single physical slice and invalidate all pages in that slice before writing. Linear 32-bit color and Z24S8 buffers live in physical RAM. Check surface bounds and DMA ranges before writing. Color and depth stores update page generations through the memory owner.
- [Pixel operations](../crates/vektor-nv2a/src/pixel.rs) test the shaded alpha byte before any Z24S8 side effects. Compare masked stencil reference against stored stencil, then apply the fail, depth-fail or pass operation. CONTROL0 bit 0 gates masked stencil writes independently of depth writes. When no alpha test is active, defer shading until visibility is known. Color updates support all 16 logic ops or additive, subtractive, reverse subtractive, minimum and maximum blending with constant and saturate factors. Apply channel masks last. Signed blend equations and floating depth are pending. Draws using these extended operations present the scalar result through the Vulkan transfer path.
- [Fixed transformation and lighting](../crates/vektor-nv2a/src/vertex/fixed.rs) accepts composite rows or separate projection and model-view matrices. Fold viewport scale and offset into the first three rows using homogeneous W. Four DP4 operations and three MOVs implement this transform in the existing interpreter and SPIR-V writer. The derived uniforms use separate storage so guest program constants survive mode switches. Before transforming each vertex, the CPU computes diffuse color with up to eight directional or local lights, distance attenuation, range, scene ambient, material emission and optional normal normalization. Linear normals use the supplied inverse model-view rows. The lit color feeds v3 on both paths. Without matrices or lighting, preserve the direct screen-coordinate path. Specular terms, spotlights, two-sided lighting, skinning, texgen and hardware comparison of matrix and lighting conventions are pending.
- [Vertex execution](../crates/vektor-nv2a/src/vertex.rs) accepts 136 four-word instructions and 192 float4 constants. Program and constant uploads have separate word cursors. The first programmable vertex after a code or start change decodes through FINAL. The MAC and ILU pipes read the same old register file, including the position alias R12. Masked writes merge afterward. Constant changes affect execution without a redecode. The scalar backend uses the guest-supplied screen transformation, oPos, oD0 and oT0. Reject invalid indices, incomplete position, missing termination and state-program writes. Charge each instruction to the frame work limit. Transcendental estimates, clipping and undefined instruction combinations need hardware comparison.
- [Homogeneous clipping](../crates/vektor-nv2a/src/clip.rs) retains position and texture coordinates before perspective division. A transformed triangle crossing the eye, the Z24 depth interval or the raster guard band passes through seven planes. Bound each polygon to ten vertices, interpolate diffuse and texture values at intersections and triangulate before the four-bit subpixel conversion. Ordinary in-range triangles use the existing integer rasterizer with a scissor. Vulkan receives the original vertices and clips after executing the vertex program. A Prism variant places the near plane through the crystal for the [RetroArch pixel comparison](../crates/vektor-libretro/tests/vulkan.rs). User clip planes and exact hardware guard-band behavior remain open.
- [Texture stage zero](../crates/vektor-nv2a/src/texture.rs) supports a single 2D level and positive projective coordinates. Fetch through the selected DMA context, decode rectangular Morton layouts, linear pitched rows, DXT1/3/5, palettized P8 and paired YUY2/UYVY. Sample with point or bilinear filtering and repeat, mirrored repeat or clamp-to-edge. The reference renderer snapshots the source at draw time, after prior CPU and GPU writes. A render target may overlap that snapshot. Writes become visible to the next draw. Texture decoding shares the per-frame raster work limit.
- The [register combiner](../crates/vektor-nv2a/src/fragment.rs) evaluates up to eight general stages and the final ABCD/EFG equation. RGB and alpha read the old register file in parallel before merging output masks. The [scalar and Vulkan operations](../crates/vektor-nv2a/src/fragment/operations.rs) share validation, eight signed and unsigned mappings, dot products, alpha mux selection, bias, scale, blue-to-alpha routing and final `A*B+(1-A)*C+D`. Constants can be shared or vary by stage. Color arithmetic uses normalized floats, with quantization for mux decisions and the final framebuffer. A [symbolic evaluator](../crates/vektor-nv2a/src/fragment/simplify.rs) follows the same register writes once per draw. If the result is a direct input or an unsigned diffuse × texture product, use byte arithmetic with a single final rounding. Keep the general evaluator for all other expressions. Validate intermediate precision against hardware. Fog, secondary vertex color, mipmapping, cube maps and additional texture units remain open.
- [Orbit](../homebrew/orbit/README.md) generates object-space coordinates and lighting on the emulated Pentium III. Its ten-instruction vertex program projects the planet and rings. All 40 words from its Rust encoder matched NXDK vp20compiler at revision `112f0f4` on the equivalent VP1.0 source. Its pushbuffers exercise inline attributes, strips, fans, points, texture filtering, general and final combiners, depth, transparency and polling for PCRTC vertical blank. The regression runs Rust and NXDK packages of the same guest.
- [Prism](../crates/vektor-core/src/prism.rs) submits 3,164 words and 318 triangles per frame. The standalone XBE contains IA-32 setup code and 180 precomputed submissions. The reference loop returns to the first frame on frame 181. This fixture checks command processing, coverage and depth. The Vulkan adapter also replays this scene.

### Vulkan shader interface

The [SPIR-V writer](../crates/vektor-nv2a/src/spirv.rs) emits Vulkan 1.0 modules with Shader capability only. It does not generate CPU instructions. [Vertex lowering](../crates/vektor-nv2a/src/vertex/emit.rs) keeps each temporary in SSA form. Reading both pipes precedes masked output merge. Numeric literals, selector indices, operations and entry points come from the checked decoder. Clamp relative constant indices before uniform reads. The scalar reference reports an out-of-bounds relative read as a fault. Arithmetic accuracy for special values and transcendental functions remains device-dependent.

| Resource | Layout |
|---|---|
| Vertex inputs | Float4 at each referenced NV097 attribute location, 0 through 15 |
| Set 0 binding 0 | 192 std140 vector constants then `[2/width, 2/height, 1/maxDepth, 1]` for a positive-height viewport |
| Vertex to fragment | Location 0 diffuse RGBA, location 1 homogeneous TEX0 |
| Set 0 binding 1 | 18 std140 RGBA vectors for the final factors and two per general stage |
| Set 0 binding 2 | Combined image sampler when TEX0 is referenced. Use normalized coordinates. |
| Color output | Location 0 RGBA with the final RGB equation and G alpha |

[Validation](../crates/vektor-nv2a/tests/shaders.rs) checks deterministic output, stage and capability. With Khronos SPIRV-Tools and SPIRV-Cross on PATH run `cargo test -p vektor-nv2a --test shaders -- --include-ignored` to validate Orbit, the fixed matrix transform, 112 MAC/ILU combinations, four final combiners and three general-stage shaders. Linux CI also translates all 121 modules to Metal Shading Language 2.1 for macOS and iOS using SPIRV-Cross as an independent test tool. The macOS job requests the Metal toolchain when missing. On a Mac with both SDKs and the Metal toolchain installed, set `VEKTOR_COMPILE_METAL=1` to compile each translation with `xcrun`. Neither translation nor compilation establishes driver output. The default renderer still executes the scalar reference.

### Persistent shader modules

Enable `vektor_shader_cache` or pass `--shader-cache DIR`. The [cache](../crates/vektor-nv2a/src/cache.rs) records translated modules from submitted draw calls under `vektor/spirv-v1` in the selected host root, outside every guest mount. Vertex keys contain the program words through FINAL. A zero-length key selects the screen-space program. A fragment key contains two final words, one control word and four words per active stage. The v2 module header invalidates older translations. Uniforms and sampler objects stay dynamic. The complete key is stored in the record. A slot collision causes a miss. A version header and FNV checksum detect accidental damage. Use trusted local cache directories only.

The in-memory table keeps 64 modules. Up to 32 misses per frame trigger disk lookup or translation. A deferred request leaves scalar rendering unchanged. The 256 disk slots each hold up to 256 KiB. Writes use unique temporary files followed by rename. Restoring a state retains host configuration and modules. No path, module or usage counters enter guest checkpoints. The [device pipeline cache](vulkan.md#native-pipeline-cache) separately validates Vulkan driver and hardware identity before loading a bounded native blob.

### Stage 2 · remaining pipeline work

1. **PFIFO.** Model DMA object base, limit, GET, PUT, channel, subroutine return, error status and CACHE1 occupancy. Snapshot PUT at a service boundary. Validate alignment and bounds before reading a little-endian word from physical RAM. Set a per-service word budget, charge GPU cycles and retain partial packets across slices. Jump/call targets are DMA offsets. Reject recursion without an available return slot. Detect nonprogressing chains and publish the error with channel and GET. Never execute an unbounded host loop.
2. **Packet decoder.** The working `PfifoCommandProcessor::word` accepts incrementing and non-incrementing method packets. Decode bits 2–12 as the aligned method offset, 13–15 as subchannel, 18–28 as count and bit 30 as non-incrementing. A payload that resembles a header remains data. The DMA walker handles control packets before this decoder. Add RAMFC context switching and channel arbitration.
3. **PGRAPH.** Method zero binds an object. Dispatch by class and method to Kelvin 3D, ContextSurfaces2D, Blit and Mem2Mem. Track DMA contexts, color/zeta offsets, pitch, format, clips, depth/stencil, culling, alpha/blend, fog, texture stages, constants, lighting, vertex arrays, inline vertices and program RAM. Make dirty masks independent for vertex fetch, dynamic state, surfaces, shaders and immutable pipelines. Snapshot at draw boundaries. Preserve clears, fences, semaphore writes and overlapped copies in submission order.
4. **Primitives.** The tested quad helper maps `[a,b,c,d]` to `[a,b,c,a,c,d]`. Fans emit `[v0,vi,vi+1]`. Expand sprites into four corners using vertex pulling and per-instance size, then issue two triangles. Correct viewport origin, winding, provoking vertex and flat shading before backend submission. Large expansions may use compute. Geometry shader stages and geometry feature requirements are excluded on every platform.
5. **Shaders.** Extend vertex output routing, user clip planes, state-program handling and hardware conformance. Extend fixed-function lowering to specular lighting and texgen. Model texture shader dependencies and check register combiner saturation against NV2A. Extend SPIR-V to the remaining stages and implement MSL for a Metal bridge. A WGSL emitter can share the validation IR. Compare each stage with a scalar Rust reference.
6. **Surfaces.** Key resources by guest byte ranges, format, pitch, dimensions, mip, palette and page versions. For Morton textures interleave only coordinate bits present at each dimension. Decode DXT1/3/5 blocks at clipped edges, P8 with palette generations, paired YUY2 and A8R8G8B8. Track CPU-dirty, GPU-dirty and synchronized subresources. Before overlapping CPU reads, wait for the owning fence and read back dirty tiles into the arena. Before CPU writes, preserve untouched bytes and invalidate affected views. Resolve render-to-texture hazards before sampling. Avoid whole-RAM uploads.
7. **Backend.** The Vulkan adapter negotiates `RETRO_ENVIRONMENT_SET_HW_RENDER` and queries interface v5 on context reset. A graphics pass replays eligible frames with captured vertex inputs, translated shader pairs, uniforms and a sampled image. Use frontend-owned device, queue, synchronization and image lifetime rules. Submit with appropriate layout transitions, hand off the image, then use the hardware frame sentinel. On Apple use Vulkan portability through MoltenVK where the frontend provides Vulkan. Direct Metal requires an explicit compatible frontend bridge. Do not assume a standard Libretro Metal interface. Context destruction drops all device objects after pending work is safe. Retain software scanout for 2D when negotiation fails and report unsupported 3D explicitly.

The compiled abstraction is deliberately small. PGRAPH will emit validated draws with owned snapshot lifetimes. A backend that queues work copies borrowed slices before returning.

```rust
pub trait RendererBackend {
    fn submit(&mut self, draw: Draw<'_>) -> GuestResult<()>;
    fn flush(&mut self, memory: &mut XboxMemory) -> GuestResult<()>;
    fn context_lost(&mut self);
}
```

Persistent pipeline keys include normalized instructions, combiner state, vertex layout, RT/depth formats, feature flags, translator version, backend, device identity and driver cache UUID. Exclude runtime constants. Validate full keys, lengths and version before reuse. Write bounded temporary files and atomically replace entries. An invalid cache is disposable. A missing pipeline can stall host presentation or use a verified equivalent path. Never skip a guest draw because compilation is late.

## 8. MCPX audio and XID

**Current audio.** The [mixer](../crates/vektor-apu/src/lib.rs) accepts mono and stereo unsigned PCM8, little-endian signed PCM16 and [Xbox ADPCM](../crates/vektor-apu/src/adpcm.rs). A voice owns decoded interleaved samples, a phase in units of 1/48,000 input samples, a source rate, two Q1.15 gains and an optional half-open frame loop. Increment phase by source Hz per output sample. Interpolate the last loop sample toward the first. Wrap the phase with the fractional remainder intact, accumulate into wide integers and saturate once after mixing. Each frame yields 800 stereo pairs. A core test queues a voice directly. The [voice processor](../crates/vektor-apu/src/voice.rs) separately decodes guest-owned buffers. Software using the AC’97 bus master directly can already produce sound.

**Guest PCM transport.** The [ACI](../crates/vektor-apu/src/aci.rs) uses 32 circular buffer descriptors in physical RAM. Each holds a sample address, a length in 16-bit words, interrupt-on-completion and underrun policy. Validate the stereo pair count and physical range before consuming the first sample. The 8-bit current and last-valid indices, 16-bit status and remaining-sample fields and 8-bit command register have independent write semantics. Report completion, last-valid and invalid DMA through latched flags and a pollable interrupt source. The scheduler services 25 quanta of 32 stereo pairs per video frame, including during thread sleeps. A short Libretro batch write preserves unsent pairs up to three batches. The guest clock is independent of frontend drain rate. The completion signal drives IRQ6. Codec configuration and S/PDIF are pending.

The [audio diagnostic](../crates/vektor-core/tests/audio.rs) exercises guest byte, word and dword register access, a descriptor list crossing a frame boundary, interrupt acknowledgment and silence after exhaustion. `--expect-audio` hashes the concatenated little-endian audio bytes before frontend buffering.

For format 0x0069 each block has a four-byte predictor/index header per channel followed by eight groups of four bytes per channel. Decode low nibble first. Clamp the predictor to signed 16-bit and the step index to 0–88. The explicit frame count distinguishes a 64-frame voice (predictor plus 63 deltas) from inspecting all 65 decoded values of an IMA block. A new block reloads both channel headers. Reject partial blocks and invalid indices. Validate the exact hardware endpoint convention against recorded MCPX output before claiming hardware accuracy.

**MCPX buffer voices.** MMIO at `0xfe800000` accepts SECTL, VPVADDR, VPSGEADDR and the three list heads. For this subset any nonzero SECTL starts service. Follow at most 256 distinct 128-byte records per quantum. Read flags, format, address, loop, current and inclusive end positions, current envelope level and signed Q4.12 pitch. Reject invalid page pointers, duplicate or cyclic links, streams and multipass. Read PCM8, PCM16, 32-bit containers (high 24 bits) and stereo or mono Xbox ADPCM through an eight-byte scatter entry per 4 KiB page. The current block cache is local to the voice and quantum. Accumulate the first two sends into 32 signed 24-bit bins with 64-bit intermediates, treating the two attenuation values as 1/64 dB units. Return dirty-page-tracked cursor and active-bit updates, expose the GP mix buffer at `0xfe835000` and send bins 0 and 1 to stereo. This HLE shortcut bypasses the DSP and AC’97 DMA chain. The [guest fixture](../crates/vektor-core/src/probe.rs) exercises looping, pausing and scatter reads. The specific gain, routing, container and endpoint conventions still need hardware measurements.

**Remaining Stage 1.** Implement the front-end method queue, stream segments, remaining sends and envelope progression. Validate sample ranges and enqueue changes at a specific emulated sample index. Stream blocks from unified RAM and invalidate decoded spans after a guest write. Verify loop restarts against hardware vectors. Downmix hardware mix bins, apply listener-relative attenuation, panning and Doppler pitch, then resample into the same accumulator. Guest DMA completion interrupts follow consumed samples, independently of audio callback backpressure. Use a bounded output queue for short frontend writes.

**Experimental Stage 2.** The [DSP56300 interpreter](../crates/vektor-apu/src/dsp.rs) reads guest-uploaded 24-bit program words. GP and EP have separate X, Y and P memory, R and N address registers, X0/X1/Y0/Y1 data registers, two signed 56-bit accumulators, a 16-entry subroutine stack and up to eight nested hardware loops. The GP sees 32×32 mix samples starting at X:$1400. Reset bits 0 and 1 must both be set to execute. Run each enabled processor once per 32-sample quantum, bounding execution to 106,667 instructions. WAIT yields until the next quantum. STOP holds until reset. This wake policy approximates the frame interrupt. One instruction per budget unit is a work limit, not cycle timing.

Supported operations include short and full immediates, register transfers, selected X/Y moves, linear pre/post address updates, ALU shifts, compare, addition, subtraction, multiply, accumulate, convergent rounding, DO, REP, short absolute jumps, four conditional forms and subroutines. Parallel moves read source registers before the ALU writes its result. Unknown encodings and unmapped addresses fault. The [nine-word GP test](../crates/vektor-core/src/probe.rs) shifts 64 mix samples right once before stereo output. Full status bits, modulo addressing, simultaneous X/Y moves, peripheral interrupt delivery and encoded output are pending. No proprietary code or effects image is distributed.

**[DSP DMA](../crates/vektor-apu/src/dsp/dma.rs).** MOVEP and bit-test jumps access the X memory peripherals. DMA operates synchronously on start or unfreeze. Follow seven-word command blocks in X RAM, stopping at link bit 14. Latch bit 7 at X:$FFFFC5 until cleared. A quantum allows both processors a combined 256 commands and 65,536 samples. Use aligned little-endian words through separate FIFO and scratch scatter tables with 8-byte entries and 4 KiB pages. Formats include biased 8-bit PCM, 16-bit PCM, both 24-bit alignments and split 32-bit words. Support strided or interleaved transfers, scratch offset writeback, circular scratch and six FIFO cursors per processor. Treat circular scratch offsets as relative to the base. Exact alignment, register reset, run-bit lifetime and DMA timing need hardware checks.

The [DMA guest](../crates/vektor-core/src/probe.rs) copies two front bins to GP scratch. The EP reads the pending writes in the same quantum, halves the samples and interleaves them into FIFO 0. Commit the shared write set through the RAM dirty tracker before the AC’97 bus master reads its next 32 frames. A quantum writing PCM FIFO 0 suppresses the direct bin mix. A [boot test](../crates/vektor-core/tests/boot.rs) compares all 3,200 samples across two frames, checks the RAM ring and completion interrupt, and replays the second frame after restoring mid-transfer.

**Input.** Poll once per frame, snapshot four ports and [pack XID reports](../crates/vektor-common/src/lib.rs). The monitor shows port 1. Each 20-byte report starts with type zero and length 20. Bytes 2–3 hold digital controls, 4–11 hold pressures, 12–19 hold signed little-endian axes. Saturating inversion maps RetroPad down-positive Y to Xbox up-positive Y.

| RetroPad | XID |
|---|---|
| Up, Down, Left, Right, Start, Select, L3, R3 | Digital bits 0–7, Select maps to Back |
| A, B, X, Y | Corresponding pressure bytes, 0 or 255 |
| L1, R1 | Black, White |
| L2, R2 | Analog trigger pressure, digital full-scale fallback |
| Left and right analog pairs | LX, LY, RX, RY |

**Guest USB0.** [OHCI](../crates/vektor-core/src/ohci/mod.rs) runs on a 1 ms guest clock. The scheduler splits sleeping and running slices at the next active USB frame deadline. Root port reset takes ten USB frames. USB ports 3, 4, 1 and 2 correspond to front ports 1–4. `XboxHardwareInfo` bit 0 is clear for a directly wired root hub. The controller walks control and periodic lists in physical RAM. Each list has a bounded descriptor budget. Transfer buffers can straddle two noncontiguous pages. Invalid DMA sets UE and suspends the controller. A failed endpoint request sets the condition code and halts its endpoint. Completed descriptors form a reverse done list that honors interrupt delay and write-one-to-clear status.

**Gamepad.** Endpoint zero implements enumeration, XID descriptors, capability queries and report transfers. Interrupt endpoint 2 returns a pending NAK on unchanged input. Output reports control both motors through the Libretro rumble interface. Disconnect, reset, unload and guest failure stop vibration. A [guest-driven test](../crates/vektor-core/tests/usb.rs) configures the controller via IA-32 MMIO and validates split input DMA, report changes and output amplitudes. The controller drives IRQ1. Precise USB bandwidth arbitration, hubs, accessories, USB1, bulk and isochronous schedules remain open.

## 9. One frame at 60 Hz

The [machine](../crates/vektor-core/src/lib.rs) has four states. No-content load selects Monitor. XBE load selects Running. Firmware exit selects Halted and keeps scanout alive. Faulted preserves the first failing guest state. Reset returns to the original load mode. Unload removes the entire session.

| Order | Current behavior | Extension point |
|---|---|---|
| 1 | Check frontend variables, call input poll once, sample pads and freeze XID bytes. | Deliver scheduled input changes at the next USB polling boundary. |
| 2 | Advance fractional clocks with integer division. First frame budgets 12,216,666 CPU and 3,883,333 GPU ticks. Carry both remainders. | Add fixed-ratio timer, GP and EP clocks to the event queue. |
| 3 | Select the highest-priority ready thread. Cap a slice at 4,096 instructions and the next wake, active USB or audio deadline or video frame boundary. If idle, jump to the next event. | Bound slices by DMA visibility, interrupts, quantum and debugger stops too. |
| 4 | Execute cached blocks. Charge four synthetic cycles per instruction and up to 32 per kernel transition, bounded by the frame edge. Update tick memory, handle kernel effects and requeue runnable threads. | Calibrate costs per instruction class. At safe points deliver eligible ISR, DPC and APC work, then preempt or resume. |
| 5 | Service pending DMA between blocks and at the frame edge, advance remaining time, latch PCRTC vblank and update its interrupt line. | Add asynchronous submissions and resolve scanout dependencies. Flush earlier on GET polling, semaphores and resource hazards. Queue vblank ISR for the next eligible CPU boundary. |
| 6 | Produce 800 stereo frames and copy validated framebuffer rows or draw the monitor. | Move voice/DSP work to sub-frame deadlines and sample the latched display surface. |
| 7 | Deliver audio, then one frame at 2,560 bytes per row. Increment the machine frame count on a successful step. | Hardware presentation uses the negotiated image and frontend fences. |

The timing model is deterministic and approximate. A three-frame CPU sequence is 12,216,666, 12,216,667, 12,216,667. At 60 calls it totals 733,000,000 cycles and 48,000 audio pairs. Guest time has no dependency on wall clock, host callback duration or battery state. Recording the same input and settings must reproduce guest-visible results. Future event ties use `(deadline, device priority, insertion sequence)`. Never use hash iteration order to arbitrate simultaneous events.

## 10. Five performance risks on ARM64

A 60 Hz host frame allows 16.67 ms. At four modeled ticks per operation the current upper bound is roughly 3.05 million operations per busy frame. A hypothetical 3 GHz host core has only about 16 host cycles per operation before GPU submission, memory and audio. This is a sizing estimate. The probe halts early and cannot establish real-time game performance.

| Rank | Risk | Measure | Mitigation and correctness gate |
|---|---|---|---|
| 1 | Variable-length decode, branch dispatch and address generation | Decodes per thousand retired instructions, cache conflicts, operations per block, branch misses | Keep fixed-width ops, predecode ModR/M and SIB, separate cold paths. Evaluate two-way indexing and guarded successor links. Compare with single-step traces under alias stores and remaps. |
| 2 | EFLAGS and frequent status dependencies | Materializations per thousand operations, partial-flag chains, branch cost | Track pending operands, compute the requested flag subset, fuse CMP/Jcc only when later flag reads still work. Differential-test carry and overflow around width boundaries. |
| 3 | x87 stack, precision conversions and MMX aliasing | Time in FP helpers, extended operations, slow-path counts, rounding divergences | Preserve tagged canonical registers. Inline common normalized cases. Offer fast f64 explicitly. Validate exact and fast modes separately with exception-sensitive vectors. |
| 4 | Unified-RAM hazards, texture unswizzle and render-to-texture copies | Bytes uploaded/read back, dirty tiles, fence wait p95, repeated conversions | Track generations and overlaps. Reuse decoded tiles, batch texture conversions, wait only for conflicting ranges. Verify byte-exact CPU reads after GPU writes and partial updates. |
| 5 | Shader translation and pipeline creation on mobile drivers | Unique keys per scene, cold compile p95/p99, persistent hits, longest frame | Normalize immutable state, cache validated IR and device pipelines, prewarm previous keys, compile independent jobs asynchronously. Maintain draw order and image equivalence with cold cache. |

The native `ubuntu-24.04-arm` job runs the CPU tests and verifies video hashes for full Prism and Orbit rotations. Use `--profile-csv PATH` to reproduce frame counters. The interpreter column covers CPU runs including memory access, the kernel column covers ordinal dispatch, GPU covers PFIFO service including scalar rendering, and scanout includes vblank. Wall time also includes scheduling, audio, USB and instrumentation overhead. Timing state is external to checkpoints. Treat shared-runner results as diagnostics.

[Linux ARM64 run at fa129df](https://github.com/koundinyalanka1/vektor/actions/runs/52047792187/job/160931416793) used a Neoverse N2 with the integer x87 backend. Prism ran 181 frames with a 7.615 ms median, 7.778 ms p95 and no misses. Orbit ran 257 with a 40.205 ms median, 40.795 ms p95 and 257 misses. Average interpreter and software NV2A service times for Orbit were 9.610 and 30.486 ms respectively. All four shader modules were reused on the next 17-frame run. These values describe the headless runner on one host.

On the same runner class, the median for Orbit fell from [28.924 ms at ad13f26](https://github.com/koundinyalanka1/vektor/actions/runs/52054331532/job/160952469241) to [21.473 ms at 77e9c13](https://github.com/koundinyalanka1/vektor/actions/runs/52054653166/job/160953499665) after simplifying combiner products. Mean software GPU time fell from 19.039 to 11.520 ms. All 257 Orbit frames still exceeded 16.67 ms. Prism ran at a 5.610 ms median with no misses. The runs used separate machines. A local Linux x86-64 comparison of 315,801,600 raw Orbit frame bytes was identical between those revisions.

Measure release builds on physical ARM64 devices, including sustained runs after thermal stabilization. Record model, OS, graphics driver, scale, FPU mode, cold/warm cache and guest revision. Separate CPU, host submit, fence wait and presentation time. Report median, p95, p99, missed deadlines and peak resident memory. Optimize the largest measured cost without changing the deterministic reference result.

## 11. Milestones and exit criteria

| Milestone | Scope and acceptance gate | Current evidence |
|---|---|---|
| M0 | Ten-crate build, both library forms, headless execution, RetroArch no-content monitor at 640×480 with input and audio callbacks. | Linux RetroArch smoke and Rust lifecycle tests pass. Device runs on other operating systems remain open. |
| M1 | 64/128 MiB bus, XBE and XISO, ordinal linker, decoded integer blocks. Require matching loose, directory and disc boot fingerprints, precise unsupported-op errors and page invalidation. | Both the probe and compiler-generated Dusk run. Demand-loaded executable sections and shared-page invalidation have guest tests. |
| M2 | Create and switch guest threads, TLS, Mm/Nt/Av, VFS and vblank. Boot a pinned 2D NXDK sample from both sources, read an asset and persist a save through reload. | Dusk passes both boot paths and persists a visit counter. It uses direct kernel imports. Stock NXDK runtime startup, TLS callbacks and guest vblank ISRs are unverified or pending. |
| M3 | Protected-mode instruction matrix including x87/MMX/SSE1, guarded block chaining, XID and HLE PCM/ADPCM. Verify hardware vectors, controller traces and 48 kHz output. | Guest page walks, descriptor tables, interrupt stack switching, 16-bit and 32-bit guest tasks, virtual-8086 execution and trap gates, width-aware flags, guarded block chaining, x87/MMX/SSE1 subsets, USB0 control and periodic transfers, XID input, dual rumble, guest AC’97 output and MCPX PCM/ADPCM buffer voices available. |
| M4 | PFIFO DMA, PGRAPH, vertex/combiner translation, textures and hardware presentation on Vulkan and Apple portability. Require a 3D NXDK reference scene with depth, blending, textures and primitive expansion. | Orbit and Prism run on the scalar renderer, including programmable vertex projection and register combiners in Orbit. Orbit passes with Rust and NXDK packaging and with the independent NXDK runtime linked to its Rust object. A separate Prism fixture exercises fixed transformation and diffuse lighting. Validated Vulkan presentation, Prism draws and Orbit's guest vertex program and sampled texture on Linux Mesa. Broader pbkit startup, complete shaders and Apple device validation remain open. |
| M5 | Commercial bring-up readiness. Broader kernel behavior, coherent feedback, persistent pipelines, DSP interpreter, portable states and mobile profiling. | The scalar renderer snapshots feedback textures. SPIR-V modules and device-specific Vulkan pipeline data persist across sessions. The kernel has 182 callable ordinals including dispatcher waits, critical sections, queued DPCs and periodic timers. The CLI and Libretro restore versioned save states. The desktop workflow profiles Prism and resumes a checkpoint. A dedicated Linux ARM64 runner records per-frame counters. Original GP and EP programs transfer PCM through scratch, FIFO and AC’97. Broader kernel coverage, DSP firmware compatibility, title traces and sustained device performance are pending. |

## 12. Verification and debugging

The [workflow](../.github/workflows/ci.yml) builds and tests desktop targets, checks formatting and Clippy, exercises the synthetic guest in release mode and defines separate iOS and Android library jobs. A separate Linux job builds Dusk and Orbit twice with Rust 1.85.0, compares the generated discs and runs 180-frame Dusk and 257-frame Orbit regressions. Pinned NXDK packaging tools independently link and package each guest for the same checks. The [CLI](../crates/vektor-cli/src/main.rs) returns failure for invalid content, guest faults or an unexpected frame fingerprint.

**Current regression gates**

- [Dusk](../crates/vektor-core/tests/dusk.rs) checks cross-thread reads and event handoff, save persistence, active guest state and two frame fingerprints. Loose and disc paths must match at frame 180.

- Check both XOR mask pairs, malformed header pointers, truncated files, mixed-case XDVDFS lookup, a directory cycle and a bad second volume signature. Validate all eight output bands and the guest termination state in [boot tests](../crates/vektor-core/tests/boot.rs).
- Check unaligned cross-page transactions, protected writes, kernel aliases, code spanning a page, exact fault EIP, SIB addressing, rebound imports, lazy carry, scheduler ties, delay ordering, allocation and guest stack cleanup.
- Check incrementing and non-incrementing method packets, malformed headers, quad winding, vblank acknowledgement, audio clipping and interpolation, XID polarity and the Libretro load/run/reset/unload sequence. Verify the system RAM pointer survives reset.
- The final frame fingerprint is FNV-1a over each XRGB pixel's four little-endian bytes, including the cleared high byte. The trusted synthetic probe result is `9db0e3fddeebc725`. The fingerprint is a regression check. The pixel assertions provide the independent oracle.

**Planned independent validation**

| Domain | Method and failure artifact |
|---|---|
| IA-32 | Import licensed SingleStepTests cases for matching CPU generations. Translate input memory, registers and defined flag masks into a Rust fixture. Run exactly one instruction and compare touched bytes, registers, exception vector, error code and EIP. Supplement older-generation coverage with independently captured Pentium III vectors. Save the smallest failing state and opcode. |
| x87/MMX/SSE1 | Capture pre/post FXSAVE and guest memory on suitable hardware. Exercise all rounding modes, signed zero, denormals, infinities, NaNs, masked exceptions, MMX/EMMS transitions and alignment faults. Compare exact mode bitwise where defined. Record ULP deltas separately for optional fast mode. |
| Cache and bus | Run the same deterministic instruction traces in decode-every-step and cached modes. Mutate code through low and kernel aliases, DMA and dynamic section loads. Vary frame budgets across an instruction boundary. Compare architectural state at each retirement. |
| Loader and filesystem | Generate bounded malformed images and mutate extents, counts, offsets, TLS, import terminators and directory links. Test sparse multi-GB discs with a seekable fixture. Require an error without a panic, host path escape or partially published session. |
| Kernel | Run redistributable Xbox Kernel Test Suite cases for each implemented ordinal and compare to hardware traces. Check convention, return width, ESP, nonvolatile registers, NTSTATUS, out parameters and wake ordering. Publish a per-build ordinal coverage matrix with explicit gaps. |
| NV2A | Feed captured or synthetic streams in every packet split position. Compare GET advancement, subchannel binding, register deltas, DMA side effects and normalized draws. Use exact flat-color images and bounded per-channel errors for filtered output. Save the first divergent method, state and image. |
| Audio and input | Compare PCM impulse, ADPCM predictor, loop, saturation and resampling vectors. Replay time-stamped pad states and assert interrupt reports, rumble output and disconnect behavior. |
| Homebrew | Pin an independently built, redistributable NXDK guest and its expected hardware frame. Record source revision, build recipe, license and content digest. Run loose and XISO forms with fixed settings via `vektor PATH --frames 180 --expect-video HEX` under a host timeout. Require progress markers, nonblank pixels and matching memory/audio traces. Save logs and frame captures on failure. The synthetic probe cannot satisfy this gate. |
| Platform | On Linux, Windows, Apple Silicon, iOS and Android ARM64, run a real frontend lifecycle, verify symbol availability, no runtime executable mappings by the core, reset and context loss, and clean unload. Cross-target checking alone provides no runtime result. |

For deterministic debugging, `--trace-kernel` currently emits the last 256 kernel calls per frame with cycle, thread, ordinal, result and EAX when available. Extend the CLI with a fixed-size ring of `(cycle, thread, EIP, opcode, writes, ordinal, effect)` records and a machine-state checksum at frame boundaries. Dump the ring on first failure. Include initial clock epoch, content identity, configuration, input history and build ID. Retain frame numbers in CI and bisect against the first divergent checkpoint.

## Public interface references

Clean-room work uses public format descriptions, hardware observations and ABI specifications. Keep vendor source, SDK code, emulator implementations, retail binaries, ROMs, keys and proprietary test assets out of the tree.

- Public hardware register descriptions for [PFIFO](https://github.com/envytools/envytools/blob/master/rnndb/fifo/nv4_pfifo.xml), [NV20 3D](https://github.com/envytools/envytools/blob/master/rnndb/graph/nv20_3d.xml) and [NV097 methods](https://github.com/XboxDev/nxdk/blob/112f0f4a52076a6db1f8f67c6ca7b118cc9341e9/lib/pbkit/nv_regs.h).
- [PE/COFF format](https://learn.microsoft.com/windows/win32/debug/pe-format), [XboxDevWiki XBE format](https://xboxdevwiki.net/Xbe), [XDVDFS](https://xboxdevwiki.net/XDVDFS), [kernel ordinals](https://xboxdevwiki.net/Kernel), [NV2A](https://xboxdevwiki.net/NV2A).
- [Libretro API header](https://github.com/libretro/libretro-common/blob/master/include/libretro.h) and [Vulkan integration interface](https://github.com/libretro/RetroArch/blob/master/libretro-common/include/libretro_vulkan.h).
- [USB0 wiring and root hub](https://xboxdevwiki.net/USB), [XID control and interrupt captures](https://xboxdevwiki.net/Xbox_Input_Devices), OpenHCI release 1.0a sections 4–7.
- [Xbox ACI registers](https://xboxdevwiki.net/ACI), [APU architecture](https://xboxdevwiki.net/APU) and AMD-768 data sheet 24467, AC’97 bus master registers.
- [DSP56300 Family Manual, rev. 5](https://www.nxp.com/docs/en/reference-manual/DSP56300FM.pdf), chapters 12 and 13 for register selection, opcodes and parallel moves.
- [XboxDev APU hardware register tables](https://github.com/XboxDev/xboxpy/blob/51ee241f71b2ad708e0f0c5519d5bea538867aaa/xboxpy/apu_regs.py), [voice processor and mixer](https://xboxdevwiki.net/APU) and [DSP memory map](https://xboxdevwiki.net/DSP).
- [Xbox ADPCM block format](https://xboxdevwiki.net/Xbox_ADPCM) and [IMA ADPCM step tables](https://wiki.multimedia.cx/index.php/IMA_ADPCM).
- [Intel architecture manuals](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html), [SingleStepTests](https://github.com/SingleStepTests), [NXDK](https://github.com/XboxDev/nxdk).
