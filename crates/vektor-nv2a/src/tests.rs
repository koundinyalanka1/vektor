use super::*;
use vektor_common::{Bus, RamSize};
use vektor_mem::{CpuBus, Device, Mmio, Permissions};

const PUT: u32 = 0xfd80_0040;
const GET: u32 = 0xfd80_0044;
fn fixture() -> (Nv2aState, XboxMemory) {
    let mut gpu = Nv2aState::default();
    for (reg, value) in [
        (0x700010, 0x97),
        (0x700020, 0x3d),
        (0x700024, 0xffff),
        (0x700100, 2),
        (0x700104, 0xffff),
        (0x700108, 0x10000),
        (0x701008, 1),
        (0x70100c, 0x8001_0001),
        (0x701010, 2),
        (0x701014, 0x8000_0002),
        (0x2210, 0x10),
        (0x2504, 1),
        (0x3204, 0x100),
        (0x322c, 0x10),
        (0x3250, 1),
        (0x3220, 1),
        (0x3200, 1),
    ] {
        gpu.write(0xfd00_0000 + reg, value).unwrap();
    }
    (gpu, XboxMemory::new(RamSize::Retail))
}
fn send(gpu: &mut Nv2aState, mem: &mut XboxMemory, commands: &[u32]) -> GuestResult<()> {
    let mut put = gpu.read(PUT)?;
    for word in commands {
        mem.write_phys(0x10000 + put, &word.to_le_bytes())?;
        put += 4;
    }
    gpu.write(PUT, put)?;
    gpu.service(mem)
}
fn method(offset: u32, count: u32) -> u32 {
    (count << 18) | offset
}
#[test]
fn split_packet_payload_and_reference_register() {
    let (mut gpu, mut mem) = fixture();
    send(&mut gpu, &mut mem, &[method(0x50, 1)]).unwrap();
    assert_eq!(gpu.read(GET), Ok(4));
    assert_eq!(gpu.read(0xfd00_3228).unwrap() >> 18, 1);
    // A payload that looks like RETURN must still reach the method.
    send(&mut gpu, &mut mem, &[0x20000]).unwrap();
    assert_eq!(gpu.read(0xfd80_0048), Ok(0x20000));
    assert_eq!(gpu.read(GET), Ok(8));
    assert!(!gpu.pending());
}
#[test]
fn call_return_legacy_and_new_jump() {
    let (mut gpu, mut mem) = fixture();
    let stream = [
        0x12,        // CALL 16
        0x2000_001c, // legacy JUMP 28
        0xdead_beef,
        0xdead_beef,
        method(0x50, 1),
        0x42,
        0x20000,
        0x25, // JUMP 36
        0xdead_beef,
    ];
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(gpu.read(GET), Ok(36));
    assert_eq!(gpu.read(0xfd80_0048), Ok(0x42));
    assert_eq!(gpu.dma_words(), 6);
}
#[test]
fn invalid_pushbuffers_stop_at_bad_get() {
    for (commands, bad_get) in [
        (&[1u32][..], 0),
        (&[5, 1], 0),
        (&[0x20000], 0),
        (&[6, 10], 4),
        (&[0x10005], 0),
        (&[method(0, 1), 9], 4),
        (&[method(0x17fc, 1), 5], 4),
    ] {
        let (mut gpu, mut mem) = fixture();
        assert!(send(&mut gpu, &mut mem, commands).is_err());
        assert_eq!(gpu.read(GET), Ok(bad_get));
        assert_ne!(gpu.read(0xfd00_2100).unwrap() & 0x1000, 0);
        assert!(!gpu.pending());
        gpu.write(0xfd00_2100, 0x1000).unwrap();
        assert_eq!(gpu.read(0xfd00_2100), Ok(0));
    }
}
#[test]
fn service_yields_after_budget_and_resumes() {
    let (mut gpu, mut mem) = fixture();
    send(&mut gpu, &mut mem, &vec![0; 5000]).unwrap();
    assert_eq!(gpu.read(GET), Ok(4096 * 4));
    assert!(gpu.pending());
    gpu.service(&mut mem).unwrap();
    assert_eq!(gpu.read(GET), Ok(5000 * 4));
    gpu.write(PUT, 0x10001).unwrap();
    assert!(gpu.service(&mut mem).is_err());
}
fn setup() -> Vec<u32> {
    vec![
        method(0, 1),
        1,
        method(0x194, 2),
        2,
        2,
        method(0x200, 6),
        4 << 16,
        4 << 16,
        0x128,
        0x0020_0020,
        0x2000,
        0x3000,
        method(0x1d98, 2),
        3 << 16,
        3 << 16,
        method(0x1d8c, 3),
        0xffff_ffab,
        0xff00_0000,
        0xf3,
    ]
}
fn quad(stream: &mut Vec<u32>, abgr: u32, z: f32) {
    stream.extend([method(0x156c, 1), abgr, method(0x17fc, 1), 8]);
    for (x, y) in [(0f32, 0f32), (4., 0.), (4., 4.), (0., 4.)] {
        stream.extend([method(0x1500, 3), x.to_bits(), y.to_bits(), z.to_bits()]);
    }
    stream.extend([method(0x17fc, 1), 0]);
}
struct NoDevices;
impl Mmio for NoDevices {
    fn read(&mut self, _: Device, va: u32) -> GuestResult<u32> {
        Err(Fault::Mmio(va))
    }
    fn write(&mut self, _: Device, va: u32, _: u32) -> GuestResult<()> {
        Err(Fault::Mmio(va))
    }
}
#[test]
fn depth_blend_pitch_padding_shared_edge_and_code_visibility() {
    let (mut gpu, mut mem) = fixture();
    mem.map_image(
        0x2000,
        4096,
        Permissions {
            write: true,
            execute: true,
        },
    )
    .unwrap();
    let mut bus = CpuBus {
        memory: &mut mem,
        devices: &mut NoDevices,
    };
    let before = bus.stamp(0x2000).unwrap();
    let mut stream = setup();
    stream.extend([method(0x30c, 1), 1, method(0x354, 3), 0x201, 0x0101_0101, 1]);
    quad(&mut stream, 0xff00_00ff, 10.);
    quad(&mut stream, 0xff00_ff00, 20.);
    stream.extend([
        method(0x304, 1),
        1,
        method(0x344, 2),
        0x302,
        0x303,
        method(0x350, 1),
        0x8006,
    ]);
    quad(&mut stream, 0x80ff_0000, 5.);
    send(&mut gpu, bus.memory, &stream).unwrap();
    assert_ne!(bus.stamp(0x2000).unwrap(), before);
    assert_eq!(gpu.triangles(), 6);
    for row in 0..4 {
        for x in 0..4 {
            assert_eq!(bus.read32(0x2000 + row * 32 + x * 4), Ok(0xbf7f_0080));
            assert_eq!(bus.read32(0x8000_3000 + row * 32 + x * 4), Ok(0x05ab));
        }
        assert_eq!(bus.read32(0x2000 + row * 32 + 16), Ok(0));
    }
}
#[test]
fn mask_clear_inclusive_rect_and_region_limit() {
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    stream.extend([
        method(0x1d98, 2),
        0x0002_0001,
        0x0002_0001,
        method(0x1d90, 2),
        0x1122_3344,
        0x50,
    ]);
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(mem.ram()[0x2024..0x2028], [0x44, 0, 0x22, 0xff]);
    assert_eq!(mem.ram()[0x2048..0x204c], [0x44, 0, 0x22, 0xff]);
    assert_eq!(mem.ram()[0x204c..0x2050], [0, 0, 0, 0xff]);
    let before = mem.ram()[0xffc0..0x10000].to_vec();
    assert!(
        send(
            &mut gpu,
            &mut mem,
            &[method(0x210, 1), 0xffc0, method(0x1d94, 1), 0xf0]
        )
        .is_err()
    );
    assert_eq!(mem.ram()[0xffc0..0x10000], before);
}

fn texture_pass(stream: &mut Vec<u32>, source: u32, dest: u32, mirror: bool) {
    stream.extend([
        method(0x184, 1),
        2,
        method(0x210, 1),
        dest,
        method(0x1b00, 6),
        source,
        0x0001_1221,
        0x303,
        1 << 30,
        32 << 16,
        0x0101_0000,
        method(0x1b1c, 1),
        0x0004_0004,
        method(0x1e70, 1),
        1,
        method(0x288, 2),
        8,
        0x1800, // D = TEX0.rgb, G = TEX0.a
        method(0x17fc, 1),
        8,
    ]);
    for (x, y) in [(0f32, 0f32), (4., 0.), (4., 4.), (0., 4.)] {
        let u = if mirror { 4. - x } else { x };
        stream.extend([
            method(0x1590, 2),
            u.to_bits(),
            y.to_bits(),
            method(0x1500, 3),
            x.to_bits(),
            y.to_bits(),
            0,
        ]);
    }
    stream.extend([method(0x17fc, 1), 0]);
}
#[test]
fn render_to_texture_cpu_store_and_in_place_feedback() {
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    quad(&mut stream, 0xff11_2233, 0.);
    texture_pass(&mut stream, 0x2000, 0x4000, false);
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(&mem.ram()[0x4000..0x4004], &[17, 34, 51, 255]);
    mem.write_phys(0x4000, &[7, 6, 5, 4]).unwrap();
    stream.clear();
    texture_pass(&mut stream, 0x4000, 0x4000, true);
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(&mem.ram()[0x4000..0x4004], &[17, 34, 51, 255]);
    assert_eq!(&mem.ram()[0x400c..0x4010], &[7, 6, 5, 4]);
    assert_eq!(&mem.ram()[0x4010..0x4020], &[0; 16]);
    assert_eq!(gpu.triangles(), 6);
}
#[test]
fn texture_dma_range_checked_before_color_writes() {
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    texture_pass(&mut stream, 0xffc0, 0x4000, false);
    assert!(send(&mut gpu, &mut mem, &stream).is_err());
    assert_eq!(&mem.ram()[0x4000..0x4080], &[0; 128]);
    assert_eq!(gpu.triangles(), 0);
}
#[test]
fn final_combiner_diffuse_times_constant_and_inverted_alpha() {
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    stream.extend([
        method(0x1e20, 1),
        0xff80_ff00,
        method(0x288, 2),
        0x0401_0000,
        0x3400,
    ]);
    quad(&mut stream, 0x4040_80ff, 1.);
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(&mem.ram()[0x2000..0x2004], &[0, 128, 128, 191]);
}
