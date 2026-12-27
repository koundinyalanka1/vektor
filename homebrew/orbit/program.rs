//! Tiny independent encoder for the four MAC operations in Orbit's projection.
//! Operand selectors and component masks use NV097 order, with X in bit 3.
const XYZW: u32 = 0x1b;
const X: u32 = 0x00;
const Y: u32 = 0x55;
const Z: u32 = 0xaa;
const W: u32 = 0xff;
const fn r(index: u32, swizzle: u32) -> u32 {
    swizzle << 6 | index << 2 | 1
}
const fn v(swizzle: u32) -> u32 {
    swizzle << 6 | 2
}
const fn c(swizzle: u32) -> u32 {
    swizzle << 6 | 3
}
const fn temp(index: u32, mask: u32) -> u32 {
    mask << 24 | index << 20 | 0x7f8
}
const fn output(index: u32, mask: u32) -> u32 {
    0x700800 | mask << 12 | index << 3
}
const fn mac(op: u32, attr: u32, constant: u32, dest: u32, abc: [u32; 3]) -> [u32; 4] {
    let [a, b, c] = abc;
    [
        0,
        op << 21 | constant << 13 | attr << 9 | a >> 6,
        a << 26 | b << 11 | c >> 4,
        c << 28 | dest,
    ]
}

const MOV: u32 = 1;
const MUL: u32 = 2;
const ADD: u32 = 3;
const MAD: u32 = 4;
const UNUSED: u32 = v(XYZW);

// R0 and R1 compute the planet's tilt. R2 translates and rotates X.
// R3 converts signed distance to a positive 24-bit depth.
pub const PROJECTION: [[u32; 4]; 10] = [
    mac(MUL, 0, 96, temp(0, 12), [v(Y), c(XYZW), UNUSED]),
    mac(MAD, 0, 97, temp(1, 12), [v(Z), c(XYZW), r(0, XYZW)]),
    mac(MOV, 0, 99, temp(2, 15), [c(XYZW), UNUSED, UNUSED]),
    mac(MAD, 0, 98, temp(2, 12), [v(X), c(XYZW), r(2, XYZW)]),
    mac(MAD, 0, 100, output(0, 12), [r(1, X), c(XYZW), r(2, XYZW)]),
    mac(ADD, 0, 99, temp(3, 2), [r(1, Y), UNUSED, c(Z)]),
    mac(MUL, 0, 100, output(0, 2), [r(3, Z), c(Z), UNUSED]),
    mac(MOV, 0, 0, output(0, 1), [v(W), UNUSED, UNUSED]),
    mac(MOV, 3, 0, output(3, 15), [v(XYZW), UNUSED, UNUSED]),
    mac(MOV, 9, 0, output(9, 15) | 1, [v(XYZW), UNUSED, UNUSED]),
];
