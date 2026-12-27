//! Orbit, a freestanding Rust IA-32 graphics test for the Original Xbox.
//! No host callbacks, runtime library or precomputed command lists.
#![no_main]
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
mod program;
use core::ptr::{read_volatile, write_volatile};

unsafe extern "stdcall" {
    fn MmAllocateContiguousMemory(bytes: u32) -> *mut u32;
    fn MmGetPhysicalAddress(p: *const u32) -> u32;
    fn AvSetDisplayMode(regs: u32, step: u32, mode: u32, format: u32, pitch: u32, pa: u32) -> u32;
    fn HalReturnToFirmware(action: u32) -> !;
    fn KeDelayExecutionThread(mode: u32, alertable: u32, delay: *const i64) -> u32;
}
#[panic_handler]
fn halt(_: &core::panic::PanicInfo) -> ! {
    unsafe { HalReturnToFirmware(2) }
}
#[unsafe(no_mangle)]
pub static _fltused: i32 = 0;

// 256 angular steps. Bhaskara's approximation is exact on the axes and
// gives a small, periodic table without a math library in the executable.
const fn table() -> [f32; 256] {
    let mut out = [0.; 256];
    let mut i = 0;
    while i < 128 {
        let p = (i * (128 - i)) as f32;
        let value = (16. * p) / (81920. - 4. * p);
        out[i] = value;
        out[i + 128] = -value;
        i += 1;
    }
    out
}
const SINE: [f32; 256] = table();
fn sin(a: i32) -> f32 {
    SINE[(a & 255) as usize]
}
fn cos(a: i32) -> f32 {
    sin(a + 64)
}

// The CPU writes the pushbuffer through its kernel alias. Only DMA objects
// and texture/surface offsets contain physical addresses.
const BUFFER: u32 = 0x20000;
const SURFACE: u32 = 640 * 480 * 4;
struct List {
    ptr: *mut u32,
    len: u32,
}
impl List {
    fn word(&mut self, value: u32) {
        if self.len >= BUFFER {
            unsafe { HalReturnToFirmware(2) }
        }
        // SAFETY: launch allocates BUFFER bytes and the offset is word-aligned.
        unsafe { write_volatile(self.ptr.add((self.len >> 2) as usize), value) }
        self.len += 4;
    }
    fn set(&mut self, reg: u32, value: u32) {
        self.word((1 << 18) | reg);
        self.word(value)
    }
    fn begin(&mut self, mode: u32, vertices: u32, words: u32) {
        self.set(0x17fc, mode);
        self.word(0x40001818 | ((vertices * words) << 18));
    }
    fn end(&mut self) {
        self.set(0x17fc, 0);
    }
    fn vertex(&mut self, x: f32, y: f32, z: f32, argb: u32) {
        self.word(x.to_bits());
        self.word(y.to_bits());
        self.word(z.to_bits());
        self.word(argb)
    }
    fn glow(&mut self, x: f32, y: f32, rx: f32, ry: f32, color: u32) {
        self.begin(7, 34, 4);
        self.vertex(x, y, 0., color);
        for i in 0..=32 {
            self.vertex(
                x + cos(i * 8) * rx,
                y + sin(i * 8) * ry,
                0.,
                color & 0xffffff,
            );
        }
        self.end();
    }
    fn sky(&mut self, phase: i32) {
        self.begin(8, 4, 4);
        self.vertex(0., 0., 0., 0xff030822);
        self.vertex(640., 0., 0., 0xff210d48);
        self.vertex(640., 480., 0., 0xff0c133c);
        self.vertex(0., 480., 0., 0xff043659);
        self.end();
        self.set(0x304, 1);
        self.glow(464., 117., 393., 229., 0xa872309f);
        self.glow(220., 280., 334., 274., 0xb409accc);
        self.glow(300., 222., 180., 187., 0xcb82e3ff);
        for group in 0..3 {
            self.set(0x43c, 8 + group * 7);
            self.begin(1, 48, 4);
            for i in 0..48 {
                let id = i + group * 48;
                let x = (id * 197 + 13) % 640;
                let y = (id * id * 17 + id * 233 + 23) % 480;
                let k = 140 + (95. * sin(phase * 3 + id as i32 * 63)) as i32;
                self.vertex(x as f32, y as f32, 0., (k as u32) << 24 | 0xc1faff);
            }
            self.end();
        }
        self.set(0x304, 0);
    }
    fn projection(&mut self, tilt: f32) {
        self.set(0x1e9c, 0);
        // Eight program slots per incrementing NV097 upload window.
        for block in program::PROJECTION.chunks(8) {
            self.word(0xb00 | ((block.len() as u32 * 4) << 18));
            for op in block {
                for &word in op {
                    self.word(word);
                }
            }
        }
        self.set(0x1ea0, 0);
        self.set(0x1ea4, 96);
        self.word(0xb80 | (20 << 18));
        for row in [
            [0.94, tilt, 0., 0.],
            [-tilt, 0.94, 0., 0.],
            [0.91, -0.415, 0., 0.],
            [320., 235., 400., 1.],
            [0.415, 0.91, 16384., 0.],
        ] {
            for value in row {
                self.word(value.to_bits());
            }
        }
        self.set(0x1e94, 2);
    }
    fn planet(&mut self, phase: i32, texture: u32) {
        self.set(0x1b00, texture);
        self.set(0x1b04, 0x06710621); // normalized 128x64 swizzled A8R8G8B8
        self.set(0x1b08, 0x301);
        self.set(0x1b0c, 1 << 30);
        self.set(0x1b14, 0x02020000);
        self.set(0x1e70, 1);
        // Run independent RGB and alpha products in general stage zero.
        self.set(0xac0, 0x08040000); // T0.rgb * V0.rgb
        self.set(0x260, 0x14200000); // V0.a * 1
        self.set(0x1e40, 0xc0); // AB -> R0.rgb
        self.set(0xaa0, 0xc0); // AB -> R0.a
        self.set(0x1e60, 1);
        self.set(0x288, 12);
        self.set(0x28c, 0x00001c00);
        self.set(0x1784, 0x1822); // TEX0
        for row in 0..16 {
            self.begin(6, 66, 6);
            for col in 0..=32 {
                let a = col * 8;
                for j in 0..2 {
                    let b = (row + j) * 8 - 64;
                    let x = cos(a) * cos(b);
                    let z = sin(a) * cos(b);
                    let y = sin(b);
                    let light = ((0.47 - x * 0.33 - y * 0.56 - z * 0.39) * 255.) as i32;
                    let k = light.clamp(38, 255) as u32;
                    let color = 0xff000000 | (k << 16) | ((k * 3 / 4 + 63) << 8) | (k / 2 + 127);
                    self.vertex(x * 121., y * 121., z * 121., color);
                    self.word(((a + phase) as f32 * (1. / 256.)).to_bits());
                    self.word(((row + j) as f32 * (1. / 16.)).to_bits());
                }
            }
            self.end();
        }
        self.set(0x1784, 0);
        self.set(0x1e70, 0);
        self.set(0x1e60, 0);
        self.set(0x288, 4);
        self.set(0x28c, 0x1400);
    }
    fn ring(&mut self, r: f32, width: f32, color: u32) {
        self.begin(9, 130, 4);
        for n in 0..=64 {
            let x = cos(n * 4);
            let z = sin(n * 4);
            self.vertex(r * x, 0., r * z, color);
            self.vertex((r + width) * x, 0., (r + width) * z, color);
        }
        self.end();
    }
    fn moon(&mut self, angle: i32, r: f32, size: f32) {
        let x = 320. + r * cos(angle);
        let y = 235. + r * (0.6 * sin(angle) + 0.4 * cos(angle));
        let z = (400. + sin(angle) * r) * 16384.;
        self.begin(7, 34, 4);
        self.vertex(x - size * 0.38, y - size * 0.42, z, 0xfff0ffff);
        for i in 0..=32 {
            let a = i * 8;
            let k = (128. - 86. * (cos(a) + sin(a))) as u32;
            let color = 0xff000000 | ((k / 2 + 21) << 16) | ((k * 3 / 4 + 28) << 8) | (k / 2 + 117);
            self.vertex(x + size * cos(a), y + size * sin(a), z, color);
        }
        self.end();
    }
    fn rings(&mut self) {
        self.set(0x304, 1);
        self.set(0x35c, 0);
        self.ring(149., 28., 0x729badff);
        self.ring(175., 3., 0xbfffe9f5);
        self.ring(183., 12., 0xf8fff8c0);
        self.ring(195., 27., 0xe2ffae70);
        self.ring(223., 6., 0xd9f37181);
        self.ring(234., 16., 0xb89e73e3);
        self.ring(252., 2., 0xe6ffdeb0);
        self.ring(261., 2., 0x67ec90ff);
    }
}

const fn bands() -> [u32; 8192] {
    let mut pixels = [0; 8192];
    let mut i = 0;
    while i < 8192 {
        let mut x = 0;
        let mut y = 0;
        let mut bit = 0;
        while bit < 7 {
            x |= ((i >> (bit * 2)) & 1) << bit;
            y |= ((i >> (bit * 2 + 1)) & 1) << bit;
            bit += 1;
        }
        let dx = x as i32 - 82;
        let dy = y as i32 - 40;
        let vortex = dx * dx + dy * dy * 6;
        let row = y as i32
            + (SINE[(x * 6 + y * 3) & 255] * 1.8 + SINE[(x * 2 + y * 5) & 255] * 2.2) as i32;
        let index = (row & 31) as usize;
        let color = match index {
            0..=2 => 0xfff99a77,
            3 => 0xfffff3bd,
            4..=6 => 0xffef7b69,
            7..=10 => 0xfff8977d,
            11..=13 => 0xffffd391,
            14..=17 => 0xffffefbc,
            18 => 0xffffb379,
            19..=23 => 0xffe7617c,
            24..=25 => 0xffb84b84,
            26..=28 => 0xff8f5185,
            29 => 0xfff797a5,
            _ => 0xffffbc8b,
        };
        pixels[i] = if vortex < 60 {
            0xffc84667
        } else if vortex < 110 {
            0xffffac61
        } else if vortex < 170 {
            0xffffdd94
        } else {
            color
        };
        i += 1;
    }
    pixels
}
static SURFACE_MAP: [u32; 8192] = bands();

fn register(offset: u32, value: u32) {
    // SAFETY: all callers supply aligned register offsets in NV2A's aperture.
    unsafe { write_volatile((0xfd000000 + offset) as *mut u32, value) }
}
fn setup(buffer: u32) {
    register(0x700010, 0x97);
    register(0x700020, 0x3d);
    register(0x700024, 0x03ff_ffff);
    register(0x700028, 0);
    register(0x700100, 2);
    register(0x700104, BUFFER - 1);
    register(0x700108, buffer);
    register(0x701008, 1);
    register(0x70100c, 0x80010001);
    register(0x701010, 2);
    register(0x701014, 0x80010002);
    register(0x2210, 0x10);
    register(0x2504, 1);
    register(0x3204, 0x100);
    register(0x322c, 0x10);
    register(0x3250, 1);
    register(0x3200, 1);
}
#[unsafe(no_mangle)]
pub extern "C" fn launch() -> ! {
    // SAFETY: reserve one page-aligned, contiguous region for all DMA objects.
    // The framebuffer, depth surface, texture and command list do not overlap.
    unsafe {
        let memory = MmAllocateContiguousMemory(2 * SURFACE + BUFFER + 32768);
        if memory.is_null() {
            HalReturnToFirmware(2)
        }
        let base = MmGetPhysicalAddress(memory);
        let buffer = memory.add((2 * SURFACE / 4) as usize);
        let texture = buffer.add((BUFFER / 4) as usize);
        for (n, &color) in SURFACE_MAP.iter().enumerate() {
            write_volatile(texture.add(n), color);
        }
        let mut step = 0;
        loop {
            step = AvSetDisplayMode(0xfd000000, step, 0x00400101, 0x1e, 2560, base);
            if step == 0 {
                break;
            }
        }
        setup(base + 2 * SURFACE);
        let mut frame = 0;
        loop {
            let mut list = List {
                ptr: buffer,
                len: 0,
            };
            list.set(0, 1);
            list.set(0x184, 2);
            list.set(0x194, 2);
            list.set(0x198, 2);
            list.set(0x200, 640 << 16);
            list.set(0x204, 480 << 16);
            list.set(0x208, 0x128);
            list.set(0x20c, 0x0a000a00);
            list.set(0x210, base);
            list.set(0x214, base + SURFACE);
            list.set(0x1d98, 639 << 16);
            list.set(0x1d9c, 479 << 16);
            list.set(0x1d8c, 0xffffff00);
            list.set(0x1d94, 3);
            list.set(0x344, 0x302);
            list.set(0x348, 0x303);
            list.set(0x350, 0x8006);
            list.set(0x1760, 0x1032);
            list.set(0x176c, 0x1040);
            list.set(0x30c, 0);
            list.set(0x304, 0);
            list.sky(frame);
            list.set(0x30c, 1);
            list.set(0x354, 0x201);
            list.set(0x35c, 1);
            let tilt = 0.34 + 0.12 * sin(frame);
            list.projection(tilt);
            list.planet(frame, base + 2 * SURFACE + BUFFER);
            list.set(0x1e94, 0);
            list.moon(frame + 12, 223., 22.);
            list.moon(frame * 2 + 135, 202., 12.);
            list.set(0x1e94, 2);
            list.rings();
            list.set(0x1e94, 0);
            list.set(0x50, frame as u32);
            register(0x3220, 0);
            register(0x3244, 0);
            register(0x3240, 0);
            register(0x3220, 1);
            register(0x800040, list.len);
            while read_volatile(0xfd800044 as *const u32) != list.len {}
            frame = (frame + 1) & 255;
            // Wait for the next PCRTC vertical blank without burning a whole
            // guest timeslice. Acknowledge the previous blank before polling.
            register(0x600100, 1);
            while read_volatile(0xfd600100 as *const u32) & 1 == 0 {
                if KeDelayExecutionThread(0, 0, &-20000) != 0 {
                    HalReturnToFirmware(2)
                }
            }
        }
    }
}
