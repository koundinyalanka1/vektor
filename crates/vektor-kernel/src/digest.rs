//! XcSHA* implements the original SHA-1 digest API (FIPS 180-4, section 6.1).
//! The 116-byte opaque context lives entirely in guest RAM. No native
//! pointers, global state or allocations proportional to the input size.
use super::*;

struct Context {
    words: [u32; 5],
    bits: u64,
    pending: [u8; 64],
}
impl Context {
    fn new() -> Self {
        Self {
            words: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
            bits: 0,
            pending: [0; 64],
        }
    }
    fn load(mem: &XboxMemory, ptr: u32) -> GuestResult<Self> {
        let mut data = [0; 116];
        mem.copy_from_guest(ptr, &mut data)?;
        Ok(Self {
            words: std::array::from_fn(|i| {
                u32::from_le_bytes(data[24 + i * 4..28 + i * 4].try_into().unwrap())
            }),
            bits: u64::from_le_bytes(data[44..52].try_into().unwrap()),
            pending: data[52..].try_into().unwrap(),
        })
    }
    fn store(self, mem: &mut XboxMemory, ptr: u32) -> GuestResult<()> {
        let mut data = [0; 116];
        data[24..44].copy_from_slice(self.words.map(u32::to_le_bytes).as_flattened());
        data[44..52].copy_from_slice(&self.bits.to_le_bytes());
        data[52..].copy_from_slice(&self.pending);
        mem.copy_to_guest(ptr, &data)
    }
    fn block(&mut self) {
        let mut w = [0u32; 80];
        for (out, bytes) in w.iter_mut().zip(self.pending.chunks_exact(4)) {
            *out = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.words;
        for (i, word) in w.into_iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (c & d) | (b & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (sum, word) in self.words.iter_mut().zip([a, b, c, d, e]) {
            *sum = sum.wrapping_add(word);
        }
    }
    fn update(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let off = (self.bits >> 3) as usize & 63;
            let n = (64 - off).min(bytes.len());
            self.pending[off..off + n].copy_from_slice(&bytes[..n]);
            self.bits = self.bits.wrapping_add(n as u64 * 8);
            bytes = &bytes[n..];
            if off + n == 64 {
                self.block();
            }
        }
    }
    fn finish(mut self) -> [[u8; 4]; 5] {
        let len = self.bits.to_be_bytes();
        let mut pad = [0; 64];
        pad[0] = 128;
        let off = (self.bits >> 3) as usize & 63;
        self.update(&pad[..if off < 56 { 56 - off } else { 120 - off }]);
        self.update(&len);
        self.words.map(u32::to_be_bytes)
    }
}

pub(super) fn call(mem: &mut XboxMemory, ordinal: u16, params: &[u32]) -> GuestResult<u32> {
    let ptr = params[0];
    match ordinal {
        335 => Context::new().store(mem, ptr)?,
        336 => {
            let (mut src, mut len) = (params[1], params[2] as usize);
            let mut ctx = Context::load(mem, ptr)?;
            mem.validate(ptr, 116, true)?;
            mem.validate(src, len, false)?;
            let mut bytes = [0; 4096];
            while len != 0 {
                let n = bytes.len().min(len);
                mem.copy_from_guest(src, &mut bytes[..n])?;
                ctx.update(&bytes[..n]);
                src = src.wrapping_add(n as u32);
                len -= n;
            }
            ctx.store(mem, ptr)?;
        }
        337 => {
            let result = Context::load(mem, ptr)?.finish();
            mem.copy_to_guest(params[1], result.as_flattened())?;
        }
        _ => return Err(Fault::Ordinal(ordinal)),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;
    #[test]
    fn published_vectors_through_guest_memory() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let ctx = KERNEL + 4090;
        let data = KERNEL + 8190;
        let out = KERNEL + 300;
        for (message, repeats, expected) in [
            (&b""[..], 1, "da39a3ee5e6b4b0d3255bfef95601890afd80709"),
            (&b"abc"[..], 1, "a9993e364706816aba3e25717850c26c9cd0d89d"),
            (
                &b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"[..],
                1,
                "84983e441c3bd26ebaae4aa1f95129e5e54670f1",
            ),
            (
                &[b'a'; 10000][..],
                100,
                "34aa973cd4c4daa4f61eeb2bdbad27316534016f",
            ),
        ] {
            mem.write_word(ctx + 116, 0xaabbccdd).unwrap();
            call(&mut mem, 335, &[ctx]).unwrap();
            call(&mut mem, 336, &[ctx, 0, 0]).unwrap();
            mem.copy_to_guest(data, message).unwrap();
            for _ in 0..repeats {
                let split = message.len().min(3) as u32;
                call(&mut mem, 336, &[ctx, data, split]).unwrap();
                call(
                    &mut mem,
                    336,
                    &[ctx, data + split, message.len() as u32 - split],
                )
                .unwrap();
            }
            for _ in 0..2 {
                call(&mut mem, 337, &[ctx, out]).unwrap();
                let mut bytes = [0; 20];
                mem.copy_from_guest(out, &mut bytes).unwrap();
                for (i, byte) in bytes.into_iter().enumerate() {
                    assert_eq!(format!("{byte:02x}"), &expected[2 * i..2 * i + 2]);
                }
            }
            assert_eq!(mem.read_word(ctx + 116), Ok(0xaabbccdd));
        }
    }
    #[test]
    fn invalid_update_does_not_publish_partial_context() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let ptr = KERNEL + 1000;
        call(&mut mem, 335, &[ptr]).unwrap();
        let mut before = [0; 116];
        mem.copy_from_guest(ptr, &mut before).unwrap();
        assert!(call(&mut mem, 336, &[ptr, KERNEL + 0x4000000 - 4096, 4100]).is_err());
        let mut after = [0; 116];
        mem.copy_from_guest(ptr, &mut after).unwrap();
        assert_eq!(before, after);
    }
}
