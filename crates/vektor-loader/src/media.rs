//! Read-only media with bounded file views, shared by the loader and guest I/O.
use super::{MAGIC, MAX_XBE, SECTOR, invalid, slice, word};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
struct Extent {
    offset: u64,
    size: u64,
}
impl Extent {
    fn new(base: u64, sector: u32, size: u32, total: u64) -> io::Result<Self> {
        let offset = base + u64::from(sector) * SECTOR;
        if offset + u64::from(size) > total {
            return Err(invalid("extent outside disc"));
        }
        Ok(Self {
            offset,
            size: u64::from(size),
        })
    }
    fn bytes(self, file: &mut (impl Read + Seek), max: usize) -> io::Result<Vec<u8>> {
        if self.size > max as u64 {
            return Err(invalid("extent too large"));
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut data = vec![0; self.size as usize];
        file.read_exact(&mut data)?;
        Ok(data)
    }
}
#[derive(Clone, Copy)]
struct Volume {
    root: Extent,
    base: u64,
    total: u64,
}
impl Volume {
    fn mount(file: &mut (impl Read + Seek)) -> io::Result<Self> {
        let total = file.seek(SeekFrom::End(0))?;
        for base in [0, 0x1830_0000] {
            let Ok(desc) = Extent::new(base, 32, 2048, total) else {
                continue;
            };
            let v = desc.bytes(file, 2048)?;
            if &v[..20] == MAGIC && &v[2028..] == MAGIC {
                return Ok(Self {
                    base,
                    total,
                    root: Extent::new(base, word(&v, 20)?, word(&v, 24)?, total)?,
                });
            }
        }
        Err(invalid("expected XBE or Xbox XDVDFS disc"))
    }
    fn lookup(&self, file: &mut (impl Read + Seek), parts: &[&str]) -> io::Result<Extent> {
        let mut current = self.root;
        for (i, part) in parts.iter().enumerate() {
            let data = current.bytes(file, 256 * 1024)?;
            let mut work = vec![0];
            let mut seen = vec![false; data.len().div_ceil(4)];
            let mut found = None;
            while let Some(offset) = work.pop() {
                let node = slice(&data, offset, 14)?;
                if std::mem::replace(&mut seen[offset / 4], true) {
                    return Err(invalid("directory cycle"));
                }
                let name = slice(&data, offset + 14, node[13] as usize)?;
                if name.eq_ignore_ascii_case(part.as_bytes()) {
                    if (node[12] & 0x10 != 0) != (i + 1 < parts.len()) {
                        return Err(invalid("incorrect directory type"));
                    }
                    if found.is_some() {
                        return Err(invalid("ambiguous disc name"));
                    }
                    found = Some(Extent::new(
                        self.base,
                        word(node, 4)?,
                        word(node, 8)?,
                        self.total,
                    )?);
                }
                for ptr in node[..4].chunks_exact(2) {
                    let child = u16::from_le_bytes(ptr.try_into().unwrap());
                    if child != 0 {
                        work.push(child as usize * 4)
                    }
                }
            }
            current = found.ok_or(io::ErrorKind::NotFound)?;
        }
        Ok(current)
    }
}
pub fn from_disc(file: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
    Volume::mount(file)?
        .lookup(file, &["default.xbe"])?
        .bytes(file, MAX_XBE)
}

/// Reject component syntax that could become a host path or Windows device.
pub fn valid_component(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with(['.', ' '])
        && name
            .bytes()
            .all(|b| (32..127).contains(&b) && !br#"\/:*?"<>|"#.contains(&b))
        && !matches!(
            stem.as_str(),
            "CON" | "AUX" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
        )
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}
pub fn regular_component(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid("reparse point"));
        }
    }
    if !meta.is_file() && !meta.is_dir() {
        return Err(invalid("non-regular path"));
    }
    Ok(meta)
}
fn loose(root: &Path, parts: &[&str]) -> io::Result<PathBuf> {
    let mut path = root.to_owned();
    for (i, part) in parts.iter().enumerate() {
        let mut found = None;
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            if entry.file_name().eq_ignore_ascii_case(part) {
                if found.is_some() {
                    return Err(invalid("ambiguous filename"));
                }
                found = Some(entry.path())
            }
        }
        path = found.ok_or(io::ErrorKind::NotFound)?;
        let meta = regular_component(&path)?;
        if meta.is_file() != (i + 1 == parts.len()) {
            return Err(invalid("incorrect path type"));
        }
    }
    if !path.canonicalize()?.starts_with(root) {
        return Err(invalid("outside content root"));
    }
    Ok(path)
}

enum Source {
    Folder(PathBuf),
    Disc(File, Volume),
}
pub struct Media(Source);
pub struct Asset {
    file: File,
    range: Extent,
}
impl Asset {
    pub fn size(&self) -> u64 {
        self.range.size
    }
    pub fn read_at(&mut self, offset: u64, out: &mut [u8]) -> io::Result<usize> {
        let n = (out.len() as u64).min(self.range.size.saturating_sub(offset)) as usize;
        if n != 0 {
            self.file
                .seek(SeekFrom::Start(self.range.offset + offset))?;
            self.file.read_exact(&mut out[..n])?;
        }
        Ok(n)
    }
}
impl Media {
    pub fn image_bytes(&self) -> Option<u64> {
        match &self.0 {
            Source::Folder(_) => None,
            Source::Disc(_, volume) => Some(volume.total - volume.base),
        }
    }
    /// Restore streams only within a mount selected by the host.
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self(match &self.0 {
            Source::Folder(path) => Source::Folder(path.clone()),
            Source::Disc(file, volume) => Source::Disc(file.try_clone()?, *volume),
        }))
    }
    pub fn load(path: &Path) -> io::Result<(Vec<u8>, Self)> {
        let path = path.canonicalize()?;
        let path = if path.is_dir() {
            loose(&path, &["default.xbe"])?
        } else {
            path
        };
        if !regular_component(&path)?.is_file() {
            return Err(invalid("invalid file type"));
        }
        let mut file = File::open(&path)?;
        let mut magic = [0; 4];
        file.read_exact(&mut magic)?;
        if &magic == b"XBEH" {
            let section = Extent {
                offset: 0,
                size: file.metadata()?.len(),
            };
            let root = path.parent().ok_or(invalid("missing content root"))?;
            Ok((
                section.bytes(&mut file, MAX_XBE)?,
                Self(Source::Folder(root.to_owned())),
            ))
        } else {
            let volume = Volume::mount(&mut file)?;
            let data = volume
                .lookup(&mut file, &["default.xbe"])?
                .bytes(&mut file, MAX_XBE)?;
            Ok((data, Self(Source::Disc(file, volume))))
        }
    }
    pub fn open(&mut self, parts: &[&str]) -> io::Result<Asset> {
        if parts.is_empty() || parts.len() > 32 || !parts.iter().all(|s| valid_component(s)) {
            return Err(invalid("invalid guest path"));
        }
        match &mut self.0 {
            Source::Folder(root) => {
                let file = File::open(loose(root, parts)?)?;
                let range = Extent {
                    offset: 0,
                    size: file.metadata()?.len(),
                };
                Ok(Asset { file, range })
            }
            Source::Disc(file, volume) => {
                let range = volume.lookup(file, parts)?;
                Ok(Asset {
                    file: file.try_clone()?,
                    range,
                })
            }
        }
    }
}
pub fn open(path: &Path) -> io::Result<Vec<u8>> {
    Media::load(path).map(|(data, _)| data)
}
