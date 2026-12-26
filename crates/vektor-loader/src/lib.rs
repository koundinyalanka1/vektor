//! Bounded, little-endian XBE and XDVDFS readers. No firmware or SDK required.
#![forbid(unsafe_code)]
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};
use vektor_common::{Fault, GuestResult};
use vektor_mem::{Permissions, RO, XboxMemory};

const MAX_XBE: usize = 128 * 1024 * 1024;
const MAGIC: &[u8] = b"MICROSOFT*XBOX*MEDIA";
const SECTOR: u64 = 2048;
fn invalid(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
fn slice(data: &[u8], start: usize, n: usize) -> io::Result<&[u8]> {
    data.get(start..start.checked_add(n).ok_or(invalid("range overflow"))?)
        .ok_or(invalid("truncated image"))
}
fn word(data: &[u8], at: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(slice(data, at, 4)?.try_into().unwrap()))
}

pub fn open(path: &Path) -> io::Result<Vec<u8>> {
    if path.is_dir() {
        let entry = std::fs::read_dir(path)?
            .filter_map(Result::ok)
            .find(|e| e.file_name().eq_ignore_ascii_case("default.xbe"))
            .ok_or(invalid("missing default.xbe"))?;
        if !entry.file_type()?.is_file() {
            return Err(invalid("expected a regular default.xbe"));
        }
        return open(&entry.path());
    }
    let mut file = File::open(path)?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    file.rewind()?;
    if &magic == b"XBEH" {
        let mut data = Vec::new();
        file.take(MAX_XBE as u64 + 1).read_to_end(&mut data)?;
        if data.len() > MAX_XBE {
            return Err(invalid("XBE too large"));
        }
        return Ok(data);
    }
    from_disc(&mut file)
}
fn extent(
    file: &mut (impl Read + Seek),
    base: u64,
    sector: u32,
    size: usize,
) -> io::Result<Vec<u8>> {
    let offset = base + u64::from(sector) * SECTOR;
    if offset + size as u64 > file.seek(SeekFrom::End(0))? {
        return Err(invalid("extent outside disc"));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0; size];
    file.read_exact(&mut data)?;
    Ok(data)
}
/// Only read the volume, root table and default.xbe, even on a multi-GB disc.
pub fn from_disc(file: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
    for base in [0, 0x1830_0000] {
        let Ok(v) = extent(file, base, 32, 2048) else {
            continue;
        };
        if &v[..20] != MAGIC || &v[2028..] != MAGIC {
            continue;
        }
        let len = word(&v, 24)? as usize;
        if !(14..=256 * 1024).contains(&len) {
            return Err(invalid("bad root length"));
        }
        let root = extent(file, base, word(&v, 20)?, len)?;
        let mut work = vec![0];
        let mut seen = vec![false; len.div_ceil(4)];
        while let Some(offset) = work.pop() {
            let node = slice(&root, offset, 14)?;
            if std::mem::replace(&mut seen[offset / 4], true) {
                return Err(invalid("directory cycle"));
            }
            let name = slice(&root, offset + 14, node[13] as usize)?;
            if name.eq_ignore_ascii_case(b"default.xbe") && node[12] & 0x10 == 0 {
                let size = word(node, 8)? as usize;
                if size > MAX_XBE {
                    return Err(invalid("XBE too large"));
                }
                return extent(file, base, word(node, 4)?, size);
            }
            for ptr in node[..4].chunks_exact(2) {
                let child = u16::from_le_bytes(ptr.try_into().unwrap());
                if child != 0 {
                    work.push(child as usize * 4)
                }
            }
        }
        return Err(invalid("disc missing default.xbe"));
    }
    Err(invalid("expected XBE or Xbox XDVDFS disc"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    Retail,
    Debug,
}
impl Build {
    fn masks(self) -> (u32, u32) {
        match self {
            Self::Retail => (0xa8fc57ab, 0x5b6d40b6),
            Self::Debug => (0x94859d4b, 0xefb1f152),
        }
    }
}
#[derive(Debug)]
pub struct Certificate {
    pub title_id: u32,
    pub name: String,
}
#[derive(Debug)]
pub struct Tls {
    pub start: u32,
    pub end: u32,
    pub index: u32,
    pub callbacks: u32,
    pub zero_fill: u32,
    pub characteristics: u32,
}
#[derive(Debug)]
pub struct Section<'a> {
    pub address: u32,
    pub size: u32,
    pub flags: u32,
    pub data: &'a [u8],
}
impl Section<'_> {
    fn end(&self) -> u32 {
        self.address + self.size
    }
}
#[derive(Debug)]
pub struct Xbe<'a> {
    pub base: u32,
    pub size: u32,
    pub stack: u32,
    pub build: Build,
    pub entry: u32,
    pub thunk_table: u32,
    pub sections: Vec<Section<'a>>,
    pub certificate: Option<Certificate>,
    pub tls: Option<Tls>,
    header: &'a [u8],
}
impl<'a> Xbe<'a> {
    pub fn parse(file: &'a [u8]) -> io::Result<Self> {
        if slice(file, 0, 4)? != b"XBEH" {
            return Err(invalid("bad XBE magic"));
        }
        let base = word(file, 0x104)?;
        let header_len = word(file, 0x108)?;
        let size = word(file, 0x10c)?;
        let limit = base.checked_add(size).ok_or(invalid("image overflow"))?;
        if base < 0x1000
            || base % 4096 != 0
            || header_len < 0x178
            || size < header_len
            || limit > MAX_XBE as u32
        {
            return Err(invalid("invalid XBE address range"));
        }
        let header = slice(file, 0, header_len as usize)?;
        let relative = |va: u32| {
            va.checked_sub(base)
                .map(|v| v as usize)
                .ok_or(invalid("pointer below image"))
        };
        let count = word(header, 0x11c)? as usize;
        if !(1..=4096).contains(&count) {
            return Err(invalid("invalid section count"));
        }
        let table = slice(header, relative(word(header, 0x120)?)?, count * 56)?;
        let mut sections = Vec::with_capacity(count);
        for s in table.chunks_exact(56) {
            let address = word(s, 4)?;
            let length = word(s, 8)?;
            let raw_size = word(s, 16)?;
            if address < base + header_len
                || length == 0
                || length > limit
                || address > limit - length
                || raw_size > length
            {
                return Err(invalid("invalid section bounds"));
            }
            let data = slice(file, word(s, 12)? as usize, raw_size as usize)?;
            sections.push(Section {
                address,
                size: length,
                data,
                flags: word(s, 0)?,
            });
        }
        sections.sort_by_key(|s| s.address);
        if sections.windows(2).any(|s| s[0].end() > s[1].address) {
            return Err(invalid("overlapping sections"));
        }
        let encoded = word(header, 0x128)?;
        let thunks = word(header, 0x158)?;
        let (build, entry, thunk_table) = [Build::Retail, Build::Debug]
            .into_iter()
            .find_map(|build| {
                let (e, t) = build.masks();
                let pc = encoded ^ e;
                let table = thunks ^ t;
                let code = sections
                    .iter()
                    .any(|s| s.flags & 4 != 0 && (s.address..s.end()).contains(&pc));
                let imports = table == 0
                    || (table % 4 == 0
                        && sections
                            .iter()
                            .any(|s| table >= s.address && table <= s.end() - 4));
                (code && imports).then_some((build, pc, table))
            })
            .ok_or(invalid("entry or kernel thunk table outside sections"))?;
        let cert_va = word(header, 0x118)?;
        let certificate = if cert_va == 0 {
            None
        } else {
            let at = relative(cert_va)?;
            let cert = slice(header, at, word(header, at)? as usize)?;
            let title = slice(cert, 12, 80)?
                .chunks_exact(2)
                .map(|u| u16::from_le_bytes([u[0], u[1]]))
                .take_while(|&v| v != 0)
                .collect::<Vec<_>>();
            Some(Certificate {
                title_id: word(cert, 8)?,
                name: String::from_utf16_lossy(&title),
            })
        };
        let tls_va = word(header, 0x12c)?;
        let tls = if tls_va == 0 {
            None
        } else {
            let dir = if tls_va < base + header_len {
                slice(header, relative(tls_va)?, 24)?
            } else {
                let s = sections
                    .iter()
                    .find(|s| (s.address..s.end()).contains(&tls_va))
                    .ok_or(invalid("bad TLS VA"))?;
                slice(s.data, (tls_va - s.address) as usize, 24)?
            };
            let t = Tls {
                start: word(dir, 0)?,
                end: word(dir, 4)?,
                index: word(dir, 8)?,
                callbacks: word(dir, 12)?,
                zero_fill: word(dir, 16)?,
                characteristics: word(dir, 20)?,
            };
            if t.start > t.end
                || t.end > limit
                || (t.start != 0 && t.start < base)
                || t.zero_fill > size
            {
                return Err(invalid("invalid TLS template"));
            }
            Some(t)
        };
        Ok(Self {
            base,
            size,
            stack: word(header, 0x130)?,
            build,
            entry,
            thunk_table,
            sections,
            certificate,
            tls,
            header,
        })
    }
    /// Install into freshly zeroed RAM. The caller discards the entire machine on error.
    pub fn install(&self, mem: &mut XboxMemory) -> GuestResult<()> {
        if (self.base + self.size) as usize > mem.ram().len() {
            return Err(Fault::Write(self.base));
        }
        mem.map_image(self.base, self.header.len() as u32, RO)?;
        mem.write_phys(self.base, self.header)?;
        for s in &self.sections {
            mem.map_image(
                s.address,
                s.size,
                Permissions {
                    write: s.flags & 1 != 0,
                    execute: s.flags & 4 != 0,
                },
            )?;
            mem.write_phys(s.address, s.data)?;
        }
        Ok(())
    }
    pub fn imports(&self, mem: &XboxMemory) -> GuestResult<Vec<(u32, u16)>> {
        let mut slots = Vec::new();
        let mut va = self.thunk_table;
        if va == 0 {
            return Ok(slots);
        }
        let end = self
            .sections
            .iter()
            .find(|s| (s.address..s.end()).contains(&va))
            .ok_or(Fault::Read(va))?
            .end();
        while va <= end - 4 && slots.len() <= 4096 {
            let raw = mem.read_word(va)?;
            if raw == 0 {
                return Ok(slots);
            }
            if !(0x8000_0001..=0x8000_0176).contains(&raw) {
                return Err(Fault::Read(va));
            }
            slots.push((va, raw as u16));
            va += 4;
        }
        Err(Fault::Read(va))
    }
}
