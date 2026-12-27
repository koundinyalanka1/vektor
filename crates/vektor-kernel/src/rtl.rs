//! HLE RTL services. Lengths in ANSI_STRING and UNICODE_STRING are bytes.
//! Read complete sources before publishing writes, including aliased buffers.
mod format;
use super::{INVALID, KernelState, NO_MEMORY};
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

const TOO_SMALL: u32 = 0xc0000023;
const OVERFLOW: u32 = 0x80000005;
const STRING_TAG: u32 = u32::from_le_bytes(*b"Strg");

fn read(mem: &XboxMemory, ptr: u32, len: usize) -> GuestResult<Vec<u8>> {
    if len > mem.ram().len() {
        return Err(Fault::Read(ptr));
    }
    mem.validate(ptr, len, false)?;
    let mut data = vec![0; len];
    mem.copy_from_guest(ptr, &mut data)?;
    Ok(data)
}
fn terminated(mem: &XboxMemory, p: u32, unit: usize) -> GuestResult<Vec<u8>> {
    let mut value = Vec::new();
    if p == 0 {
        return Ok(value);
    }
    let mut bytes = [0; 2];
    while value.len() + unit <= u16::MAX as usize {
        let cursor = p.checked_add(value.len() as u32).ok_or(Fault::Read(p))?;
        mem.copy_from_guest(cursor, &mut bytes[..unit])?;
        if bytes == [0, 0] {
            return Ok(value);
        }
        value.extend_from_slice(&bytes[..unit]);
    }
    Err(Fault::Unsupported("oversized RTL string"))
}
#[derive(Default)]
struct Counted {
    len: usize,
    cap: usize,
    ptr: u32,
}
impl Counted {
    fn at(mem: &XboxMemory, p: u32) -> GuestResult<Self> {
        let mut data = [0; 8];
        mem.copy_from_guest(p, &mut data)?;
        Ok(Self {
            len: u16::from_le_bytes([data[0], data[1]]) as usize,
            cap: u16::from_le_bytes([data[2], data[3]]) as usize,
            ptr: u32::from_le_bytes([data[4], data[5], data[6], data[7]]),
        })
    }
    fn save(&self, mem: &mut XboxMemory, p: u32) -> GuestResult<()> {
        let mut data = [0; 8];
        data[..2].copy_from_slice(&(self.len as u16).to_le_bytes());
        data[2..4].copy_from_slice(&(self.cap as u16).to_le_bytes());
        data[4..].copy_from_slice(&self.ptr.to_le_bytes());
        mem.copy_to_guest(p, &data)
    }
    fn data(&self, mem: &XboxMemory, unit: usize) -> GuestResult<Vec<u8>> {
        if self.len > self.cap || self.len % unit != 0 {
            return Err(Fault::Unsupported("invalid counted string"));
        }
        read(mem, self.ptr, self.len)
    }
    fn put(&mut self, mem: &mut XboxMemory, p: u32, data: &[u8], nul: usize) -> GuestResult<()> {
        let size = data.len() + if data.len() + nul <= self.cap { nul } else { 0 };
        if size > self.cap {
            return Err(Fault::Write(self.ptr));
        }
        mem.validate(p, 8, true)?;
        mem.validate(self.ptr, size, true)?;
        mem.copy_to_guest(self.ptr, data)?;
        if size > data.len() {
            mem.copy_to_guest(self.ptr.wrapping_add(data.len() as u32), &[0; 2][..nul])?;
        }
        self.len = data.len();
        self.save(mem, p)
    }
}
fn character(c: u16, upper: bool) -> u16 {
    let Some(ch) = char::from_u32(c.into()) else {
        return c;
    };
    fn one(mut chars: impl Iterator<Item = char>, old: u16) -> u16 {
        let first = chars.next().and_then(|v| u16::try_from(u32::from(v)).ok());
        if chars.next().is_some() {
            old
        } else {
            first.unwrap_or(old)
        }
    }
    if upper {
        one(ch.to_uppercase(), c)
    } else {
        one(ch.to_lowercase(), c)
    }
}
fn units(data: &[u8], size: usize) -> impl Iterator<Item = u16> + '_ {
    data.chunks_exact(size).map(move |v| {
        if size == 2 {
            u16::from_le_bytes([v[0], v[1]])
        } else {
            u16::from(v[0])
        }
    })
}
fn convert(data: &[u8], from: usize, to: usize, case: Option<bool>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(data.len() / from * to);
    for unit in units(data, from) {
        let c = case.map_or(unit, |upper| character(unit, upper));
        if to == 2 {
            bytes.extend(c.to_le_bytes())
        } else {
            bytes.push(u8::try_from(c).unwrap_or(b'?'))
        }
    }
    bytes
}
fn compare(a: &[u8], b: &[u8], unit: usize, ignore: bool) -> u32 {
    for (x, y) in units(a, unit).zip(units(b, unit)) {
        let (x, y) = if ignore {
            (character(x, true), character(y, true))
        } else {
            (x, y)
        };
        if x != y {
            return u32::from(x).wrapping_sub(u32::from(y));
        }
    }
    (a.len() as u32).wrapping_sub(b.len() as u32)
}
fn memory(n: u16, a: &[u32], mem: &mut XboxMemory) -> GuestResult<u32> {
    let (dst, src) = (a[0], a[1]);
    let len = if matches!(n, 268 | 298) { a[2] } else { a[1] } as usize;
    if len == 0 {
        return Ok(0);
    }
    let fill = match n {
        284 => [a[2] as u8; 4],
        320 => [0; 4],
        _ => a[2].to_le_bytes(),
    };
    if matches!(n, 269 | 285) && ((dst as usize | len) & 3 != 0) {
        return Ok(0);
    }
    if n == 298 {
        mem.validate(dst, len, true)?;
        let bytes = read(mem, src, len)?;
        mem.copy_to_guest(dst, &bytes)?;
        return Ok(0);
    }
    let writing = matches!(n, 284 | 285 | 320);
    mem.validate(dst, len, writing)?;
    if n == 268 {
        mem.validate(src, len, false)?;
    }
    let mut left = [0u8; 4096];
    let mut right = [0u8; 4096];
    for word in right.chunks_exact_mut(4) {
        word.copy_from_slice(&fill)
    }
    for i in (0..len).step_by(4096) {
        let count = (len - i).min(4096);
        if writing {
            mem.copy_to_guest(dst + i as u32, &right[..count])?;
            continue;
        }
        mem.copy_from_guest(dst + i as u32, &mut left[..count])?;
        if n == 268 {
            mem.copy_from_guest(src + i as u32, &mut right[..count])?;
        }
        if let Some(d) = left[..count].iter().zip(&right).position(|(x, y)| x != y) {
            return Ok((i + if n == 269 { d & !3 } else { d }) as u32);
        }
    }
    Ok(if writing { 0 } else { len as u32 })
}
fn parse(mut s: &[u8], mut radix: u32) -> Option<u32> {
    if !matches!(radix, 0 | 2 | 8 | 10 | 16) {
        return None;
    }
    while s.first().is_some_and(|b| *b <= 32) {
        s = &s[1..]
    }
    let negative = s.first() == Some(&b'-');
    if matches!(s.first(), Some(b'-' | b'+')) {
        s = &s[1..]
    }
    if radix == 0 {
        radix = 10;
        if let [b'0', prefix, ..] = s {
            let base = match prefix.to_ascii_lowercase() {
                b'x' => 16,
                b'b' => 2,
                b'o' => 8,
                _ => 0,
            };
            if base > 0 {
                radix = base;
                s = &s[2..]
            }
        }
    }
    let mut value = 0u32;
    for digit in s.iter().map_while(|&b| char::from(b).to_digit(radix)) {
        value = value.wrapping_mul(radix).wrapping_add(digit)
    }
    Some(if negative {
        value.wrapping_neg()
    } else {
        value
    })
}
fn digits(value: u32, base: u32) -> Option<Vec<u8>> {
    Some(
        match base {
            0 | 10 => value.to_string(),
            2 => format!("{value:b}"),
            8 => format!("{value:o}"),
            16 => format!("{value:X}"),
            _ => return None,
        }
        .into_bytes(),
    )
}

impl KernelState {
    fn string_convert(&mut self, n: u16, a: &[u32], mem: &mut XboxMemory) -> GuestResult<u32> {
        let from = if n == 260 { 1 } else { 2 };
        let to = if n == 308 { 1 } else { 2 };
        let source = if n == 274 {
            terminated(mem, a[1], 2)?
        } else {
            Counted::at(mem, a[1])?.data(mem, from)?
        };
        let case = match n {
            276 => Some(false),
            314 => Some(true),
            _ => None,
        };
        let mut data = convert(&source, from, to, case);
        let nul = if case.is_none() { to } else { 0 };
        let cap = data.len() + nul;
        if cap > 65535 {
            return Ok(if n == 274 { 0 } else { INVALID });
        }
        mem.validate(a[0], 8, true)?;
        let allocate = n == 274 || a[2] as u8 != 0;
        let mut dest = if allocate {
            let Some(ptr) = self.memory.pool(cap as u32, STRING_TAG) else {
                return Ok(if n == 274 { 0 } else { NO_MEMORY });
            };
            Counted { len: 0, cap, ptr }
        } else {
            Counted::at(mem, a[0])?
        };
        let mut status = u32::from(n == 274);
        if cap > dest.cap {
            if n != 308 || dest.cap == 0 {
                return Ok(OVERFLOW);
            }
            data.truncate(dest.cap - 1);
            status = OVERFLOW;
        }
        if let Err(e) = dest.put(mem, a[0], &data, nul) {
            if allocate {
                self.memory.free_pool(dest.ptr);
            }
            return Err(e);
        }
        Ok(status)
    }
    pub(super) fn rtl(&mut self, n: u16, a: &[u32], mem: &mut XboxMemory) -> GuestResult<u32> {
        let p = a[0];
        let q = a[1];
        match n {
            268 | 269 | 284 | 285 | 298 | 320 => return memory(n, a, mem),
            260 | 274 | 276 | 308 | 314 => return self.string_convert(n, a, mem),
            261..=263 | 272 | 273 | 317 => {
                let unit = if matches!(n, 261 | 272 | 317) { 1 } else { 2 };
                let mut dest = Counted::at(mem, p)?;
                let mut data = if q == 0 {
                    Vec::new()
                } else if n == 263 {
                    terminated(mem, q, unit)?
                } else {
                    Counted::at(mem, q)?.data(mem, unit)?
                };
                if n <= 263 {
                    let mut bytes = dest.data(mem, unit)?;
                    if bytes.len() + data.len() > dest.cap {
                        return Ok(TOO_SMALL);
                    }
                    bytes.extend(data);
                    data = bytes;
                } else {
                    data.truncate(dest.cap / unit * unit);
                    if n == 317 {
                        data.make_ascii_uppercase();
                    }
                }
                dest.put(mem, p, &data, if unit == 2 { 2 } else { 0 })?;
            }
            270 | 271 | 279 | 280 => {
                let unit = if matches!(n, 271 | 280) { 2 } else { 1 };
                let left = Counted::at(mem, p)?.data(mem, unit)?;
                let right = Counted::at(mem, q)?.data(mem, unit)?;
                let cmp = compare(&left, &right, unit, a[2] as u8 != 0);
                return Ok(if n >= 279 { u32::from(cmp == 0) } else { cmp });
            }
            275 | 313 => return Ok(character(p as u16, n == 313).into()),
            296 | 316 => {
                return Ok(u32::from(if n == 296 {
                    (p as u8).to_ascii_lowercase()
                } else {
                    (p as u8).to_ascii_uppercase()
                }));
            }
            286 | 287 => {
                let value = Counted::at(mem, p)?;
                mem.validate(p, 8, true)?;
                if value.ptr != 0 && !self.memory.free_pool(value.ptr) {
                    return Err(Fault::Write(value.ptr));
                }
                Counted::default().save(mem, p)?;
            }
            289 | 290 => {
                let unit = if n == 289 { 1 } else { 2 };
                let len = terminated(mem, q, unit)?.len();
                let cap = if q == 0 { 0 } else { len + unit };
                Counted { len, cap, ptr: q }.save(mem, p)?;
            }
            267 | 309 => {
                let data = if n == 267 {
                    terminated(mem, p, 1)?
                } else {
                    convert(&Counted::at(mem, p)?.data(mem, 2)?, 2, 1, None)
                };
                let Some(value) = parse(&data, q) else {
                    return Ok(INVALID);
                };
                mem.write_word(a[2], value)?;
            }
            292 | 293 => {
                let Some(mut data) = digits(p, q) else {
                    return Ok(INVALID);
                };
                if n == 292 {
                    if data.len() > a[2] as usize {
                        return Ok(OVERFLOW);
                    }
                    if data.len() < (a[2] as usize) {
                        data.push(0);
                    }
                    mem.copy_to_guest(a[3], &data)?;
                } else {
                    let mut dest = Counted::at(mem, a[2])?;
                    let wide = convert(&data, 1, 2, None);
                    if wide.len() > dest.cap {
                        return Ok(OVERFLOW);
                    }
                    dest.put(mem, a[2], &wide, 2)?;
                }
            }
            297 => {
                let mut mask = mem.read_word(p)?;
                for i in 0..4 {
                    if mask & (0x80000000 >> i) != 0 {
                        mask |= mem.read_word(q.wrapping_add(i * 4))?;
                    }
                }
                mem.write_word(p, mask & 0x0fffffff)?;
            }
            299 | 310 | 315 => {
                let (from, to) = if n == 299 { (1, 2) } else { (2, 1) };
                let len = (a[4] as usize / from).min(q as usize / to);
                let data = read(mem, a[3], len * from)?;
                let result = convert(&data, from, to, (n == 315).then_some(true));
                if a[2] != 0 {
                    mem.validate(a[2], 4, true)?;
                }
                mem.copy_to_guest(p, &result)?;
                if a[2] != 0 {
                    mem.write_word(a[2], result.len() as u32)?;
                }
            }
            300 | 311 => {
                let Some(len) = (if n == 300 {
                    a[2].checked_mul(2)
                } else {
                    Some(a[2] / 2)
                }) else {
                    return Ok(INVALID);
                };
                mem.write_word(p, len)?;
            }
            307 => return Ok(p.swap_bytes()),
            318 => return Ok(u32::from((p as u16).swap_bytes())),
            _ => return Err(Fault::Ordinal(n)),
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EAX, ECX, EDX, ESP, EXPORTS, Effect, KERNEL, X86Cpu};
    use vektor_common::RamSize;
    const P: u32 = KERNEL + 0x5100;
    const Q: u32 = P + 8;
    const BUF: u32 = P + 128;

    fn machine() -> (KernelState, XboxMemory) {
        (
            KernelState::boot(X86Cpu::new(0, KERNEL + 0x4000), 0x20000, 0x40000),
            XboxMemory::new(RamSize::Retail),
        )
    }
    fn call(k: &mut KernelState, m: &mut XboxMemory, n: u16, params: &[u32]) -> u64 {
        let mut t = k.scheduler.next(0).unwrap();
        let sp = KERNEL + 0x4000;
        t.cpu.gpr[ESP] = sp;
        t.cpu.gpr[EDX] = 0;
        m.write_word(sp, 0x12345).unwrap();
        let fast = matches!(n, 307 | 318);
        assert_eq!(EXPORTS[n as usize].unwrap().words, params.len());
        for (i, &v) in params.iter().enumerate() {
            if fast {
                t.cpu.gpr[ECX] = v;
            } else {
                m.write_word(sp + 4 + 4 * i as u32, v).unwrap();
            }
        }
        assert_eq!(k.dispatch(n, &mut t, m), Ok(Effect::Continue));
        assert_eq!(t.cpu.eip, 0x12345);
        assert_eq!(
            t.cpu.gpr[ESP],
            sp + 4 + if fast { 0 } else { params.len() as u32 * 4 }
        );
        let result = u64::from(t.cpu.gpr[EAX]) | (u64::from(t.cpu.gpr[EDX]) << 32);
        k.scheduler.enqueue(t);
        result
    }
    #[test]
    fn pool_owned_counted_strings_append_case_and_release() {
        let (mut k, mut m) = machine();
        m.copy_to_guest(BUF, b"Vektor\0").unwrap();
        call(&mut k, &mut m, 289, &[P, BUF]);
        assert_eq!(m.read_word(P), Ok(0x00070006));
        assert_eq!(call(&mut k, &mut m, 260, &[Q, P, 1]), 0);
        let addr = m.read_word(Q + 4).unwrap();
        assert_eq!(call(&mut k, &mut m, 23, &[addr]), 32);
        let wide = read(&m, addr, 14).unwrap();
        assert_eq!(wide, b"V\0e\0k\0t\0o\0r\0\0\0");
        assert_eq!(call(&mut k, &mut m, 262, &[Q, Q]), u64::from(TOO_SMALL));
        assert_eq!(wide, read(&m, addr, 14).unwrap());
        assert_eq!(call(&mut k, &mut m, 314, &[P, Q, 1]), 0);
        assert_eq!(call(&mut k, &mut m, 280, &[P, Q, 1]), 1);
        assert_eq!(call(&mut k, &mut m, 280, &[P, Q, 0]), 0);
        for p in [P, Q] {
            call(&mut k, &mut m, 287, &[p]);
            assert_eq!(m.read_word(p + 4), Ok(0));
        }
        let reused = call(&mut k, &mut m, 15, &[12, 1234]) as u32;
        assert_eq!(reused, addr);
        call(&mut k, &mut m, 17, &[reused]);
    }
    #[test]
    fn rtl_memory_overlap_prefix_comparison_and_fault_atomicity() {
        let (mut k, mut m) = machine();
        m.copy_to_guest(BUF, b"12345678").unwrap();
        call(&mut k, &mut m, 298, &[BUF + 2, BUF, 6]);
        assert_eq!(read(&m, BUF, 8).unwrap(), b"12123456");
        call(&mut k, &mut m, 285, &[P, 12, 0x87654321]);
        assert_eq!(call(&mut k, &mut m, 269, &[P, 12, 0x87654321]), 12);
        call(&mut k, &mut m, 284, &[P + 6, 1, 99]);
        assert_eq!(call(&mut k, &mut m, 268, &[P, P + 4, 4]), 2);
        assert_eq!(call(&mut k, &mut m, 269, &[P, 12, 0x87654321]), 4);
        let end = KERNEL + m.ram().len() as u32 - 4;
        m.write_word(end, 0xdeadbeef).unwrap();
        assert!(memory(320, &[end, 16, 0], &mut m).is_err());
        assert_eq!(m.read_word(end), Ok(0xdeadbeef));
        assert!(memory(298, &[P, end, 8], &mut m).is_err());
        assert_eq!(m.read_word(P), Ok(0x87654321));
    }
    #[test]
    fn conversions_round_trip_small_and_large_unsigned_integers() {
        let (mut k, mut m) = machine();
        for base in [2, 8, 10, 16] {
            for n in [0, 12345, u32::MAX] {
                assert_eq!(call(&mut k, &mut m, 292, &[n, base, 33, BUF]), 0);
                assert_eq!(call(&mut k, &mut m, 267, &[BUF, base, P]), 0);
                assert_eq!(m.read_word(P), Ok(n));
                m.write_word(Q, 66 << 16).unwrap();
                m.write_word(Q + 4, BUF).unwrap();
                assert_eq!(call(&mut k, &mut m, 293, &[n, base, Q]), 0);
                assert_eq!(call(&mut k, &mut m, 309, &[Q, base, P]), 0);
                assert_eq!(m.read_word(P), Ok(n));
            }
        }
        assert_eq!(parse(b" -0x2a!", 0), Some(0u32.wrapping_sub(42)));
        assert_eq!(parse(b"0b1011", 0), Some(11));
        assert_eq!(
            call(&mut k, &mut m, 292, &[0xffff, 16, 2, BUF]),
            u64::from(OVERFLOW)
        );
    }
    #[test]
    fn abi_handles_fastcall_and_edx_eax_results() {
        let (mut k, mut m) = machine();
        assert_eq!(call(&mut k, &mut m, 307, &[0x12345678]), 0x78563412);
        assert_eq!(call(&mut k, &mut m, 318, &[0xabcd1234]), 0x3412);
        assert_eq!(
            call(&mut k, &mut m, 281, &[2, 1, u32::MAX]),
            0u64.wrapping_sub(0x100000002)
        );
        assert_eq!(call(&mut k, &mut m, 282, &[9, 3, 2, P]), 0x180000004);
        assert_eq!(m.read_word(P), Ok(1));
        assert_eq!(
            call(
                &mut k,
                &mut m,
                283,
                &[(-17i32) as u32, u32::MAX, 0, 0x80000000, 1]
            ),
            (-4i64) as u64
        );
    }
}
