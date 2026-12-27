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
    let before = CpuBus::new(&mut mem, &mut NoDevices).stamp(0x2000).unwrap();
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
    send(&mut gpu, &mut mem, &stream).unwrap();
    let mut devices = NoDevices;
    let mut bus = CpuBus::new(&mut mem, &mut devices);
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

fn vertex_data() -> Vec<u32> {
    let mut data = Vec::new();
    for (x, y, c) in [
        (0f32, 0f32, 0xffff0000),
        (4., 0., 0xff00ff00),
        (4., 4., 0xff0000ff),
        (0., 4., 0xffffffff),
    ] {
        data.extend([x.to_bits(), y.to_bits(), 0, c]);
    }
    data
}
fn array_setup(mem: &mut XboxMemory) -> Vec<u32> {
    let mut stream = setup();
    let bytes: Vec<_> = vertex_data()
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    mem.write_phys(0x5000, &bytes).unwrap();
    stream.extend([
        method(0x19c, 2),
        2,
        2,
        method(0x1720, 1),
        0x5000,
        method(0x172c, 1),
        0x8000_500c,
        method(0x1760, 1),
        0x1032,
        method(0x176c, 1),
        0x1040,
    ]);
    stream
}
#[test]
fn four_submission_methods_match_across_put_boundaries() {
    let (mut gpu, mut mem) = fixture();
    let mut reference = None;
    for offset in [0x1810, 0x1800, 0x1808, 0x1818] {
        let mut stream = array_setup(&mut mem);
        let data = match offset {
            0x1810 => vec![3 << 24],
            0x1800 => vec![1 << 16, 3 << 16 | 2],
            0x1808 => vec![0, 1, 2, 3],
            _ => vertex_data(),
        };
        stream.extend([
            method(0x17fc, 1),
            8,
            method(offset, data.len() as u32) | 1 << 30,
        ]);
        stream.extend(data);
        stream.extend([method(0x17fc, 1), 0]);
        for part in stream.chunks(3) {
            send(&mut gpu, &mut mem, part).unwrap();
        }
        let pixels = &mem.ram()[0x2000..0x2080];
        assert_eq!(pixels[..4], [32, 0, 223, 255]);
        assert_eq!(pixels[108..112], [223, 0, 32, 255]);
        assert_eq!(&**reference.get_or_insert_with(|| pixels.to_vec()), pixels);
    }
    assert_eq!(gpu.triangles(), 8);
}
#[test]
fn partial_attribute_or_overflow_cannot_end_a_draw() {
    for malformed in [
        vec![method(0x1808, 1), 0xffff_ffff],
        vec![method(0x1818, 1), 0, method(0x17fc, 1), 0],
        vec![method(0x1810, 1), 0xff00_0000 | 0xffffff],
    ] {
        let (mut gpu, mut mem) = fixture();
        let mut stream = array_setup(&mut mem);
        stream.extend([method(0x17fc, 1), 5]);
        stream.extend(malformed);
        assert!(send(&mut gpu, &mut mem, &stream).is_err());
        assert_eq!(gpu.triangles(), 0);
    }
}
#[test]
fn culling_preserves_winding_and_ignores_points() {
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    stream.extend([method(0x308, 1), 1, method(0x39c, 2), 0x404, 0x900]);
    quad(&mut stream, 0xffff_ffff, 0.);
    stream.extend([
        method(0x43c, 1),
        16,
        method(0x17fc, 1),
        1,
        method(0x1500, 3),
        2f32.to_bits(),
        2f32.to_bits(),
        0,
        method(0x17fc, 1),
        0,
    ]);
    send(&mut gpu, &mut mem, &stream).unwrap();
    for y in 0..4 {
        for x in 0..4 {
            let inside = (1..=2).contains(&x) && (1..=2).contains(&y);
            assert_eq!(
                mem.ram()[0x2000 + y * 32 + x * 4],
                if inside { 255 } else { 0 }
            );
        }
    }
}

#[test]
fn checkpoint_inside_inline_vertex_preserves_method_and_draw_state() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    let (mut gpu, mut mem) = fixture();
    let mut stream = array_setup(&mut mem);
    let data = vertex_data();
    stream.extend([method(0x17fc, 1), 8, method(0x1818, 16) | (1 << 30)]);
    stream.extend(&data[..6]);
    send(&mut gpu, &mut mem, &stream).unwrap();
    let mut state = vec![];
    gpu.encode(&mut state);
    let mut restored: Nv2aState = Decoder::new(&state).read().unwrap();
    assert_eq!(restored.fifo.pending, 10);
    let mut rest = data[6..].to_vec();
    rest.extend([method(0x17fc, 1), 0]);
    send(&mut restored, &mut mem, &rest).unwrap();
    assert_eq!(restored.triangles(), 2);
    assert_eq!(mem.ram()[0x2000..0x2004], [32, 0, 223, 255]);
}

#[test]
fn vertex_program_upload_checkpoint_and_constant_update() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    // MUL R0, v0, c0; ADD oPos, R0, c1; MOV oD0, v3.
    stream.extend([
        method(0x1e94, 5),
        2,
        0,
        4,
        4,
        96,
        method(0xb00, 12),
        0,
        0x004c001b,
        0x0836186c,
    ]);
    send(&mut gpu, &mut mem, &stream).unwrap();
    let mut state = Vec::new();
    gpu.encode(&mut state);
    let mut gpu = Nv2aState::decode(&mut Decoder::new(&state)).unwrap();
    let mut stream = vec![
        0x2f0007f8,
        0,
        0x006c201b,
        0x0436106c,
        0x3070f800,
        0,
        0x0020061b,
        0x0836106c,
        0x2070f819,
        method(0xb80, 8),
    ];
    stream.extend([0.5f32, 1., 1., 1., 0., 0., 0., 0.].map(f32::to_bits));
    quad(&mut stream, 0xff0000ff, 1.);
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(&mem.ram()[0x2004..0x200c], &[0, 0, 255, 255, 0, 0, 0, 255]);
    let mut stream = vec![
        method(0x1ea4, 1),
        97,
        method(0xb80, 4),
        2f32.to_bits(),
        0,
        0,
        0,
    ];
    quad(&mut stream, 0xff00ff00, 1.);
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(
        &mem.ram()[0x2004..0x200c],
        &[0, 0, 255, 255, 0, 255, 0, 255]
    );
}

#[test]
fn general_combiner_channels_read_old_registers_and_independent_constants() {
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    stream.extend([
        method(0xa60, 2),
        0xffff00ff,
        0xff80ff80,
        // Stage 0 multiplies diffuse by C0 and independently copies alpha.
        method(0xac0, 2),
        0x04010000,
        0x0c010000,
        method(0x260, 2),
        0x14200000,
        0x0c200000,
        // Stage 1 replaces R0.rgb, but its alpha side must see the old blue.
        method(0x1e40, 2),
        0xc0,
        0xc0,
        method(0xaa0, 2),
        0xc0,
        0xc0,
        method(0x1e60, 1),
        0x1002,
        method(0x288, 2),
        12,
        0x1c00,
    ]);
    quad(&mut stream, 0x40c080ff, 1.);
    send(&mut gpu, &mut mem, &stream).unwrap();
    assert_eq!(&mem.ram()[0x2000..0x2004], &[96, 0, 128, 192]);
}

#[test]
fn reject_invalid_stage_before_writing_the_surface() {
    let (mut gpu, mut mem) = fixture();
    let mut stream = setup();
    stream.extend([method(0x1e60, 1), 9, method(0x288, 2), 12, 0x1c00]);
    quad(&mut stream, 0xff0000ff, 1.);
    assert!(send(&mut gpu, &mut mem, &stream).is_err());
    assert_eq!(&mem.ram()[0x2000..0x2004], &[0, 0, 0, 255]);
}

fn copy_fixture() -> (Nv2aState, XboxMemory) {
    let (mut gpu, mem) = fixture();
    for (handle, class) in [(3, 0x39), (4, 0x62), (5, 0x9f), (6, 0x42), (7, 0x5f)] {
        gpu.write(0xfd700000 + 16 * handle, class).unwrap();
        gpu.write(0xfd701000 + 8 * handle, handle).unwrap();
        gpu.write(0xfd701004 + 8 * handle, 0x80010000 | handle)
            .unwrap();
    }
    (gpu, mem)
}
#[test]
fn memory_to_memory_negative_pitch_overlap_and_generation() {
    let (mut gpu, mut mem) = copy_fixture();
    let start = 0x2400;
    let pixels: Vec<u8> = (0..24).collect();
    mem.write_phys(start, &pixels).unwrap();
    let version = mem.physical_versions(start, 24).unwrap()[0];
    send(
        &mut gpu,
        &mut mem,
        &[
            method(0, 1),
            3,
            method(0x184, 2),
            2,
            2,
            method(0x30c, 8),
            start + 16,
            start,
            (-8i32) as u32,
            8,
            6,
            3,
            0x101,
            0,
        ],
    )
    .unwrap();
    let out = &mem.ram()[0x2400..0x2418];
    assert_eq!(&out[..6], &pixels[16..22]);
    assert_eq!(&out[6..16], &pixels[6..16]);
    assert_eq!(&out[16..22], &pixels[..6]);
    assert_ne!(mem.physical_versions(start, 24).unwrap()[0], version);
}
#[test]
fn invalid_final_row_fails_before_first_write() {
    let (mut gpu, mut mem) = copy_fixture();
    mem.write_phys(0x200, &[0xcc; 16]).unwrap();
    let version = mem.physical_versions(0xfff8, 8).unwrap()[0];
    let result = send(
        &mut gpu,
        &mut mem,
        &[
            method(0, 1),
            3,
            method(0x184, 2),
            2,
            2,
            method(0x30c, 8),
            0x200,
            0xfff8,
            8,
            8,
            8,
            2,
            0x101,
            0,
        ],
    );
    assert_eq!(result, Err(Fault::InvalidPacket(0x10000)));
    assert_eq!(&mem.ram()[0xfff8..0x10000], &[0; 8]);
    assert_eq!(mem.physical_versions(0xfff8, 8).unwrap()[0], version);
    assert_eq!(gpu.read(GET), Ok(52));
}
#[test]
fn blit_survives_object_rebind_and_mid_packet_snapshot() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    for (surface, blit, size, format) in [(4u32, 5u32, 4usize, 0x10a), (6, 7, 2, 4), (4, 5, 1, 1)] {
        let (mut gpu, mut mem) = copy_fixture();
        let input: Vec<u8> = (1..=128).collect();
        mem.write_phys(0x2000, &input).unwrap();
        // Configure a surface on subchannel 1, then bind a blit over it.
        let packet = |off: u32, count| method(0x2000 | off, count);
        send(
            &mut gpu,
            &mut mem,
            &[
                packet(0, 1),
                surface,
                packet(0x184, 2),
                2,
                2,
                packet(0x300, 4),
                format,
                0x00300020,
                0x2000,
                0x3000,
                packet(0, 1),
                blit,
                packet(0x19c, 1),
                surface,
                packet(0x2fc, 4),
                3,
                0x10001,
                0x20002,
            ],
        )
        .unwrap();
        let mut bytes = Vec::new();
        gpu.encode(&mut bytes);
        let mut decoder = Decoder::new(&bytes);
        let mut restored = Nv2aState::decode(&mut decoder).unwrap();
        decoder.finish().unwrap();
        send(&mut restored, &mut mem, &[0x20003]).unwrap();
        for row in 0..2 {
            let start = 0x3000 + 48 * (2 + row) + 2 * size;
            let src = 32 * (row + 1) + size;
            assert_eq!(
                &mem.ram()[start..start + 3 * size],
                &input[src..src + 3 * size]
            );
            assert_eq!((mem.ram()[start - 1], mem.ram()[start + 3 * size]), (0, 0));
        }
    }
}

fn pixel_result(stream: &[u32]) -> (u32, u32) {
    let (mut gpu, mut mem) = fixture();
    send(&mut gpu, &mut mem, stream).unwrap();
    let word = |at: usize| u32::from_le_bytes(mem.ram()[at..at + 4].try_into().unwrap());
    (word(0x2000), word(0x3000))
}
#[test]
fn alpha_discard_precedes_stencil_and_depth_side_effects() {
    let mut s = setup();
    s.extend([
        method(0x290, 1),
        1,
        method(0x300, 1),
        1,
        method(0x33c, 2),
        0x204,
        0x7f,
        method(0x30c, 1),
        1,
        method(0x354, 3),
        0x201,
        0x0101_0101,
        1,
        method(0x32c, 1),
        1,
        method(0x360, 7),
        0x0f,
        0x202,
        0xbb,
        0x0f,
        0x150a,
        0x1e03,
        0x1e02,
    ]);
    quad(&mut s, 0x7f00_ff00, 1.);
    assert_eq!(pixel_result(&s), (0xff00_0000, 0xffff_ffab));
    quad(&mut s, 0x8000_ff00, 2.);
    assert_eq!(pixel_result(&s), (0x8000_ff00, 0x02ac));
    // Stencil fails. Invert the low nibble and preserve both color and Z.
    quad(&mut s, 0xffff_ffff, 1.);
    assert_eq!(pixel_result(&s), (0x8000_ff00, 0x02a3));
    // Stencil passes, depth fails. Decrement exactly once per pixel.
    s.extend([method(0x368, 1), 3]);
    quad(&mut s, 0xffff_ffff, 10.);
    assert_eq!(pixel_result(&s), (0x8000_ff00, 0x02a2));
}

#[test]
fn stencil_only_obeys_control0_and_preserves_z() {
    let mut s = setup();
    s.extend([
        method(0x32c, 1),
        1,
        method(0x368, 1),
        0x55,
        method(0x378, 1),
        0x1e01,
        method(0x35c, 1),
        1,
    ]);
    quad(&mut s, 0xff00_00ff, 0.);
    assert_eq!(pixel_result(&s), (0xffff_0000, 0xffff_ffab));
    s.extend([method(0x290, 1), 1]);
    quad(&mut s, 0xff00_ff00, 0.);
    assert_eq!(pixel_result(&s), (0xff00_ff00, 0xffff_ff55));
}

#[test]
fn constant_color_subtract_extrema_and_masked_logic() {
    let mut s = setup();
    s.extend([
        method(0x304, 1),
        1,
        method(0x344, 4),
        0x8001,
        0,
        0x8040_2010,
        0x8006,
    ]);
    quad(&mut s, 0xffff_ffff, 1.);
    assert_eq!(pixel_result(&s).0, 0x8040_2010);
    s.extend([method(0x344, 2), 1, 1, method(0x350, 1), 0x800b]);
    quad(&mut s, 0x1008_4020, 1.);
    assert_eq!(pixel_result(&s).0, 0x7020_0008);
    s.extend([method(0x344, 2), 0, 0, method(0x350, 1), 0x8008]);
    quad(&mut s, 0x2000_ff40, 1.);
    assert_eq!(pixel_result(&s).0, 0x7040_ff08);
    s.extend([method(0x350, 1), 0x8007]);
    quad(&mut s, 0xff02_88ff, 1.);
    assert_eq!(pixel_result(&s).0, 0x7040_8802);
    s.extend([method(0x17bc, 2), 1, 0x1506, method(0x358, 1), 0x0001_0001]);
    quad(&mut s, 0xffff_ffff, 1.);
    assert_eq!(pixel_result(&s).0, 0x70bf_88fd);
}

#[test]
fn invalid_stencil_operation_rejected_before_any_sample() {
    let (mut gpu, mut mem) = fixture();
    let mut s = setup();
    s.extend([method(0x32c, 1), 1, method(0x378, 1), 0x1e07]);
    quad(&mut s, 0xffff_ffff, 1.);
    assert!(send(&mut gpu, &mut mem, &s).is_err());
    assert_eq!(&mem.ram()[0x2000..0x2004], &0xff00_0000u32.to_le_bytes());
}

#[test]
fn fixed_matrix_and_light_reach_only_transformed_pixels() {
    let (mut gpu, mut mem) = fixture();
    let mut s = setup();
    s.push(method(0x680, 16));
    s.extend(
        [
            0.5f32, 0., 0., 1., 0., 0.5, 0., 1., 0., 0., 1., 0., 0., 0., 0., 1.,
        ]
        .map(f32::to_bits),
    );
    s.extend([
        method(0x298, 1),
        16,
        method(0x314, 1),
        1,
        method(0x3a4, 1),
        1,
        method(0x3bc, 1),
        1,
        method(0x100c, 3),
        1f32.to_bits(),
        0.5f32.to_bits(),
        0,
        method(0x1034, 3),
        0,
        0,
        1f32.to_bits(),
        method(0x1530, 3),
        0,
        0,
        2f32.to_bits(),
    ]);
    quad(&mut s, 0x80ff_8040, 10.);
    send(&mut gpu, &mut mem, &s).unwrap();
    for y in 0..4 {
        for x in 0..4 {
            let value = mem.read_word(0x8000_2000 + y * 32 + x * 4).unwrap();
            assert_eq!(
                value,
                if (1..=2).contains(&x) && (1..=2).contains(&y) {
                    0x8040_4000
                } else {
                    0xff00_0000
                }
            );
        }
    }
}

#[test]
fn transformed_triangles_clip_at_eye_and_depth_and_resume_mid_primitive() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    for (z, w, near, far) in [
        (-1f32, 1f32, false, false), // near plane cuts out the upper left corner
        (0., -1., false, true),      // behind the eye, projected area is across the opposite edge
        (1., 1., true, false),       // front-facing reference
    ] {
        let (mut gpu, mut mem) = fixture();
        let mut s = setup();
        s.push(method(0x680, 16));
        s.extend(
            [
                1f32, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
            ]
            .map(f32::to_bits),
        );
        s.extend([
            method(0x156c, 1),
            0xff00ff00,
            method(0x17fc, 1),
            5,
            method(0x1518, 4),
            0,
            0,
            z.to_bits(),
            w.to_bits(),
        ]);
        send(&mut gpu, &mut mem, &s).unwrap();
        let mut state = vec![];
        gpu.encode(&mut state);
        let mut decoder = Decoder::new(&state);
        let mut gpu = Nv2aState::decode(&mut decoder).unwrap();
        decoder.finish().unwrap();
        let mut tail = Vec::new();
        for p in [[4f32, 0., 1., 1.], [0., 4., 1., 1.]] {
            tail.push(method(0x1518, 4));
            tail.extend(p.map(f32::to_bits));
        }
        tail.extend([method(0x17fc, 1), 0]);
        send(&mut gpu, &mut mem, &tail).unwrap();
        let green = |i: u32| mem.read_word(0x80002000 + i * 36).unwrap() == 0xff00ff00;
        assert_eq!(
            [green(0), green(1), green(3)],
            [near, w > 0., far],
            "z={z} w={w}"
        );
        assert_eq!(gpu.triangles(), 1);
    }
}

#[test]
fn trapped_nop_stops_submission_until_guest_ack_and_fifo_resume() {
    use vektor_common::snapshot::{Decoder, Snapshot};
    let (mut gpu, mut mem) = fixture();
    gpu.write(0xfd400140, 1 << 20).unwrap();
    let commands = [
        method(0, 1),
        1,
        method(0x1d8c, 2),
        0x712020,
        0x777,
        method(0x100, 1),
        0x121,
        method(0x1a4, 1),
        2,
        method(0x1d6c, 2),
        0x420,
        0xabcdef,
    ];
    send(&mut gpu, &mut mem, &commands).unwrap();
    assert!(gpu.irq());
    assert_eq!(gpu.read(0xfd400704), Ok(0x100));
    assert_eq!(gpu.read(0xfd400708), Ok(0x121));
    assert_eq!(gpu.read(0xfd401a88), Ok(0x712020));
    assert_eq!(gpu.read(0xfd40186c), Ok(0x777));
    assert_eq!(gpu.read(GET), Ok(28));
    assert!(!gpu.pending());
    let mut state = vec![];
    gpu.encode(&mut state);
    let mut gpu = Nv2aState::decode(&mut Decoder::new(&state)).unwrap();
    gpu.write(0xfd400720, 0).unwrap();
    gpu.write(0xfd400100, 1 << 20).unwrap();
    assert!(!gpu.irq());
    gpu.service(&mut mem).unwrap();
    assert_eq!(mem.read_word(0x80000420), Ok(0));
    gpu.write(0xfd400720, 1).unwrap();
    gpu.service(&mut mem).unwrap();
    assert_eq!(mem.read_word(0x80000420), Ok(0xabcdef));
    assert_eq!(gpu.read(GET), gpu.read(PUT));
}

#[test]
fn split_clears_and_bitmap_text_survive_a_delayed_flip() {
    let (mut gpu, mut mem) = fixture();
    gpu.enable_replay(true);
    gpu.configure(LIN_X8R8G8B8, 2560, 0x800000).unwrap();
    gpu.write(0xfd70_0024, 0xffffff).unwrap();
    let mut stream = vec![
        method(0, 1),
        1,
        method(0x194, 2),
        2,
        2,
        method(0x200, 6),
        640 << 16,
        480 << 16,
        0x128,
        0x0a000a00,
        0x800000,
        0xa00000,
        method(0x1d98, 2),
        639 << 16,
        479 << 16,
        method(0x1d8c, 3),
        0xffffff00,
        0xff123456,
        3,
        method(0x1d94, 1),
        0xf0,
        method(0x308, 2),
        1,
        1,
        method(0x32c, 1),
        1,
        method(0x354, 3),
        0x203,
        0x01010101,
        1,
        method(0x39c, 2),
        0x405,
        0x900,
    ];
    quad(&mut stream, 0xff112233, 1.);
    stream.extend([
        method(0x1d98, 2),
        (700 << 16) | 635,
        (52 << 16) | 50,
        method(0x1d90, 2),
        0x00ff0000,
        0xf0,
    ]);
    send(&mut gpu, &mut mem, &stream).unwrap();
    let pass = gpu.render_pass(&mem).unwrap();
    assert!(pass.initial_color.is_none());
    assert_eq!(pass.clear, [18. / 255., 52. / 255., 86. / 255., 1.]);
    assert_eq!(pass.vertices.len(), 6);
    let pipeline = pass.batches[0].pipeline;
    assert!(pipeline.cull_back && !pipeline.cull_front && pipeline.clockwise);
    assert_eq!(pipeline.compare, 3);
    assert_eq!(pass.trailing_clears.len(), 1);
    assert_eq!(pass.trailing_clears[0].area, [635, 50, 5, 3]);
    assert_eq!(pass.trailing_clears[0].color, [1., 0., 0., 1.]);
    // A late CPU store before another glyph may never be hidden by the
    // refreshed page stamps after that glyph.
    mem.write_phys(0x800000, &[1]).unwrap();
    send(&mut gpu, &mut mem, &[method(0x1d94, 1), 0xf0]).unwrap();
    assert!(gpu.render_pass(&mem).is_none());
}
