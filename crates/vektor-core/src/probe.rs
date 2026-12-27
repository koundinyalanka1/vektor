//! Original redistributable guest fixture, assembled directly into an XBE by Rust.
use vektor_common::{HEIGHT, WIDTH};
use vektor_nv2a::LIN_X8R8G8B8;

pub(crate) fn put(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
pub fn xbe() -> Vec<u8> {
    let mut file = vec![0; 0x2000];
    file[..4].copy_from_slice(b"XBEH");
    for (at, value) in [
        (0x104, 0x10000),
        (0x108, 0x1000),
        (0x10c, 0x2000),
        (0x110, 0x178),
        (0x118, 0x10200),
        (0x11c, 1),
        (0x120, 0x10400),
        (0x128, 0x11000 ^ 0xa8fc57ab),
        (0x130, 0x10000),
        (0x158, 0x11800 ^ 0x5b6d40b6),
        (0x200, 0x1d0),
        (0x208, 0x564b0001),
        (0x400, 6),
        (0x404, 0x11000),
        (0x408, 0x1000),
        (0x40c, 0x1000),
        (0x410, 0x1000),
        (0x1800, 0x80000003),
        (0x1804, 0x80000031),
    ] {
        put(&mut file, at, value)
    }
    for (i, b) in b"Vektor probe".iter().enumerate() {
        file[0x20c + i * 2] = *b
    }
    let mut code = Vec::new();
    // AvSetDisplayMode(registers, step, mode, format, pitch, physical)
    for v in [0x200000, WIDTH as u32 * 4, LIN_X8R8G8B8, 0, 0, 0xfd000000] {
        code.push(0x68);
        code.extend_from_slice(&v.to_le_bytes());
    }
    code.extend_from_slice(&[0xff, 0x15, 0, 0x18, 1, 0]);
    code.extend_from_slice(&[0xbf, 0, 0, 0x20, 0x80]); // EDI = kernel alias of scanout
    // Paint eight full-width bands using ordinary guest stores and conditional branches.
    for color in [
        0x0b1120u32,
        0x182f54,
        0x215b85,
        0x208f9e,
        0x37cba6,
        0x93edc7,
        0xffbd67,
        0xf46d53,
    ] {
        code.push(0xb8);
        code.extend_from_slice(&color.to_le_bytes());
        code.push(0xb9);
        code.extend_from_slice(&((WIDTH * HEIGHT / 8) as u32).to_le_bytes());
        code.extend_from_slice(&[0x89, 0x07, 0x83, 0xc7, 4, 0x49, 0x75, 0xf8]);
    }
    code.extend_from_slice(&[0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0]); // HalReturnToFirmware
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    file
}
pub fn xiso() -> Vec<u8> {
    disc(&xbe())
}
pub(crate) fn disc(file: &[u8]) -> Vec<u8> {
    let sector = 2048;
    let mut disc = vec![0; 35 * sector + file.len()];
    let descriptor = &mut disc[32 * sector..33 * sector];
    descriptor[..20].copy_from_slice(b"MICROSOFT*XBOX*MEDIA");
    descriptor[2028..].copy_from_slice(b"MICROSOFT*XBOX*MEDIA");
    put(descriptor, 20, 34);
    put(descriptor, 24, 2048);
    let root = &mut disc[34 * sector..35 * sector];
    put(root, 4, 35);
    put(root, 8, file.len() as u32);
    root[13] = 11;
    root[14..25].copy_from_slice(b"DeFaUlT.XbE");
    disc[35 * sector..].copy_from_slice(file);
    disc
}

/// A diagnostic guest that queues 1,000 stereo pairs through the AC'97
/// bus master, sleeps, reads completion flags and acknowledges the IRQ.
pub fn audio_xbe() -> Vec<u8> {
    let mut file = xbe();
    put(&mut file, 0x1808, 0x8000_0063); // KeDelayExecutionThread
    let code = [
        0xc7, 5, 0x10, 1, 0xc0, 0xfe, 0, 0x14, 1, 0, // BDBAR
        0xc6, 5, 0x15, 1, 0xc0, 0xfe, 2, // LVI
        0xc6, 5, 0x1b, 1, 0xc0, 0xfe, 0x1d, // CR
        0x68, 0x20, 0x14, 1, 0, 0x6a, 0, 0x6a, 0, 0xff, 0x15, 8, 0x18, 1, 0, 0x0f, 0xb7, 5, 0x16,
        1, 0xc0, 0xfe, // MOVZX EAX,SR
        0xa3, 0, 0, 0x23, 0x80, 0x66, 0xc7, 5, 0x16, 1, 0xc0, 0xfe, 0x1c, 0, // W1C
        0x0f, 0xb6, 5, 0x14, 1, 0xc0, 0xfe, // MOVZX EAX,CIV
        0xa3, 4, 0, 0x23, 0x80, 0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0,
    ];
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    for (i, samples) in [800, 800, 400].into_iter().enumerate() {
        put(&mut file, 0x1400 + i * 8, 0x11900);
        put(&mut file, 0x1404 + i * 8, 0x8000_0000 | samples);
    }
    file[0x1420..0x1428].copy_from_slice(&(-220000i64).to_le_bytes());
    // Channel identification impulses of opposite polarity, with silence
    // between pulses. Reusing a buffer exercises descriptor boundaries.
    put(&mut file, 0x1900, 0x0000_1000);
    put(&mut file, 0x1900 + 100 * 4, 0xe000_0000);
    put(&mut file, 0x1900 + 399 * 4, 0x0800_f800);
    file
}

/// The guest sets up an MCPX buffer voice, waits for DMA, samples the
/// playback cursor and pauses the voice. Test impulses only, no media files.
pub fn voice_xbe() -> Vec<u8> {
    let mut file = xbe();
    put(&mut file, 0x1808, 0x80000063);
    let mut code = Vec::new();
    for (reg, value) in [
        (0x202c, 0x11400u32),
        (0x2030, 0x11500),
        (0x2054, 0),
        (0x2000, 1),
    ] {
        code.extend([0xc7, 5]);
        code.extend((0xfe800000u32 + reg).to_le_bytes());
        code.extend(value.to_le_bytes());
    }
    code.extend([
        0x68, 0x20, 0x15, 1, 0, 0x6a, 0, 0x6a, 0, 0xff, 0x15, 8, 0x18, 1, 0, // sleep 22 ms
        0xa1, 0x58, 0x14, 1, 0, 0xa3, 0, 0, 0x23, 0x80, // save offset
        0x81, 0x0d, 0x54, 0x14, 1, 0x80, 0, 0, 4, 0, // pause via kernel alias
        0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0,
    ]);
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    for (off, value) in [
        (0x1400, 1 << 5),     // front bins
        (0x1404, 0x9a000000), // stereo looping ADPCM
        (0x1420, 0x900),      // byte address in the first scatter page
        (0x1454, 0x50200000), // active, amplitude sustain
        (0x1458, 0xff000000),
        (0x145c, 127),
        (0x147c, 0xf000ffff), // -1 octave, list terminator
        (0x1500, 0x11000),
    ] {
        put(&mut file, off, value);
    }
    file[0x1520..0x1528].copy_from_slice(&(-220000i64).to_le_bytes());
    for (i, pair) in [[1024i16, -2048], [-4096, 8192]].into_iter().enumerate() {
        for (side, value) in pair.into_iter().enumerate() {
            let head = 0x1900 + 72 * i + side * 4;
            file[head..head + 2].copy_from_slice(&value.to_le_bytes());
            file[head + 8] = if side == 0 { 0x11 } else { 0x99 };
        }
    }
    file
}

/// An original DSP56300 effects probe. The guest uploads a GP program
/// that halves both 32-sample front bins on each audio quantum.
pub fn dsp_xbe() -> Vec<u8> {
    let mut file = voice_xbe();
    let mut code = Vec::new();
    let words = [
        0x60f400u32,
        0x001400, // MOVE #$1400,R0
        0x064080,
        6,        // DO #64, after_loop (last word at PC 6)
        0x56e000, // MOVE X:(R0),A
        0x200022, // ASR A
        0x565800, // MOVE A,X:(R0)+
        0x000086, // WAIT
        0x0c0000, // JMP $0
    ];
    for (p, v) in words
        .into_iter()
        .enumerate()
        .map(|(i, v)| (0xfe83a000u32 + i as u32 * 4, v))
        .chain([(0xfe83fffc, 3)])
    {
        code.extend([0xc7, 5]);
        code.extend(p.to_le_bytes());
        code.extend(v.to_le_bytes());
    }
    file.copy_within(0x1000..0x1100, 0x1000 + code.len());
    file[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    file
}
