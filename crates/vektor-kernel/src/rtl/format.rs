//! Guest cdecl formatting. Read all inputs before publishing any output.
//! Never treat a guest format string as a host printf program.
use super::{Counted, Fault, GuestResult, KernelState, XboxMemory, terminated};
use crate::{ESP, INVALID, X86Cpu};

const LIMIT: usize = 65535;
const BAD: Fault = Fault::Unsupported("invalid or oversized RTL format");

enum Args<'a> {
    Stack(&'a X86Cpu, u32),
    List(u32),
}

impl Args<'_> {
    fn word(&mut self, mem: &mut XboxMemory) -> GuestResult<u32> {
        match self {
            Self::Stack(cpu, sp) => {
                let address = cpu.stack_address(*sp, 4, false)?;
                *sp = cpu.stack_adjust(*sp, 4);
                mem.stack_word(cpu.paging(), address)
            }
            Self::List(p) => {
                let value = mem.read_word(*p)?;
                *p = p.checked_add(4).ok_or(Fault::Read(*p))?;
                Ok(value)
            }
        }
    }
    fn size(&mut self, mem: &mut XboxMemory, fmt: &mut &[u8]) -> GuestResult<i32> {
        if consume(fmt, b"*") {
            return Ok(self.word(mem)? as i32);
        }
        let mut n = 0;
        while let Some(&d @ b'0'..=b'9') = fmt.first() {
            *fmt = &fmt[1..];
            n = n * 10 + i32::from(d - b'0');
            if n > LIMIT as i32 {
                return Err(BAD);
            }
        }
        Ok(n)
    }
}
fn consume(fmt: &mut &[u8], prefix: &[u8]) -> bool {
    if let Some(rest) = fmt.strip_prefix(prefix) {
        *fmt = rest;
        true
    } else {
        false
    }
}

fn string(
    mem: &XboxMemory,
    ptr: u32,
    wide: bool,
    counted: bool,
    precision: Option<usize>,
) -> GuestResult<Vec<u8>> {
    let max = precision.unwrap_or(LIMIT);
    if ptr == 0 {
        return Ok(b"(null)"[..6.min(max)].to_vec());
    }
    let unit = if wide { 2 } else { 1 };
    let (p, len) = if counted {
        let s = Counted::at(mem, ptr)?;
        if s.len > s.cap || s.len % unit != 0 {
            return Err(BAD);
        }
        (s.ptr, max.min(s.len / unit))
    } else {
        (ptr, max)
    };
    let mut value = Vec::new();
    for i in 0..len {
        let mut b = [0; 2];
        let address = p.checked_add((i * unit) as u32).ok_or(Fault::Read(p))?;
        mem.copy_from_guest(address, &mut b[..unit])?;
        if !counted && b == [0, 0] {
            return Ok(value);
        }
        value.push(if b[1] == 0 { b[0] } else { b'?' });
    }
    if !counted && precision.is_none() {
        return Err(BAD);
    }
    Ok(value)
}

#[derive(Default)]
struct Field {
    left: bool,
    zero: bool,
    sign: bool,
    space: bool,
    alt: bool,
    width: usize,
    precision: Option<usize>,
}

impl Field {
    fn emit(
        &self,
        out: &mut Vec<u8>,
        prefix: &[u8],
        digits: &[u8],
        numeric: bool,
    ) -> GuestResult<()> {
        let zeros = if numeric {
            self.precision.unwrap_or(0).saturating_sub(digits.len())
        } else {
            0
        };
        let len = prefix.len() + zeros + digits.len();
        let pad = self.width.saturating_sub(len);
        if out.len() + len + pad > LIMIT {
            return Err(BAD);
        }
        let after_prefix = numeric && self.zero && !self.left && self.precision.is_none();
        if !self.left && !after_prefix {
            out.resize(out.len() + pad, b' ');
        }
        out.extend_from_slice(prefix);
        out.resize(out.len() + zeros + if after_prefix { pad } else { 0 }, b'0');
        out.extend_from_slice(digits);
        if self.left {
            out.resize(out.len() + pad, b' ');
        }
        Ok(())
    }
}

fn render(mem: &mut XboxMemory, mut fmt: &[u8], mut args: Args<'_>) -> GuestResult<Vec<u8>> {
    let mut out = Vec::new();
    while let Some((&ch, tail)) = fmt.split_first() {
        fmt = tail;
        if ch != b'%' || consume(&mut fmt, b"%") {
            if out.len() == LIMIT {
                return Err(BAD);
            }
            out.push(ch);
            continue;
        }
        let mut field = Field::default();
        while let Some(&flag) = fmt.first() {
            match flag {
                b'-' => field.left = true,
                b'0' => field.zero = true,
                b'+' => field.sign = true,
                b' ' => field.space = true,
                b'#' => field.alt = true,
                _ => break,
            }
            fmt = &fmt[1..];
        }
        let width = args.size(mem, &mut fmt)?;
        field.left |= width < 0;
        field.width = width.unsigned_abs() as usize;
        if consume(&mut fmt, b".") {
            field.precision = usize::try_from(args.size(mem, &mut fmt)?).ok();
        }
        if field.width > LIMIT || field.precision.is_some_and(|p| p > LIMIT) {
            return Err(BAD);
        }
        let bits = if consume(&mut fmt, b"I64") || consume(&mut fmt, b"ll") {
            64
        } else if consume(&mut fmt, b"hh") {
            8
        } else if consume(&mut fmt, b"h") {
            16
        } else {
            32
        };
        let wide = bits == 32 && (consume(&mut fmt, b"l") || consume(&mut fmt, b"w"));
        if bits == 32 && !wide {
            consume(&mut fmt, b"I32");
        }
        let (&kind, rest) = fmt.split_first().ok_or(BAD)?;
        fmt = rest;
        match kind {
            b'c' | b'C' => field.emit(&mut out, b"", &[args.word(mem)? as u8], false)?,
            b's' | b'S' | b'Z' => {
                let p = args.word(mem)?;
                let value = string(
                    mem,
                    p,
                    wide || (kind == b'S' && bits != 16),
                    kind == b'Z',
                    field.precision,
                )?;
                field.emit(&mut out, b"", &value, false)?;
            }
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'p' => {
                let mut n = u64::from(args.word(mem)?);
                if bits == 64 {
                    n |= u64::from(args.word(mem)?) << 32;
                }
                let signed = matches!(kind, b'd' | b'i');
                let shift = 64 - bits;
                let value = ((n << shift) as i64) >> shift;
                let magnitude = if signed {
                    value.unsigned_abs()
                } else {
                    n << shift >> shift
                };
                let mut digits = match kind {
                    b'p' => format!("{magnitude:08X}"),
                    b'X' => format!("{magnitude:X}"),
                    b'x' => format!("{magnitude:x}"),
                    b'o' => format!("{magnitude:o}"),
                    _ => magnitude.to_string(),
                };
                if magnitude == 0 && field.precision == Some(0) && kind != b'p' {
                    digits.clear();
                }
                let prefix: &[u8] = if signed && value < 0 {
                    b"-"
                } else if signed && field.sign {
                    b"+"
                } else if signed && field.space {
                    b" "
                } else if field.alt && magnitude != 0 && kind == b'x' {
                    b"0x"
                } else if field.alt && magnitude != 0 && kind == b'X' {
                    b"0X"
                } else {
                    b""
                };
                if field.alt && kind == b'o' && !digits.starts_with('0') {
                    field.precision = Some(field.precision.unwrap_or(0).max(digits.len() + 1));
                }
                field.emit(&mut out, prefix, digits.as_bytes(), true)?;
            }
            // Reject %n and unknown conversions without touching the destination.
            _ => return Err(BAD),
        }
    }
    Ok(out)
}

impl KernelState {
    pub(crate) fn format_call(
        &mut self,
        n: u16,
        a: &[u32],
        cpu: &X86Cpu,
        stack: u32,
        mem: &mut XboxMemory,
    ) -> GuestResult<u32> {
        let bounded = matches!(n, 361 | 363);
        let i = if n == 8 { 0 } else { 1 + usize::from(bounded) };
        let fmt = terminated(mem, a[i], 1)?;
        let args = if matches!(n, 363 | 364) {
            Args::List(a[i + 1])
        } else {
            Args::Stack(cpu, cpu.stack_adjust(cpu.gpr[ESP], stack))
        };
        let mut text = match render(mem, &fmt, args) {
            Ok(text) => text,
            Err(BAD) => return Ok(if n == 8 { INVALID } else { u32::MAX }),
            Err(e) => return Err(e),
        };
        if n == 8 {
            // This diagnostic queue is outside the guest state. Escape control
            // bytes before handing it to either frontend.
            if self.debug_log.len() < 32 {
                text.truncate(512);
                self.debug_log.push(text.escape_ascii().to_string());
            }
            return Ok(0);
        }
        // Legacy Microsoft _snprintf writes no trailing NUL on an exact fit
        // and returns -1 if the requested text does not fit.
        let len = text.len();
        let cap = if bounded { a[1] as usize } else { len + 1 };
        if len < cap {
            text.push(0);
        } else {
            text.truncate(cap);
        }
        if !text.is_empty() {
            mem.validate(a[0], text.len(), true)?;
            mem.copy_to_guest(a[0], &text)?;
        }
        Ok(if len > cap { u32::MAX } else { len as u32 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EAX, Effect};
    use vektor_common::RamSize;
    use vektor_mem::KERNEL;
    const SP: u32 = KERNEL + 0x5000;
    const FMT: u32 = KERNEL + 0x5100;
    const DST: u32 = KERNEL + 0x5300;
    const STR: u32 = KERNEL + 0x5400;

    fn invoke(
        k: &mut KernelState,
        mem: &mut XboxMemory,
        n: u16,
        words: &[u32],
    ) -> GuestResult<u32> {
        let mut t = k.scheduler.next(0).unwrap();
        t.cpu.gpr[ESP] = SP;
        mem.write_word(SP, 0x12345)?;
        mem.copy_to_guest(
            SP + 4,
            words
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<_>>()
                .as_slice(),
        )?;
        let action = k.dispatch(n, &mut t, mem);
        let value = t.cpu.gpr[EAX];
        if action.is_ok() {
            assert_eq!(action, Ok(Effect::Continue));
            assert_eq!((t.cpu.eip, t.cpu.gpr[ESP]), (0x12345, SP + 4));
        }
        k.scheduler.enqueue(t);
        action.map(|_| value)
    }

    #[test]
    fn stack_and_list_arguments_preserve_the_callers_stack() {
        let mut m = XboxMemory::new(RamSize::Retail);
        let mut k = KernelState::boot(X86Cpu::new(0, SP), 0x10000, 0x40000);
        m.copy_to_guest(FMT, b"%#08x %I64d %-*.*s %p %% %hd\0")
            .unwrap();
        m.copy_to_guest(STR, b"test\0").unwrap();
        let expected = b"0x000012 -9223372036854775808 tes   0123ABCD % -1\0";
        let words = [DST, FMT, 0x12, 0, 0x80000000, 5, 3, STR, 0x123abcd, 65535];
        let len = Ok((expected.len() - 1) as u32);
        assert_eq!(invoke(&mut k, &mut m, 362, &words), len);
        let mut value = vec![0; expected.len()];
        m.copy_from_guest(DST, &mut value).unwrap();
        assert_eq!(value, expected);
        let list = STR + 32;
        m.copy_to_guest(
            list,
            &words[2..]
                .iter()
                .flat_map(|n| n.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(
            invoke(&mut k, &mut m, 363, &[DST + 100, 64, FMT, list]),
            len
        );
        m.copy_from_guest(DST + 100, &mut value).unwrap();
        assert_eq!(value, expected);
        assert_eq!(invoke(&mut k, &mut m, 364, &[DST + 100, FMT, list]), len);
        assert!(k.take_debug_log().is_empty());
    }

    #[test]
    fn truncation_exact_fit_and_invalid_conversion_do_not_overwrite_tail() {
        let mut m = XboxMemory::new(RamSize::Retail);
        let mut k = KernelState::boot(X86Cpu::new(0, SP), 0x10000, 0x40000);
        m.copy_to_guest(FMT, b"abcd\0").unwrap();
        for (cap, result, expected) in [
            (0, u32::MAX, b"......"),
            (3, u32::MAX, b"abc..."),
            (4, 4, b"abcd.."),
            (5, 4, b"abcd\0."),
        ] {
            m.copy_to_guest(DST, b"......").unwrap();
            assert_eq!(invoke(&mut k, &mut m, 361, &[DST, cap, FMT]), Ok(result));
            let mut v = [0; 6];
            m.copy_from_guest(DST, &mut v).unwrap();
            assert_eq!(&v, expected);
        }
        for fmt in [&b"%n\0"[..], b"%*s\0", b"%9999999999d\0"] {
            m.copy_to_guest(FMT, fmt).unwrap();
            m.write_word(DST, 1234).unwrap();
            assert_eq!(
                invoke(&mut k, &mut m, 362, &[DST, FMT, DST, STR]),
                Ok(u32::MAX)
            );
            assert_eq!(m.read_word(DST), Ok(1234));
        }
        m.copy_to_guest(FMT, b"read %s\0").unwrap();
        assert!(invoke(&mut k, &mut m, 362, &[DST, FMT, 0xffff_fffe]).is_err());
        assert_eq!(m.read_word(DST), Ok(1234));
    }

    #[test]
    fn debug_strings_are_bounded_and_control_characters_escaped() {
        let mut m = XboxMemory::new(RamSize::Retail);
        let mut k = KernelState::boot(X86Cpu::new(0, SP), 0x10000, 0x40000);
        m.copy_to_guest(FMT, b"%wZ %s\n\x1b %%\0").unwrap();
        m.write_word(STR, 0x0004_0004).unwrap();
        m.write_word(STR + 4, STR + 8).unwrap();
        m.copy_to_guest(STR + 8, b"a\0b\0ZZ").unwrap();
        for _ in 0..40 {
            assert_eq!(invoke(&mut k, &mut m, 8, &[FMT, STR, 0]), Ok(0));
        }
        let lines = k.take_debug_log();
        assert_eq!(lines.len(), 32);
        assert_eq!(lines[0], r"ab (null)\n\x1b %");
        assert!(k.take_debug_log().is_empty());
    }
}
