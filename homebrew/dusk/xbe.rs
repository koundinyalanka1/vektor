//! Write an unsigned homebrew XBE for the fixed-base PE32 produced by our
//! guest build. Supports only the Dusk and Orbit layouts. Never modify host binaries.
//! Format references: https://xboxdevwiki.net/Xbe and Microsoft's PE/COFF spec.
use super::put;
use std::io;

const BASE: usize = 0x10000;
const PAGE: usize = 0x1000;
const CERT: usize = 0x200;
const TABLE: usize = 0x400;
const NAMES: usize = 0x800;

// stdcall name, argument count and public xboxkrnl ordinal. The import
// librarian supplies a decorated IA-32 symbol for each declared function.
const IMPORTS: &[(&str, usize, usize)] = &[
    ("AvSetDisplayMode", 6, 3),
    ("HalReturnToFirmware", 1, 49),
    ("KeDelayExecutionThread", 3, 99),
    ("MmAllocateContiguousMemory", 1, 165),
    ("MmGetPhysicalAddress", 1, 173),
    ("NtClose", 1, 187),
    ("NtCreateEvent", 4, 189),
    ("NtCreateFile", 9, 190),
    ("NtOpenFile", 6, 202),
    ("NtReadFile", 8, 219),
    ("NtSetEvent", 2, 225),
    ("NtWaitForSingleObject", 3, 233),
    ("NtWriteFile", 8, 236),
    ("PsCreateSystemThreadEx", 10, 255),
    ("PsTerminateSystemThread", 1, 258),
];

pub fn definitions() -> String {
    let mut defs = String::from("LIBRARY xboxkrnl.exe\nEXPORTS\n");
    for (name, words, ordinal) in IMPORTS {
        defs.push_str(&format!("_{name}@{} @{ordinal} NONAME\n", words * 4));
    }
    defs
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unsupported homebrew PE32 layout",
    )
}
fn read<const N: usize>(data: &[u8], offset: usize) -> io::Result<[u8; N]> {
    data.get(offset..)
        .and_then(|s| s.first_chunk::<N>())
        .copied()
        .ok_or_else(invalid)
}
fn word(data: &[u8], offset: usize) -> io::Result<usize> {
    Ok(u32::from_le_bytes(read(data, offset)?) as usize)
}
fn short(data: &[u8], offset: usize) -> io::Result<usize> {
    Ok(u16::from_le_bytes(read(data, offset)?) as usize)
}

pub fn build(pe: &[u8], title: &str, title_id: usize) -> io::Result<Vec<u8>> {
    let expected = match title {
        "Dusk" => IMPORTS.len(),
        "Orbit" => 5,
        _ => return Err(invalid()),
    };
    let offset = word(pe, 0x3c)?;
    let coff = pe.get(offset..).ok_or_else(invalid)?;
    if read::<2>(pe, 0)? != *b"MZ"
        || read::<4>(coff, 0)? != *b"PE\0\0"
        || short(coff, 4)? != 0x14c
        || short(coff, 20)? != 224
    {
        return Err(invalid());
    }
    let sections = short(coff, 6)?;
    let opt = coff.get(24..).ok_or_else(invalid)?;
    let size = word(opt, 56)?;
    let entry = word(opt, 16)?;
    let iat = word(opt, 192)?;
    if short(opt, 0)? != 0x10b
        || word(opt, 28)? != BASE
        || word(opt, 32)? != PAGE
        || !(1..=16).contains(&sections)
        || !(PAGE * 2..=0x100000).contains(&size)
        || entry >= size
        || iat >= size
        || iat % 4 != 0
        || word(opt, 196)? != 4 * (expected + 1)
        || word(opt, 168)? != 0
    {
        return Err(invalid());
    }

    let mut image = vec![0; size];
    image[..4].copy_from_slice(b"XBEH");
    for (at, value) in [
        (0x104, BASE),
        (0x108, PAGE),
        (0x10c, size),
        (0x110, 0x178),
        (0x118, BASE + CERT),
        (0x11c, sections),
        (0x120, BASE + TABLE),
        (0x128, (BASE + entry) ^ 0xa8fc57ab),
        (0x130, 0x10000),
        (0x134, word(opt, 80)?),
        (0x138, word(opt, 84)?),
        (0x13c, BASE),
        (0x140, size),
        (0x158, (BASE + iat) ^ 0x5b6d40b6),
        (CERT, 0x1d0),
        (CERT + 8, title_id),
        (CERT + 0x9c, 0x000000ff),
        (CERT + 0xa0, 7),
    ] {
        put(&mut image, at, value);
    }
    for (n, c) in title.encode_utf16().enumerate() {
        let pos = CERT + 12 + n * 2;
        image[pos..pos + 2].copy_from_slice(&c.to_le_bytes());
    }

    // Keep the PE virtual layout so absolute references need no relocation.
    // Section data is page-aligned and BSS remains zero-filled.
    let mut end = PAGE;
    let mut executable = false;
    let mut imports = false;
    for i in 0..sections {
        let section = read::<40>(opt, 224 + i * 40)?;
        let rva = word(&section, 12)?;
        let raw = word(&section, 16)?;
        let from = word(&section, 20)?;
        let len = word(&section, 8)?.max(raw);
        let characteristics = word(&section, 36)?;
        if rva < end || rva % PAGE != 0 || rva >= size || len == 0 || len > size - rva {
            return Err(invalid());
        }
        end = rva + len;
        let code = characteristics & 0x2000_0000 != 0;
        let writable = characteristics & 0x8000_0000 != 0;
        executable |= code && (rva..rva + raw).contains(&entry);
        imports |= iat >= rva && iat + 4 * (expected + 1) <= rva + raw;
        let src = pe
            .get(from..)
            .and_then(|s| s.get(..raw))
            .ok_or_else(invalid)?;
        image[rva..rva + raw].copy_from_slice(src);
        let name = NAMES + i * 12;
        image[name..name + 8].copy_from_slice(&section[..8]);
        let flags = 2 | (usize::from(code) << 2) | usize::from(writable);
        for (field, value) in [flags, BASE + rva, len, rva, raw, BASE + name]
            .into_iter()
            .enumerate()
        {
            put(&mut image, TABLE + 56 * i + 4 * field, value);
        }
    }
    if !executable || !imports || word(&image, iat + 4 * expected)? != 0 {
        return Err(invalid());
    }
    let mut seen = [false; IMPORTS.len()];
    for i in 0..expected {
        let value = word(&image, iat + 4 * i)?;
        let index = IMPORTS[..expected]
            .iter()
            .position(|&(_, _, ord)| value == 0x8000_0000 | ord)
            .ok_or_else(invalid)?;
        if std::mem::replace(&mut seen[index], true) {
            return Err(invalid());
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_wrong_machine_and_out_of_range_imports() {
        let pe = std::fs::read("target/dusk/dusk.exe").unwrap();
        let build = |data: &[u8]| super::build(data, "Dusk", 0x564b0002);
        assert!(build(&pe).is_ok());
        for n in 0..pe.len() {
            assert!(build(&pe[..n]).is_err(), "accepted {n} bytes");
        }
        let coff = word(&pe, 0x3c).unwrap();
        for offset in [
            0x3c,
            coff + 4,
            coff + 24 + 16,
            coff + 24 + 192,
            coff + 24 + 224 + 12,
        ] {
            let mut corrupt = pe.clone();
            put(&mut corrupt, offset, u32::MAX as usize);
            assert!(build(&corrupt).is_err());
        }
    }
}
