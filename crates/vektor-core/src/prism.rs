//! An independent IA-32 test image. Rust constructs a loop of pretransformed
//! NV097 command buffers at packaging time. The guest programs the FIFO, waits
//! for GET and advances one submission per delay. No host rendering hooks.
use crate::probe::{self, put};
use std::f64::consts::TAU;
const FRAMES: u32 = 180;
const COLOR: u32 = 0x800000;
const DEPTH: u32 = 0xa00000;
const RAMIN: u32 = 0xfd70_0000;

#[derive(Default)]
struct Scene(Vec<u32>);
impl Scene {
    fn emit(&mut self, offset: u32, words: &[u32]) {
        self.0.push((words.len() as u32) << 18 | offset);
        self.0.extend_from_slice(words);
    }
    fn vertex(&mut self, x: f64, y: f64, z: f64, argb: u32) {
        let [b, g, r, a] = argb.to_le_bytes();
        self.emit(0x156c, &[u32::from_le_bytes([r, g, b, a])]);
        self.emit(0x1500, &[x, y, z].map(|v| (v as f32).to_bits()));
    }
    fn point(&mut self, x: f64, y: f64, argb: u32) {
        self.vertex(x, y, 1., argb);
    }
    fn begin(&mut self, mode: u32) {
        self.emit(0x17fc, &[mode]);
    }
    fn end(&mut self) {
        self.emit(0x17fc, &[0]);
    }
    fn quad(&mut self, points: [[f64; 2]; 4], colors: [u32; 4]) {
        for ([x, y], color) in points.into_iter().zip(colors) {
            self.point(x, y, color);
        }
    }
    fn glow(&mut self, x: f64, y: f64, rx: f64, ry: f64, color: u32) {
        self.begin(7);
        self.point(x, y, color);
        for i in 0..=40 {
            let (v, u) = (TAU * f64::from(i) / 40.).sin_cos();
            self.point(x + rx * u, y + ry * v, color & 0xffffff);
        }
        self.end();
    }
    fn background(&mut self, time: f64) {
        self.begin(8);
        self.quad(
            [[0., 0.], [640., 0.], [640., 352.], [0., 352.]],
            [0xff080a24, 0xff080d27, 0xff773b85, 0xff314393],
        );
        self.quad(
            [[0., 352.], [640., 352.], [640., 480.], [0., 480.]],
            [0xff271c58, 0xff361d5c, 0xff080921, 0xff080921],
        );
        self.end();
        self.emit(0x304, &[1]);
        self.emit(0x344, &[0x302, 0x303]);
        self.emit(0x350, &[0x8006]);
        self.glow(314., 221., 285., 228., 0x935b71ff);
        self.glow(420., 347., 420., 95., 0x91ff61a1);
        self.begin(8);
        for n in 0..32 {
            let x = ((n * 211 + 43) % 640) as f64;
            let y = ((n * 67 + n * n * 13 + 9) % 312) as f64;
            let alpha = (170. + 75. * (time + f64::from(n)).sin()).round() as u32;
            let c = (alpha << 24) | 0xc4eaff;
            let r = if n % 5 == 0 { 2.1 } else { 1.1 };
            self.quad([[x, y - r], [x + r, y], [x, y + r], [x - r, y]], [c; 4]);
        }
        // Perspective floor. The seam of each translucent quad should be
        // covered exactly once, exercising the edge ownership rule.
        for n in -10..=10 {
            let x = 320. + f64::from(n) * 28.;
            let x2 = 320. + f64::from(n) * 131.;
            self.quad(
                [
                    [x - 0.4, 352.],
                    [x + 0.4, 352.],
                    [x2 + 0.8, 480.],
                    [x2 - 0.8, 480.],
                ],
                [0x4058cfff, 0x4058cfff, 0x505558de, 0x505558de],
            );
        }
        for y in [352., 357., 364., 374., 388., 408., 437., 478.] {
            self.quad(
                [[0., y], [640., y], [640., y + 1.], [0., y + 1.]],
                [0x53588cf2; 4],
            );
        }
        self.end();
        self.glow(320., 395., 153., 31., 0xcc09051b);
        self.glow(320., 389., 98., 12., 0x8b75faff);
        self.emit(0x304, &[0]);
    }
    fn gem(&mut self, time: f64) {
        let yaw = time + 0.38;
        let tilt = 0.26 + 0.13 * (2. * time).sin();
        let (s, c) = tilt.sin_cos();
        let transform = |x: f64, y: f64, z: f64| {
            let depth = 610. + z * c + y * s;
            let scale = 610. / depth;
            [
                320. + x * scale,
                199. + (y * c - z * s) * scale + 10. * time.sin(),
                depth * 8192.,
            ]
        };
        let mut v = [[0.; 3]; 18];
        v[0] = transform(0., -149., 0.);
        v[17] = transform(0., 156., 0.);
        for i in 0..8 {
            let angle = yaw + TAU * i as f64 / 8.;
            let (z, x) = angle.sin_cos();
            v[i + 1] = transform(112. * x, -46., 112. * z);
            let (z, x) = (angle + TAU / 16.).sin_cos();
            v[i + 9] = transform(98. * x, 43., 98. * z);
        }
        self.emit(0x30c, &[1]);
        self.emit(0x354, &[0x201, 0x0101_0101, 1]);
        self.begin(5);
        for i in 0..8 {
            let j = (i + 1) % 8;
            let light = (0.5 + 0.5 * (yaw + i as f64 * TAU / 8. + 1.8).cos()).powi(3);
            let light_color = |dark: u32, bright: u32| {
                let a = dark.to_le_bytes();
                let b = bright.to_le_bytes();
                u32::from_le_bytes(std::array::from_fn(|k| {
                    (f64::from(a[k]) * (1. - light) + f64::from(b[k]) * light).round() as u8
                }))
            };
            let bright = light_color(0xff5842fa, 0xffaeffff);
            let middle = light_color(0xffba48b8, 0xff1ae9dd);
            let shadow = light_color(0xff341976, 0xff3074ed);
            let edge = light_color(0xffce69ff, 0xffdcfff7);
            for (indices, colors) in [
                ([0, 1 + i, 1 + j], [0xffeefaff, bright, middle]),
                ([1 + i, 9 + i, 1 + j], [middle, shadow, bright]),
                ([1 + j, 9 + i, 9 + j], [edge, shadow, middle]),
                ([9 + i, 17, 9 + j], [middle, 0xff25156f, shadow]),
            ] {
                for (idx, color) in indices.into_iter().zip(colors) {
                    let [x, y, z] = v[idx];
                    self.vertex(x, y, z, color);
                }
            }
        }
        self.end();
    }
    fn panels(&mut self) {
        self.emit(0x184, &[2]);
        self.emit(0x1e9c, &[0]);
        // MOV oPos, v0. MOV oD0, v2. MOV oT0, v9.
        self.emit(
            0xb00,
            &[
                0, 0x0020001b, 0x0836106c, 0x2070f800, 0, 0x0020041b, 0x0836106c, 0x2070f818, 0,
                0x0020121b, 0x0836106c, 0x2070f849,
            ],
        );
        self.emit(0x1ea0, &[0]);
        self.emit(0x1e94, &[2]);
        self.emit(
            0x1b00,
            &[0x11c00, 0x00011229, 0x303, 1 << 30, 64 << 16, 0x04074000],
        );
        self.emit(0x1b1c, &[(16 << 16) | 16]);
        self.emit(0x1e70, &[1]);
        self.emit(0x288, &[0x04080000, 0x1400]);
        for stage in 1..4 {
            self.emit(0x1b08 + stage * 64, &[0x30303, 0x3ffc0]);
        }
        self.begin(8);
        for (base, tint) in [(36., [1.0f32, 0.6, 0.35]), (336., [0.4, 0.8, 1.0])] {
            self.emit(0x1530, &tint.map(f32::to_bits));
            for (x, y, w, u, v) in [
                (0., 56., 1., 0., 0.),
                (268., 136., 2., 16., 0.),
                (268., 344., 2., 16., 16.),
                (0., 424., 1., 0., 16.),
            ] {
                self.emit(0x1590, &[u, v].map(f32::to_bits));
                self.emit(0x1518, &[base + x, y, 1., w].map(f32::to_bits));
            }
        }
        self.end();
    }
    fn frame(index: u32, variant: Variant) -> Vec<u32> {
        let time = TAU * f64::from(index) / f64::from(FRAMES);
        let mut scene = Self::default();
        scene.emit(0, &[1]); // bind NV097
        scene.emit(0x194, &[2, 2]); // RAM DMA context for color and zeta
        scene.emit(
            0x200,
            &[640 << 16, 480 << 16, 0x128, 0x0a00_0a00, COLOR, DEPTH],
        );
        scene.emit(0x1d98, &[639 << 16, 479 << 16]);
        scene.emit(0x1d8c, &[0xffff_ff00, 0xff00_0000, 0xf3]);
        scene.emit(0x30c, &[0]);
        if matches!(variant, Variant::Panels) {
            scene.panels();
            scene.emit(0x110, &[0]);
            scene.emit(0x50, &[index]);
            return scene.0;
        }
        if !matches!(variant, Variant::Screen) {
            // Exercise the fixed transform and diffuse lighting without
            // changing the original screen-space regression guest.
            let mut matrix = [
                0.75f32, 0., 0., 80., 0., 0.75, 0., 60., 0., 0., 1., 0., 0., 0., 0., 1.,
            ];
            if matches!(variant, Variant::Clipped) {
                // Move the near plane through the centre of the crystal.
                matrix[11] = -610. * 8192.;
            }
            scene.emit(0x680, &matrix.map(f32::to_bits));
            scene.emit(0x298, &[16]); // take diffuse material from vertices
            scene.emit(0x314, &[1]);
            scene.emit(0x3a4, &[1]);
            scene.emit(0x3bc, &[1]); // light 0 is directional
            scene.emit(0x100c, &[1f32, 0.875, 0.75].map(f32::to_bits));
            scene.emit(0x1034, &[0, 0, 1f32.to_bits()]);
            scene.emit(0x1530, &[0, 0, 2f32.to_bits()]);
        }
        scene.background(time);
        scene.gem(time);
        scene.emit(0x110, &[0]);
        scene.emit(0x50, &[index]);
        scene.0
    }
}
fn write(code: &mut Vec<u8>, va: u32, value: u32) {
    code.extend([0xc7, 5]);
    code.extend(va.to_le_bytes());
    code.extend(value.to_le_bytes());
}
pub fn xbe() -> Vec<u8> {
    make(Variant::Screen)
}
/// Variant that routes every vertex through the NV097 fixed pipeline.
pub fn fixed_xbe() -> Vec<u8> {
    make(Variant::Fixed)
}
/// A near-plane intersection test for both scalar and hardware clipping.
pub fn clipped_xbe() -> Vec<u8> {
    make(Variant::Clipped)
}
/// Exercise programmable window coordinates, normals and a pitched texture.
pub fn panels_xbe() -> Vec<u8> {
    make(Variant::Panels)
}
#[derive(Clone, Copy)]
enum Variant {
    Panels,
    Screen,
    Fixed,
    Clipped,
}
fn make(variant: Variant) -> Vec<u8> {
    let mut file = probe::xbe();
    if matches!(variant, Variant::Panels) {
        for y in 0..16 {
            for x in 0..16 {
                let color = if (x / 4 + y / 4) % 2 == 0 {
                    0xffffffff
                } else {
                    0xff183048
                };
                put(&mut file, 0x1c00 + 4 * (16 * y + x), color);
            }
        }
    }
    let stride = (Scene::frame(0, variant).len() * 4) as u32;
    let span = stride * FRAMES;
    for index in 0..FRAMES {
        let commands = Scene::frame(index, variant);
        assert_eq!(commands.len() * 4, stride as usize);
        for word in commands {
            file.extend(word.to_le_bytes());
        }
    }
    let size = file.len().next_multiple_of(4096);
    assert!(size + 0x10000 < COLOR as usize);
    file.resize(size, 0);
    put(&mut file, 0x10c, size as u32);
    for at in [0x408, 0x410] {
        put(&mut file, at, size as u32 - 4096);
    }
    put(&mut file, 0x208, 0x564b0003);
    file[0x20c..0x25c].fill(0);
    for (i, c) in b"Prism".iter().enumerate() {
        file[0x20c + 2 * i] = *c;
    }
    put(&mut file, 0x1808, 0x8000_0063); // KeDelayExecutionThread
    file[0x1820..0x1828].copy_from_slice(&(-166667i64).to_le_bytes());
    // Reuse only AvSetDisplayMode from the linear framebuffer fixture.
    put(&mut file, 0x1001, COLOR);
    let mut code = Vec::new();
    for (va, value) in [
        (RAMIN + 0x10, 0x97),
        (RAMIN + 0x20, 0x3d),
        (RAMIN + 0x24, 0x3ff_ffff),
        (RAMIN + 0x28, 0),
        (RAMIN + 0x100, 2),
        (RAMIN + 0x104, span - 1),
        (RAMIN + 0x108, 0x12000),
        (RAMIN + 0x1008, 1),
        (RAMIN + 0x100c, 0x8001_0001),
        (RAMIN + 0x1010, 2),
        (RAMIN + 0x1014, 0x8000_0002),
        (0xfd00_2210, 0x10),
        (0xfd00_2504, 1),
        (0xfd00_3204, 0x100),
        (0xfd00_322c, 0x10),
        (0xfd00_3250, 1),
        (0xfd00_3220, 1),
        (0xfd00_3200, 1),
    ] {
        write(&mut code, va, value);
    }
    let restart = code.len();
    code.extend([0x31, 0xdb]); // XOR EBX,EBX
    write(&mut code, 0xfd00_3220, 0);
    write(&mut code, 0xfd00_3244, 0);
    write(&mut code, 0xfd00_3240, 0);
    write(&mut code, 0xfd00_3220, 1);
    let submit = code.len();
    code.extend([0x81, 0xc3]);
    code.extend(stride.to_le_bytes());
    code.extend([0x89, 0x1d, 0x40, 0, 0x80, 0xfd]); // DMA_PUT
    code.extend([0x39, 0x1d, 0x44, 0, 0x80, 0xfd, 0x75, 0xf8]); // poll DMA_GET
    code.extend([
        0x68, 0x20, 0x18, 1, 0, 0x6a, 0, 0x6a, 0, 0xff, 0x15, 8, 0x18, 1, 0,
    ]);
    code.extend([0x81, 0xfb]);
    code.extend(span.to_le_bytes());
    code.extend([0x75, (submit as i32 - code.len() as i32 - 2) as u8]);
    code.extend([0xeb, (restart as i32 - code.len() as i32 - 2) as u8]);
    file[0x1024..0x1024 + code.len()].copy_from_slice(&code);
    file
}
pub fn xiso() -> Vec<u8> {
    probe::disc(&xbe())
}
