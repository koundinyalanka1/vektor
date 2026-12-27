//! Dusk. A standalone 32-bit Xbox guest. No Vektor headers or host helpers.
#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]
use core::ffi::c_void;
use core::ptr::{null, null_mut, read_volatile, write_volatile};
type P = *mut c_void;
type Handle = u32;
#[repr(C)]
struct Name {
    len: u16,
    max: u16,
    buf: *const u8,
}
#[repr(C)]
struct Attributes {
    root: Handle,
    name: *const Name,
    flags: u32,
}
#[repr(C)]
#[derive(Default)]
struct Io {
    status: u32,
    count: u32,
}

// This code runs inside the guest. These are stdcall imports in the XBE.
unsafe extern "stdcall" {
    fn MmAllocateContiguousMemory(bytes: u32) -> *mut u32;
    fn MmGetPhysicalAddress(ptr: *const u32) -> u32;
    fn AvSetDisplayMode(regs: u32, step: u32, mode: u32, format: u32, pitch: u32, pa: u32) -> u32;
    fn HalReturnToFirmware(action: u32) -> !;
    fn KeDelayExecutionThread(mode: u32, alertable: u32, delay: *const i64) -> u32;
    fn PsCreateSystemThreadEx(
        out: *mut Handle,
        ext: u32,
        stack: u32,
        tls: u32,
        id: *mut u32,
        start: extern "stdcall" fn(P),
        context: P,
        suspended: u32,
        debug: u32,
        system: P,
    ) -> u32;
    fn PsTerminateSystemThread(status: u32) -> !;
    fn NtCreateEvent(out: *mut Handle, attr: P, kind: u32, initial: u32) -> u32;
    fn NtSetEvent(event: Handle, prev: *mut u32) -> u32;
    fn NtWaitForSingleObject(h: Handle, alert: u32, timeout: *const i64) -> u32;
    fn NtOpenFile(
        out: *mut Handle,
        access: u32,
        attr: *const Attributes,
        io: *mut Io,
        share: u32,
        options: u32,
    ) -> u32;
    fn NtCreateFile(
        out: *mut Handle,
        access: u32,
        attr: *const Attributes,
        io: *mut Io,
        size: *const i64,
        flags: u32,
        share: u32,
        disposition: u32,
        options: u32,
    ) -> u32;
    fn NtReadFile(
        h: Handle,
        event: Handle,
        apc: P,
        context: P,
        io: *mut Io,
        buf: P,
        len: u32,
        pos: *const i64,
    ) -> u32;
    fn NtWriteFile(
        h: Handle,
        event: Handle,
        apc: P,
        context: P,
        io: *mut Io,
        buf: P,
        len: u32,
        pos: *const i64,
    ) -> u32;
    fn NtClose(h: Handle) -> u32;
}
#[panic_handler]
fn halt(_: &core::panic::PanicInfo) -> ! {
    stop()
}
fn stop() -> ! {
    unsafe { HalReturnToFirmware(2) }
}
fn checked(status: u32) {
    if status != 0 {
        stop()
    }
}

const BYTES: u32 = 640 * 480 * 4;
struct Task {
    event: Handle,
    pixels: *mut u32,
}

fn open(path: &[u8], save: bool) -> (Handle, u32) {
    let text = Name {
        len: path.len() as u16,
        max: path.len() as u16,
        buf: path.as_ptr(),
    };
    let attr = Attributes {
        root: 0,
        name: &text,
        flags: 0x40,
    };
    let mut io = Io::default();
    let mut handle = 0;
    // All counted strings live for the duration of the synchronous call.
    unsafe {
        if save {
            checked(NtCreateFile(
                &mut handle,
                0xc0100000,
                &attr,
                &mut io,
                null(),
                0,
                0,
                3,
                0x60,
            ));
        } else {
            checked(NtOpenFile(&mut handle, 0x80100000, &attr, &mut io, 1, 0x60));
        }
    }
    (handle, io.count)
}
extern "stdcall" fn load(arg: P) {
    // The parent keeps Task and the framebuffer alive until the event fires.
    unsafe {
        let task = &*(arg as *const Task);
        let (file, _) = open(br"\Device\CdRom0\ART\DUSK.RAW", false);
        let mut io = Io::default();
        checked(NtReadFile(
            file,
            0,
            null_mut(),
            null_mut(),
            &mut io,
            task.pixels.cast(),
            BYTES,
            null(),
        ));
        if io.count != BYTES {
            stop()
        }
        checked(NtClose(file));
        checked(NtSetEvent(task.event, null_mut()));
        PsTerminateSystemThread(0)
    }
}
fn record_visit() {
    let (file, created) = open(br"\??\U:\visits.dat", true);
    let mut io = Io::default();
    let mut visits = 0u32;
    let buf = (&raw mut visits).cast();
    unsafe {
        if created == 1 {
            checked(NtReadFile(
                file,
                0,
                null_mut(),
                null_mut(),
                &mut io,
                buf,
                4,
                &0,
            ));
            if io.count != 4 {
                stop()
            }
        }
        visits = visits.wrapping_add(1);
        checked(NtWriteFile(
            file,
            0,
            null_mut(),
            null_mut(),
            &mut io,
            (&raw mut visits).cast(),
            4,
            &0,
        ));
        checked(NtClose(file));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn launch() -> ! {
    // Xbox kernel entry. The display uses one physically contiguous XRGB surface.
    unsafe {
        let pixels = MmAllocateContiguousMemory(BYTES);
        if pixels.is_null() {
            stop()
        }
        let mut task = Task { event: 0, pixels };
        let mut thread = 0;
        checked(NtCreateEvent(&mut task.event, null_mut(), 1, 0));
        checked(PsCreateSystemThreadEx(
            &mut thread,
            0,
            65536,
            0,
            null_mut(),
            load,
            (&raw mut task).cast(),
            0,
            0,
            null_mut(),
        ));
        checked(NtWaitForSingleObject(task.event, 0, null()));
        checked(NtClose(task.event));
        checked(NtClose(thread));
        record_visit();
        let address = MmGetPhysicalAddress(pixels);
        let mut step = 0;
        loop {
            step = AvSetDisplayMode(0xfd000000, step, 0x00400101, 0x1e, 2560, address);
            if step == 0 {
                break;
            }
        }

        // Store the 60 x 64 rectangle behind the sailboat so it can be restored
        // before the water moves. No host drawing calls are involved.
        let saved = MmAllocateContiguousMemory(60 * 64 * 4);
        if saved.is_null() {
            stop()
        }
        let mut previous = 0usize;
        // Animate a bank of ripples. Each row stays inside the lake surface.
        let mut phase = 0usize;
        loop {
            if previous != 0 {
                for y in 0..64 {
                    for x in 0..60 {
                        write_volatile(
                            pixels.add(previous + y * 640 + x),
                            read_volatile(saved.add(y * 60 + x)),
                        );
                    }
                }
            }
            for row in 0..32 {
                let p = pixels.add((342 + row * 3) * 640 + 80);
                if phase.wrapping_add(row * 17) & 16 == 0 {
                    let first = read_volatile(p);
                    for x in 0..479 {
                        write_volatile(p.add(x), read_volatile(p.add(x + 1)))
                    }
                    write_volatile(p.add(479), first);
                } else {
                    let last = read_volatile(p.add(479));
                    for x in (1..480).rev() {
                        write_volatile(p.add(x), read_volatile(p.add(x - 1)))
                    }
                    write_volatile(p, last);
                }
            }
            let distance = (phase >> 1) & 511;
            let boat_x = if distance < 256 {
                392 - distance
            } else {
                distance - 120
            };
            let wave = (phase >> 3) & 7;
            let boat_y = 321 + if wave < 4 { wave } else { 7 - wave };
            previous = boat_y * 640 + boat_x;
            let deck = pixels.add(previous);
            for y in 0..64 {
                for x in 0..60 {
                    write_volatile(saved.add(y * 60 + x), read_volatile(deck.add(y * 640 + x)));
                }
            }
            for y in 0..43 {
                for x in 0..(y >> 1) {
                    write_volatile(deck.add((y + 5) * 640 + 27 - x), 0xffdc91);
                    if y > 8 && x < y / 2 - 4 {
                        write_volatile(deck.add((y + 5) * 640 + 32 + x), 0xd67569);
                    }
                }
                write_volatile(deck.add((y + 5) * 640 + 29), 0x271b39);
            }
            for y in 0..6 {
                for x in 0..(10 - y) {
                    write_volatile(deck.add((y + 2) * 640 + 29 + x), 0xef4656)
                }
            }
            for y in 0..8 {
                for x in y..(60 - y) {
                    write_volatile(deck.add((48 + y) * 640 + x), 0x18172f)
                }
            }
            for y in 0..3 {
                for x in 0..(34 - y * 6) {
                    write_volatile(deck.add((57 + 2 * y) * 640 + 12 + y * 4 + x), 0x46284e)
                }
            }
            // A signal light blinks at the top of the lighthouse.
            let light = if phase & 32 == 0 { 0xffffc1 } else { 0xe46555 };
            for dy in 0..3 {
                for dx in 0..6 {
                    write_volatile(pixels.add((201 + dy) * 640 + 129 + dx), light);
                }
            }
            phase = phase.wrapping_add(1);
            checked(KeDelayExecutionThread(0, 0, &-160000));
        }
    }
}
