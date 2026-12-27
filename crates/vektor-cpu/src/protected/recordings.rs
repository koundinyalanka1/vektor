//! Optional hardware comparisons. Input is the MOO 1.1 binary recording,
//! https://github.com/dbalsom/moo/blob/main/doc/moo_format_v1.md.
//! Test-only parser. Files are never loaded as part of emulation.
use super::*;
use crate::BlockCache;
use vektor_common::CodeStamp;

struct Ram {
    bytes: Vec<u8>,
    epoch: u64,
    touched: Vec<usize>,
}
impl Bus for Ram {
    fn validate_read(&self, p: u32, len: usize) -> GuestResult<()> {
        self.bytes
            .get(p as usize..)
            .filter(|x| x.len() >= len)
            .map(|_| ())
            .ok_or(Fault::Read(p))
    }
    fn validate_write(&self, p: u32, len: usize) -> GuestResult<()> {
        self.validate_read(p, len).map_err(|_| Fault::Write(p))
    }
    fn read32(&mut self, p: u32) -> GuestResult<u32> {
        let mut v = [0; 4];
        self.read_bytes(p, &mut v)?;
        Ok(u32::from_le_bytes(v))
    }
    fn write32(&mut self, p: u32, value: u32) -> GuestResult<()> {
        self.write_bytes(p, &value.to_le_bytes())
    }
    fn fetch8(&self, p: u32) -> GuestResult<u8> {
        self.bytes.get(p as usize).copied().ok_or(Fault::Execute(p))
    }
    fn stamp(&self, p: u32) -> GuestResult<CodeStamp> {
        Ok(CodeStamp {
            mapping: self.epoch,
            page: p >> 12,
            generation: 0,
        })
    }
    fn read_bytes(&self, p: u32, out: &mut [u8]) -> GuestResult<()> {
        let start = p as usize;
        out.copy_from_slice(
            self.bytes
                .get(start..)
                .and_then(|b| b.get(..out.len()))
                .ok_or(Fault::Read(p))?,
        );
        Ok(())
    }
    fn write_bytes(&mut self, p: u32, data: &[u8]) -> GuestResult<()> {
        let start = p as usize;
        self.bytes
            .get_mut(start..)
            .and_then(|b| b.get_mut(..data.len()))
            .ok_or(Fault::Write(p))?
            .copy_from_slice(data);
        self.touched.extend(start..start + data.len());
        Ok(())
    }
}

fn dword(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}
fn chunks(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let (head, tail) = bytes.split_at(8);
        let (body, rest) = tail.split_at(dword(&head[4..]) as usize);
        bytes = rest;
        Some((&head[..4], body))
    })
}
#[derive(Default)]
struct View<'a> {
    regs: [u32; 20],
    ram: &'a [u8],
}
impl<'a> View<'a> {
    fn read(data: &'a [u8], mut regs: [u32; 20]) -> Self {
        let mut ram = &[][..];
        for (kind, body) in chunks(data) {
            match kind {
                b"RG32" => {
                    let mask = dword(body);
                    let mut words = body[4..].chunks_exact(4);
                    for (i, x) in regs.iter_mut().enumerate() {
                        if mask & (1 << i) != 0 {
                            *x = dword(words.next().unwrap());
                        }
                    }
                    assert!(words.next().is_none());
                }
                b"RAM " => {
                    ram = &body[4..];
                    assert_eq!(ram.len(), dword(body) as usize * 5);
                }
                _ => {}
            }
        }
        Self { regs, ram }
    }
    fn bytes(&self) -> impl Iterator<Item = (usize, u8)> + '_ {
        self.ram.chunks_exact(5).map(|b| (dword(b) as usize, b[4]))
    }
}
const GPR: [usize; 8] = [2, 4, 5, 3, 9, 8, 6, 7];
const SEG: [usize; 6] = [12, 10, 15, 11, 13, 14];

// The 386EX scales the base when the SIB has no index and a nonzero
// scale field. Those forms are undefined on 386 and conflict with P6.
// See SingleStepTests/80386, "Undefined Behavior". Count them separately.
fn scaled_base(data: &[u8]) -> bool {
    let mut code = chunks(&data[4..]).find(|(k, _)| *k == b"BYTS").unwrap().1;
    code = &code[4..];
    let mut sib = false;
    while matches!(
        code[0],
        0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3
    ) {
        sib |= code[0] == 0x67;
        code = &code[1..];
    }
    if !sib || matches!(code[0],0x40..=0x5f|0x98|0x99|0xa0..=0xaf) {
        return false;
    }
    let i = 1 + usize::from(code[0] == 15);
    code[i] < 0xc0 && code[i] & 7 == 4 && code[i + 1] >> 6 != 0 && (code[i + 1] >> 3) & 7 == 4
}

fn compare(data: &[u8], ram: &mut Ram, cache: &mut BlockCache, op: &str) -> Result<(), String> {
    let mut init = View::default();
    let mut end = View::default();
    let mut code = &[][..];
    let mut exc = false;
    let mut saved_flags = None;
    for (kind, body) in chunks(&data[4..]) {
        match kind {
            b"INIT" => init = View::read(body, [0; 20]),
            b"FINA" => end = View::read(body, init.regs),
            b"BYTS" => code = &body[4..],
            b"EXCP" => {
                exc = true;
                saved_flags = Some(dword(&body[1..]) as usize);
            }
            _ => {}
        }
    }
    let a = init.regs;
    let b = end.regs;
    for i in ram.touched.drain(..) {
        ram.bytes[i] = 0;
    }
    for (i, v) in init.bytes() {
        ram.bytes[i] = v;
        ram.touched.push(i);
    }
    ram.epoch += 1;
    let mut cpu = X86Cpu::real_mode(a[10] as u16, a[16] as u16, a[15] as u16, a[9] as u16);
    cpu.gpr = GPR.map(|i| a[i]);
    for (i, reg) in SEG.into_iter().enumerate() {
        if !matches!(i, 1 | 2) {
            cpu.paragraph(i as u8, a[reg] as u16);
        }
    }
    cpu.flags.load_flags(a[17], Dword);
    // Execute the capture's trailing HLT, including a possible fetch
    // fault if the preceding instruction ended exactly at the CS limit.
    cpu.run(ram, cache, 3).map_err(|e| e.to_string())?;
    if !cpu.halted() {
        return Err(format!("no HLT for {code:02x?} at {:x}", cpu.eip));
    }
    let mut actual = a;
    for (i, reg) in GPR.into_iter().enumerate() {
        actual[reg] = cpu.gpr[i];
    }
    for (i, reg) in SEG.into_iter().enumerate() {
        actual[reg] = u32::from(cpu.system.selectors[i]);
    }
    // The capture stops after a one-byte HLT at the next instruction.
    actual[16] = cpu.eip;
    actual[17] = cpu.flags.materialize();
    let mut flags = 0xfd5;
    match op {
        "08" | "09" | "20" | "21" | "30" | "31" | "85" | "A8" | "A9" | "F6.0" | "F6.1" | "F7.0"
        | "F7.1" => flags &= !16,
        "0FA3" | "0FAB" | "0FB3" | "0FBB" => flags &= !0x8d4,
        "0FBC" | "0FBD" => flags &= !0x895,
        "0FAF" | "69" | "6B" | "F7.4" | "F7.5" => flags &= !0xd4,
        "F7.6" | "F7.7" => flags &= !0x8d5,
        "C1.0" | "C1.1" | "C1.4" | "C1.5" | "C1.7" | "0FA4" | "0FAC" => {
            let count = code[code.len() - 2] & 31;
            if count > 1 {
                flags &= !0x800;
            }
            if count != 0 && !matches!(op, "C1.0" | "C1.1") {
                flags &= !16;
            }
        }
        _ => {}
    }
    for i in 2..18 {
        let mask = if i == 17 { flags } else { u32::MAX };
        if (actual[i] ^ b[i]) & mask != 0 {
            return Err(format!(
                "{code:02x?} exception={exc} reg {i}: {:x} expected {:x} mask {mask:x}",
                actual[i], b[i]
            ));
        }
    }
    for (i, v) in end.bytes() {
        // A fault can originate from the following HLT fetch as well
        // as the measured instruction. Apply the same undefined-bit mask
        // to stacked and live arithmetic flags, preserving every other bit.
        let defined = (flags | !0x8d5_u32).to_le_bytes();
        let mask = match saved_flags {
            Some(p) if i == p => defined[0],
            Some(p) if i == p + 1 => defined[1],
            _ => 0xff,
        };
        if (ram.bytes[i] ^ v) & mask != 0 {
            return Err(format!(
                "{code:02x?} exception={exc} RAM {i:x}: {:02x} expected {v:02x}",
                ram.bytes[i]
            ));
        }
    }
    Ok(())
}

#[test]
#[ignore = "set VEKTOR_386 to a directory of unpacked 386EX MOO files"]
fn recorded_real_mode_instructions() {
    let mut ram = Ram {
        bytes: vec![0; 1 << 24],
        epoch: 0,
        touched: vec![],
    };
    let mut cache = BlockCache::new(vec![]);
    let mut total = 0;
    let mut errors = 0;
    let mut excluded = 0;
    for item in std::fs::read_dir(std::env::var_os("VEKTOR_386").unwrap()).unwrap() {
        let path = item.unwrap().path();
        if path.extension().is_none_or(|s| s != "MOO") {
            continue;
        }
        let stem = path.file_stem().unwrap().to_str().unwrap();
        let name = stem.strip_prefix("67").unwrap_or(stem);
        let op = name.strip_prefix("66").unwrap_or(name);
        let file = std::fs::read(&path).unwrap();
        let mut count = 0;
        let mut failed = 0;
        let expected = dword(&file[12..]);
        for (kind, body) in chunks(&file) {
            if kind == b"TEST" {
                count += 1;
                if scaled_base(body) {
                    excluded += 1;
                    continue;
                }
                if let Err(msg) = compare(body, &mut ram, &mut cache, op) {
                    if failed < 2 {
                        eprintln!("{stem} #{} {msg}", dword(body));
                    }
                    failed += 1;
                }
            }
        }
        assert_eq!(count, expected);
        if failed != 0 {
            eprintln!("{stem}: {failed}/{count} mismatches");
        }
        errors += failed;
        total += count;
    }
    let total = total - excluded;
    assert!(total > 0);
    eprintln!(
        "386EX recordings: {total} tests, {errors} mismatches, {excluded} undefined SIB forms"
    );
    assert_eq!(errors, 0);
}
