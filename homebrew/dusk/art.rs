//! Offline pixel art for the guest's read-only disc. All math is integer.
#![forbid(unsafe_code)]
const W: i32 = 320;
const H: i32 = 240;
struct Scene(Vec<u32>);
fn mix(a: u32, b: u32, t: i32) -> u32 {
    let t = t.clamp(0, 256) as u32;
    let ch = |s: u32| (((a >> s & 255) * (256 - t) + (b >> s & 255) * t) >> 8) << s;
    ch(16) | ch(8) | ch(0)
}
fn noise(x: i32, y: i32) -> i32 {
    let mut z = (x as u32).wrapping_mul(0x4f1bbcdd) ^ (y as u32).wrapping_mul(0x65d200ce);
    z ^= z >> 16;
    z = z.wrapping_mul(0x7feb352d);
    ((z ^ (z >> 15)) & 255) as i32
}
impl Scene {
    fn dot(&mut self, x: i32, y: i32, color: u32) {
        if (0..W).contains(&x) && (0..H).contains(&y) {
            self.0[(y * W + x) as usize] = color
        }
    }
    fn line(&mut self, x: i32, y: i32, n: i32, color: u32) {
        for dx in 0..n {
            self.dot(x + dx, y, color)
        }
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        for dy in 0..h {
            self.line(x, y + dy, w, color)
        }
    }
    fn sky(&mut self) {
        for y in 0..=156 {
            for x in 0..W {
                let dx = x - 206;
                let dy = y - 113;
                let shade = (y + ((x ^ y) & 1)) / 3 * 3;
                let base = if shade < 62 {
                    mix(0x101535, 0x57408e, shade * 256 / 62)
                } else if shade < 105 {
                    mix(0x57408e, 0xf7798b, (shade - 62) * 256 / 43)
                } else {
                    mix(0xf7798b, 0xffbb75, (shade - 105) * 5)
                };
                let d = dx * dx + dy * dy;
                let mut color = mix(base, 0xffaa64, 165 - d / 54);
                if d < 32 * 32
                    && !matches!(y, 116 | 124 | 125 | 131 | 132 | 133 | 139 | 140 | 141 | 142)
                {
                    color = mix(0xfffcd1, 0xffbc64, (y - 87) * 5);
                }
                self.dot(x, y, color);
            }
        }
        for i in 0..165 {
            let x = noise(i, 4) * 5 / 4;
            let y = noise(i, 7) / 4;
            self.dot(x, y, mix(0x6d62ac, 0xffeed2, noise(i, 8)));
            if i % 31 == 0 {
                self.line(x - 1, y, 3, 0xa898dc);
                self.rect(x, y - 2, 1, 5, 0xbfb6f1);
                self.dot(x, y, 0xffffff)
            }
        }
        for (x, y, n) in [
            (7, 59, 55),
            (104, 80, 69),
            (15, 90, 42),
            (238, 64, 78),
            (228, 104, 50),
            (50, 72, 25),
            (115, 110, 78),
            (259, 86, 60),
        ] {
            let top = mix(0x473578, 0xc25685, (y - 45) * 3);
            for i in 0..n {
                let height = ((i.min(n - i) * 2).min(15) + noise((x + i) / 5, y) / 20) / 4;
                self.rect(x + i, y - height, 1, height, top);
            }
            self.line(x - 6, y, n + 14, mix(0xb775bc, 0xffb17a, (y - 46) * 4));
            self.line(x + n / 3, y + 3, n / 2, top);
        }
        // Three small offshore birds in silhouette.
        for (x, y) in [(145, 88), (155, 83), (162, 92)] {
            for i in -4i32..=4 {
                self.dot(x + i, y - (i.abs() + 1) / 2, 0x432c63)
            }
        }
    }
    fn coast(&mut self, points: &[(i32, i32)], color: u32, shadow: u32, bottom: i32, trees: bool) {
        for pair in points.windows(2) {
            let [(x, y), (x2, y2)] = [pair[0], pair[1]];
            for px in x..x2 {
                let top = y + (px - x) * (y2 - y) / (x2 - x) + noise(px / 3, y) % 3;
                let c = if y2 > y { color } else { shadow };
                self.rect(px, top, 1, bottom - top, c);
                if trees && px % 4 == 0 && bottom - top > 4 {
                    let h = noise(px, y) % 14 + 5;
                    self.rect(px, top - h, 1, h + 1, shadow);
                    for j in 1..h {
                        let r = (j + 2 * (j % 4)) / 5;
                        self.line(px - r, top - h + j, 2 * r + 1, shadow);
                    }
                }
            }
        }
    }
    fn lighthouse(&mut self) {
        // Keep the lamp at (132, 202) in the expanded framebuffer.
        self.rect(70, 121, 15, 11, 0xd4555a);
        for i in 0..6 {
            self.line(69 + i, 121 - i, 18 - 2 * i, 0x352249)
        }
        self.rect(79, 124, 3, 3, 0xffdb79);
        for y in 0..27 {
            let w = 5 + y / 11;
            let stripe = (7..13).contains(&y) || (20..24).contains(&y);
            self.line(
                66 - w,
                106 + y,
                w * 2 + 1,
                if stripe { 0xbc354d } else { 0xffbc8e },
            );
            self.line(
                66 - w,
                106 + y,
                w + 2,
                if stripe { 0x62204a } else { 0x88538d },
            );
            self.dot(66 + w, 106 + y, 0xffe297);
        }
        for dy in -13..=13 {
            for dx in -18..=18 {
                let alpha = 83 - (dx * dx / 3 + dy * dy / 2);
                let i = ((101 + dy) * W + 66 + dx) as usize;
                self.0[i] = mix(self.0[i], 0xffc37e, alpha);
            }
        }
        self.rect(61, 98, 11, 7, 0x352249);
        self.rect(63, 99, 7, 5, 0xff7854);
        self.rect(64, 100, 4, 3, 0xffefa5);
        self.rect(66, 90, 1, 6, 0x251c3c);
        for i in 0..6 {
            self.line(59 + i, 98 - i, 15 - i * 2, 0x2a2045)
        }
        self.rect(58, 104, 17, 2, 0x221c43);
        for x in [59, 62, 70, 73] {
            self.rect(x, 102, 1, 2, 0x221c43)
        }
        self.rect(65, 114, 2, 4, 0x362452);
        self.rect(64, 126, 4, 6, 0x362452);
    }
    fn water(&mut self) {
        for y in 156..H {
            for x in 0..W {
                let jitter = noise(x / 7, y);
                let shift = (noise(7, y) - 128) * (y - 140) / 650;
                let from = (x + shift).clamp(0, W - 1) + (311 - y) * W;
                let reflected = self.0[from as usize];
                let base = mix(0x74418e, 0x111737, (y - 156) * 3);
                let mut c = mix(base, reflected, 145 - (y - 156));
                let dx = (x - 206 + shift).abs();
                if dx < 28 + (y - 156) / 5 {
                    c = mix(c, 0xff8759, 184 - dx * 4);
                    if jitter > 112 && y % 3 == 0 {
                        c = mix(c, 0xffdd84, 265 - dx * 5 - (y - 156) * 2);
                    }
                }
                if jitter > 218 && y % 2 == 0 {
                    c = mix(c, 0xf18bb1, 50)
                }
                if jitter < 36 {
                    c = mix(c, 0x17234a, 91)
                }
                self.dot(x, y, c);
            }
        }
        for i in 0..210 {
            let y = 157 + noise(i, 13) % 81;
            let x = noise(i, 21) * 5 / 4;
            let c = if (x - 206).abs() < 33 {
                0xffbf79
            } else if i % 3 == 0 {
                0xc476b0
            } else {
                0x473269
            };
            self.line(x, y, 2 + noise(i, 23) % 10, c)
        }
    }
}
pub fn render() -> Vec<u8> {
    let mut s = Scene(vec![0; (W * H) as usize]);
    s.sky();
    s.coast(
        &[
            (0, 100),
            (44, 110),
            (67, 120),
            (98, 113),
            (105, 117),
            (131, 99),
            (155, 114),
            (164, 112),
            (199, 137),
            (230, 126),
            (260, 99),
            (269, 102),
            (293, 89),
            (320, 103),
        ],
        0x9e578c,
        0x71498b,
        156,
        false,
    );
    s.coast(
        &[
            (0, 120),
            (73, 143),
            (140, 122),
            (179, 144),
            (210, 149),
            (254, 134),
            (285, 111),
            (320, 122),
        ],
        0x533576,
        0x432e70,
        156,
        false,
    );
    s.coast(
        &[
            (0, 117),
            (33, 136),
            (85, 139),
            (121, 152),
            (177, 157),
            (257, 154),
            (284, 138),
            (320, 131),
        ],
        0x32255a,
        0x2c2655,
        156,
        true,
    );
    s.coast(
        &[
            (0, 91),
            (29, 124),
            (62, 128),
            (83, 130),
            (105, 148),
            (138, 155),
            (215, 164),
            (258, 152),
            (292, 143),
            (320, 120),
        ],
        0x211a43,
        0x191839,
        156,
        true,
    );
    s.coast(
        &[(45, 136), (61, 129), (82, 129), (97, 146)],
        0x211a43,
        0x191839,
        155,
        false,
    );
    s.lighthouse();
    for i in 0..67 {
        let x = noise(i, 2) / 2;
        let y = 147 + (noise(i, 5) % 6);
        if x < 95 {
            s.line(
                x,
                y,
                1 + i % 2,
                if i % 2 == 0 { 0xff9a5f } else { 0xffca8e },
            )
        }
    }
    s.water();
    s.coast(
        &[
            (0, 178),
            (25, 212),
            (65, 224),
            (78, 222),
            (115, 235),
            (143, 244),
            (235, 242),
            (249, 230),
            (264, 234),
            (286, 211),
            (308, 206),
            (320, 187),
        ],
        0x16162d,
        0x101329,
        240,
        true,
    );
    let mut raw = Vec::with_capacity(640 * 480 * 4);
    for row in s.0.chunks_exact(W as usize) {
        for _ in 0..2 {
            for pixel in row {
                raw.extend_from_slice(&pixel.to_le_bytes());
                raw.extend_from_slice(&pixel.to_le_bytes());
            }
        }
    }
    raw
}
