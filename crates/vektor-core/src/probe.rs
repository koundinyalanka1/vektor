//! Original redistributable guest fixture, assembled directly into an XBE by Rust.
use vektor_common::{HEIGHT, WIDTH};
use vektor_nv2a::LIN_X8R8G8B8;

fn put(out: &mut [u8], offset: usize, value: u32) {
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
    let file = xbe();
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
    disc[35 * sector..].copy_from_slice(&file);
    disc
}
