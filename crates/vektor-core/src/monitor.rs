//! A controller monitor rendered entirely through the software frame callback.
use vektor_common::{Fault, HEIGHT, Pad, WIDTH};
const BG: u32 = 0x0b111b;
const PANEL: u32 = 0x121e2c;
const LINE: u32 = 0x293b4e;
const WHITE: u32 = 0xecf4fa;
const DIM: u32 = 0x95aabe;
const GREEN: u32 = 0x61f1bb;
const ORANGE: u32 = 0xffac63;

struct Canvas<'a>(&'a mut [u32]);
impl Canvas<'_> {
    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: u32) {
        for j in y..(y + h).min(HEIGHT) {
            if x < WIDTH {
                self.0[j * WIDTH + x..j * WIDTH + (x + w).min(WIDTH)].fill(c);
            }
        }
    }
    fn disc(&mut self, x: usize, y: usize, r: i32, c: u32) {
        for dy in -r..=r {
            let dx = ((r * r - dy * dy) as f32).sqrt() as usize;
            self.rect(x - dx, (y as i32 + dy) as usize, 2 * dx + 1, 1, c);
        }
    }
    fn text(&mut self, x: usize, y: usize, s: &str, scale: usize, c: u32) {
        for (i, b) in s.bytes().enumerate() {
            for (column, mut bits) in glyph(b.to_ascii_uppercase()).into_iter().enumerate() {
                for j in 0..7 {
                    if bits & 1 != 0 {
                        self.rect(x + (i * 6 + column) * scale, y + j * scale, scale, scale, c)
                    }
                    bits >>= 1;
                }
            }
        }
    }
    fn header(&mut self) {
        self.0.fill(BG);
        for row in 0..28 {
            self.rect(26 + row / 2, 23 + row, 9, 1, GREEN);
            self.rect(54 - row / 2, 23 + row, 9, 1, GREEN);
        }
        self.text(76, 27, "VEKTOR", 3, WHITE);
        self.rect(201, 24, 1, 26, LINE);
    }
}

pub fn render(video: &mut [u32], pad: Pad, frame: u64, mb: usize) {
    let mut c = Canvas(video);
    c.header();
    c.text(223, 31, "RETROPAD 01", 2, DIM);
    c.disc(546, 37, 4, GREEN);
    c.text(562, 31, "LIVE", 2, GREEN);
    c.rect(26, 72, 588, 1, LINE);
    for i in 0..2 {
        let x = 26 + i * 199;
        c.rect(x, 94, 190, 190, PANEL);
        c.text(
            x + 14,
            108,
            if i == 0 { "LEFT STICK" } else { "RIGHT STICK" },
            1,
            DIM,
        );
        let (cx, cy) = (x + 95, 191);
        c.disc(cx, cy, 58, LINE);
        c.disc(cx, cy, 56, BG);
        c.rect(cx - 56, cy, 113, 1, LINE);
        c.rect(cx, cy - 56, 1, 113, LINE);
        let [u, v] = [pad.axes[i * 2] as i32, pad.axes[i * 2 + 1] as i32];
        let color = if i == 0 { GREEN } else { ORANGE };
        let tx = (cx as i32 + u * 48 / 32768) as usize;
        let ty = (cy as i32 + v * 48 / 32768) as usize;
        if pad.down(14 + i as u8) {
            c.disc(tx, ty, 12, WHITE)
        }
        c.disc(tx, ty, 7, color);
        c.text(x + 32, 263, &format!("X {u:+06}   Y {v:+06}"), 1, color);
    }
    c.rect(424, 94, 190, 190, PANEL);
    c.text(438, 108, "TRIGGERS", 1, DIM);
    for i in 0..2 {
        let y = 141 + i * 70;
        let level = pad.xid()[10 + i];
        let color = if i == 0 { GREEN } else { ORANGE };
        c.text(438, y, if i == 0 { "L2" } else { "R2" }, 2, WHITE);
        c.text(566, y, &format!("{level:03}"), 2, color);
        c.rect(438, y + 24, 162, 14, LINE);
        c.rect(438, y + 24, 162 * level as usize / 255, 14, color);
    }
    let labels = [
        "UP", "DOWN", "LEFT", "RIGHT", "BACK", "START", "L3", "R3", "A", "B", "X", "Y", "BLACK",
        "WHITE", "L2", "R2",
    ];
    for (i, id) in [4, 5, 6, 7, 2, 3, 14, 15, 8, 0, 9, 1, 10, 11, 12, 13]
        .into_iter()
        .enumerate()
    {
        let x = 26 + (i % 8) * 74;
        let y = 302 + (i / 8) * 49;
        let active = pad.down(id);
        c.rect(x, y, 70, 44, if active { GREEN } else { PANEL });
        c.text(
            x + 36 - labels[i].len() * 6,
            y + 15,
            labels[i],
            2,
            if active { BG } else { WHITE },
        );
    }
    c.rect(26, 417, 588, 1, LINE);
    c.text(
        26,
        441,
        &format!("{mb} MB   /   640 X 480   /   60 HZ   /   48 KHZ"),
        1,
        DIM,
    );
    c.text(
        491,
        441,
        &format!("FRAME  {:08}", frame % 100000000),
        1,
        GREEN,
    );
    c.rect(26, 466, 588, 2, LINE);
    c.rect(26 + (frame % 120) as usize * 560 / 119, 466, 28, 2, GREEN);
}
pub fn fault(video: &mut [u32], eip: u32, fault: Fault) {
    let mut c = Canvas(video);
    c.header();
    c.text(223, 31, "GUEST STOPPED", 2, ORANGE);
    c.text(26, 100, &format!("EIP  {eip:08X}"), 2, WHITE);
    for (i, s) in format!("{fault}")
        .as_bytes()
        .chunks(48)
        .take(10)
        .enumerate()
    {
        c.text(26, 144 + i * 24, &String::from_utf8_lossy(s), 2, DIM);
    }
}
fn glyph(b: u8) -> [u8; 5] {
    match b {
        b'A' => [126, 9, 9, 9, 126],
        b'B' => [127, 73, 73, 73, 54],
        b'C' => [62, 65, 65, 65, 34],
        b'D' => [127, 65, 65, 34, 28],
        b'E' => [127, 73, 73, 73, 65],
        b'F' => [127, 9, 9, 9, 1],
        b'G' => [62, 65, 73, 73, 122],
        b'H' => [127, 8, 8, 8, 127],
        b'I' => [65, 65, 127, 65, 65],
        b'J' => [32, 64, 64, 64, 63],
        b'K' => [127, 8, 20, 34, 65],
        b'L' => [127, 64, 64, 64, 64],
        b'M' => [127, 2, 12, 2, 127],
        b'N' => [127, 4, 8, 16, 127],
        b'O' => [62, 65, 65, 65, 62],
        b'P' => [127, 9, 9, 9, 6],
        b'Q' => [62, 65, 81, 33, 94],
        b'R' => [127, 9, 25, 41, 70],
        b'S' => [38, 73, 73, 73, 50],
        b'T' => [1, 1, 127, 1, 1],
        b'U' => [63, 64, 64, 64, 63],
        b'V' => [31, 32, 64, 32, 31],
        b'W' => [127, 32, 24, 32, 127],
        b'X' => [99, 20, 8, 20, 99],
        b'Y' => [7, 8, 112, 8, 7],
        b'Z' => [97, 81, 73, 69, 67],
        b'0' => [62, 81, 73, 69, 62],
        b'1' => [0, 66, 127, 64, 0],
        b'2' => [98, 81, 73, 73, 70],
        b'3' => [34, 65, 73, 73, 54],
        b'4' => [24, 20, 18, 127, 16],
        b'5' => [39, 69, 69, 69, 57],
        b'6' => [62, 73, 73, 73, 50],
        b'7' => [1, 113, 9, 5, 3],
        b'8' => [54, 73, 73, 73, 54],
        b'9' => [38, 73, 73, 73, 62],
        b'/' => [32, 16, 8, 4, 2],
        b'+' => [8, 8, 62, 8, 8],
        b'-' => [8; 5],
        b'(' => [0, 28, 34, 65, 0],
        b')' => [0, 65, 34, 28, 0],
        b':' => [0, 0, 36, 0, 0],
        _ => [0; 5],
    }
}
