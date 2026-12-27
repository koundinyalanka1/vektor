//! DOS-device links only resolve to normalized keys under a virtual volume.
//! Each open handle captures its target so remounting a letter cannot change
//! earlier queries or retarget a file already opened through the link.
use super::*;
use vektor_common::snapshot::{Decoder, Snapshot, StateError, StateResult, put_blob};

const DOS: u32 = 0xffff_fffd;
const SMALL: u32 = 0xc0000023;
const END: u32 = 0x8000001a;
const TYPE_MISMATCH: u32 = 0xc0000024;

pub(super) struct Namespace {
    links: BTreeMap<u8, String>,
    pub(super) open: BTreeMap<u32, Option<String>>,
}

impl Default for Namespace {
    fn default() -> Self {
        Self {
            links: b"dtuxyz"
                .iter()
                .map(|&c| (c, format!("{}/", char::from(c))))
                .collect(),
            open: BTreeMap::new(),
        }
    }
}

pub(super) fn counted(mem: &XboxMemory, ptr: u32) -> Nt<String> {
    let mut name = [0; 8];
    mem.copy_from_guest(ptr, &mut name).map_err(|_| ACCESS)?;
    let len = u16::from_le_bytes([name[0], name[1]]);
    if len == 0 || len > 1024 || len > u16::from_le_bytes([name[2], name[3]]) {
        return Err(INVALID_NAME);
    }
    let mut path = vec![0; len as usize];
    mem.copy_from_guest(
        u32::from_le_bytes(name[4..8].try_into().unwrap()),
        &mut path,
    )
    .map_err(|_| ACCESS)?;
    Ok(std::str::from_utf8(&path)
        .map_err(|_| INVALID_NAME)?
        .to_ascii_lowercase()
        .replace('\\', "/"))
}
fn attributes(mem: &XboxMemory, p: u32) -> Nt<(u32, u32)> {
    let mut bytes = [0; 12];
    mem.copy_from_guest(p, &mut bytes).map_err(|_| ACCESS)?;
    Ok((
        u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
    ))
}
fn letter(path: &str) -> Nt<u8> {
    match path.strip_prefix("/??/").unwrap_or(path).as_bytes() {
        [c @ b'a'..=b'z', b':'] => Ok(*c),
        _ => Err(INVALID_NAME),
    }
}

pub(super) fn valid_key(key: &str) -> bool {
    let Some((drive, tail)) = key.split_once('/') else {
        return false;
    };
    key.len() <= 1024
        && matches!(drive, "c" | "d" | "t" | "u" | "x" | "y" | "z")
        && !key.bytes().any(|b| b.is_ascii_uppercase())
        && (tail.is_empty()
            || (tail.split('/').count() <= 32 && tail.split('/').all(valid_component)))
}
fn root(volume: &str, title: &str) -> String {
    match volume {
        "c" => r"\Device\Harddisk0\Partition2".into(),
        "d" => r"\Device\CdRom0".into(),
        "t" => format!(r"\Device\Harddisk0\Partition1\TDATA\{title}"),
        "u" => format!(r"\Device\Harddisk0\Partition1\UDATA\{title}"),
        _ => format!(
            r"\Device\Harddisk0\Partition{}",
            volume.as_bytes()[0] - b'x' + 3
        ),
    }
}
fn device(path: &str, title: &str) -> Nt<String> {
    let path = path.strip_suffix('/').unwrap_or(path);
    for volume in ["c", "d", "t", "u", "x", "y", "z", "partition1"] {
        let prefix = if volume == "partition1" {
            "/device/harddisk0/partition1".into()
        } else {
            root(volume, title).to_ascii_lowercase().replace('\\', "/")
        };
        if let Some(rest) = path.strip_prefix(&prefix) {
            let tail = if rest.is_empty() {
                ""
            } else if let Some(name) = rest.strip_prefix('/') {
                name
            } else {
                continue;
            };
            let drive = if volume == "partition1" { "u" } else { volume };
            let key = format!("{drive}/{tail}");
            return valid_key(&key).then_some(key).ok_or(INVALID_NAME);
        }
    }
    Err(INVALID_NAME)
}

impl Storage {
    fn object_name(&self, mem: &XboxMemory, ptr: u32) -> Nt<String> {
        let (parent, name) = attributes(mem, ptr)?;
        if parent == 0 {
            return counted(mem, name);
        }
        if parent != DOS && !matches!(self.namespace.open.get(&parent), Some(None)) {
            return Err(NOT_SUPPORTED);
        }
        if name == 0 {
            return Ok("/??".into());
        }
        let s = counted(mem, name)?;
        if s.starts_with('/') {
            return Err(INVALID_NAME);
        }
        Ok(format!("/??/{s}"))
    }
    pub(super) fn key(&self, mem: &XboxMemory, attrs: u32) -> Nt<String> {
        let (parent, name) = attributes(mem, attrs)?;
        if let Some(file) = self.files.get(&parent) {
            if !file.key.ends_with('/') {
                return Err(INVALID_HANDLE);
            }
            let part = counted(mem, name)?;
            if part.starts_with('/') {
                return Err(INVALID_NAME);
            }
            let key = format!("{}{}", file.key, part.strip_suffix('/').unwrap_or(&part));
            return valid_key(&key).then_some(key).ok_or(INVALID_NAME);
        }
        let path = self.object_name(mem, attrs)?;
        if path.starts_with("/device/") {
            return device(&path, &self.title);
        }
        let path = path.strip_prefix("/??/").unwrap_or(&path);
        let (drive, tail) = path.split_once('/').unwrap_or((path, ""));
        let base = self.namespace.links.get(&letter(drive)?).ok_or(MISSING)?;
        if tail.starts_with('/') {
            return Err(INVALID_NAME);
        }
        let key = if tail.is_empty() {
            base.clone()
        } else {
            format!(
                "{}/{}",
                base.trim_end_matches('/'),
                tail.strip_suffix('/').unwrap_or(tail)
            )
        };
        valid_key(&key).then_some(key).ok_or(INVALID_NAME)
    }
    fn target(&self, key: &str) -> String {
        let (drive, tail) = key.split_once('/').unwrap();
        let mut full = root(drive, &self.title);
        if !tail.is_empty() {
            full.push('\\');
            full.push_str(&tail.replace('/', r"\"));
        }
        full
    }

    pub(crate) fn namespace_call(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
        handle: u32,
    ) -> Nt<u32> {
        match n {
            67 | 69 => {
                let drive = letter(&counted(mem, a[0])?)?;
                if n == 69 {
                    self.namespace.links.remove(&drive).ok_or(MISSING)?;
                } else {
                    let base = device(&counted(mem, a[1])?, &self.title)?;
                    if self.namespace.links.contains_key(&drive) {
                        return Err(COLLISION);
                    }
                    self.namespace.links.insert(drive, base);
                }
            }
            201 | 203 => {
                let path = self.object_name(mem, a[1])?;
                let dest = if n == 201 {
                    if !matches!(path.as_str(), "/??" | "/??/") {
                        return Err(MISSING);
                    }
                    None
                } else {
                    Some(
                        self.namespace
                            .links
                            .get(&letter(&path)?)
                            .ok_or(MISSING)?
                            .clone(),
                    )
                };
                mem.write_word(a[0], handle).map_err(|_| ACCESS)?;
                self.namespace.open.insert(handle, dest);
            }
            208 => {
                if self
                    .namespace
                    .open
                    .get(&a[0])
                    .ok_or(INVALID_HANDLE)?
                    .is_some()
                {
                    return Err(TYPE_MISMATCH);
                }
                let i = if a[3] as u8 != 0 {
                    0
                } else {
                    mem.read_word(a[4]).map_err(|_| ACCESS)?
                };
                let c = self.namespace.links.keys().nth(i as usize).ok_or(END)?;
                mem.validate(a[4], 4, true).map_err(|_| ACCESS)?;
                if a[5] != 0 {
                    mem.write_word(a[5], 14).map_err(|_| ACCESS)?;
                }
                if a[2] < 14 {
                    return Err(SMALL);
                }
                let mut data = [0; 14];
                data[..4].copy_from_slice(&0x00020002u32.to_le_bytes());
                data[4..8].copy_from_slice(&a[1].wrapping_add(12).to_le_bytes());
                data[8..12].copy_from_slice(&super::super::SYMLINK_TYPE.to_le_bytes());
                data[12..].copy_from_slice(&[c.to_ascii_uppercase(), b':']);
                mem.copy_to_guest(a[1], &data).map_err(|_| ACCESS)?;
                mem.write_word(a[4], i + 1).map_err(|_| ACCESS)?;
            }
            215 => {
                let key = self
                    .namespace
                    .open
                    .get(&a[0])
                    .ok_or(INVALID_HANDLE)?
                    .as_deref()
                    .ok_or(TYPE_MISMATCH)?;
                let dest = self.target(key);
                let len = dest.len() as u32;
                let capacity = mem.read_word(a[1]).map_err(|_| ACCESS)? >> 16;
                if a[2] != 0 {
                    mem.write_word(a[2], len).map_err(|_| ACCESS)?;
                }
                if capacity < len {
                    return Err(SMALL);
                }
                mem.validate(a[1], 8, true).map_err(|_| ACCESS)?;
                let buffer = mem.read_word(a[1] + 4).map_err(|_| ACCESS)?;
                mem.copy_to_guest(buffer, dest.as_bytes())
                    .map_err(|_| ACCESS)?;
                mem.write_word(a[1], capacity << 16 | len)
                    .map_err(|_| ACCESS)?;
            }
            _ => return Err(NOT_SUPPORTED),
        }
        Ok(0)
    }
}

impl Snapshot for Namespace {
    fn encode(&self, out: &mut Vec<u8>) {
        (self.links.len() as u32).encode(out);
        for (letter, key) in &self.links {
            letter.encode(out);
            put_blob(out, key.as_bytes());
        }
        (self.open.len() as u32).encode(out);
        for (handle, target) in &self.open {
            handle.encode(out);
            put_blob(out, target.as_deref().unwrap_or("").as_bytes());
        }
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        fn read(input: &mut Decoder<'_>, directory: bool) -> StateResult<Option<String>> {
            let s = std::str::from_utf8(input.blob(1024)?).map_err(|_| StateError::Corrupt)?;
            if directory && s.is_empty() {
                return Ok(None);
            }
            if !valid_key(s) {
                return Err(StateError::Corrupt);
            }
            Ok(Some(s.into()))
        }
        let mut links = BTreeMap::new();
        let mut open = BTreeMap::new();
        for _ in 0..input.count(26)? {
            let c = input.read::<u8>()?;
            if !c.is_ascii_lowercase()
                || links
                    .insert(c, read(input, false)?.ok_or(StateError::Corrupt)?)
                    .is_some()
            {
                return Err(StateError::Corrupt);
            }
        }
        for _ in 0..input.count(4096)? {
            let h = input.read::<u32>()?;
            if h == 0 || h % 4 != 0 || open.insert(h, read(input, true)?).is_some() {
                return Err(StateError::Corrupt);
            }
        }
        Ok(Self { links, open })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;
    const P: u32 = vektor_mem::KERNEL + 8192;
    fn name(mem: &mut XboxMemory, p: u32, s: &str) {
        mem.write_word(p, s.len() as u32 * 65537).unwrap();
        mem.write_word(p + 4, p + 8).unwrap();
        mem.copy_to_guest(p + 8, s.as_bytes()).unwrap();
    }
    #[test]
    fn old_link_handles_survive_rebind_and_checkpoint() {
        let mut m = XboxMemory::new(RamSize::Retail);
        let mut s = Storage::default();
        m.write_word(P + 4, P + 32).unwrap();
        name(&mut m, P + 32, r"\??\Q:");
        name(&mut m, P + 128, r"\Device\CdRom0\Art");
        assert_eq!(s.namespace_call(67, &[P + 32, P + 128], &mut m, 0), Ok(0));
        assert_eq!(
            s.namespace_call(67, &[P + 32, P + 128], &mut m, 0),
            Err(COLLISION)
        );
        s.namespace_call(203, &[P + 16, P], &mut m, 12).unwrap();
        assert_eq!(m.read_word(P + 16), Ok(12));
        name(&mut m, P + 32, r"q:\tile.bin");
        assert_eq!(s.key(&m, P).unwrap(), "d/art/tile.bin");
        name(&mut m, P + 32, r"\??\q:");
        s.namespace_call(69, &[P + 32], &mut m, 0).unwrap();
        assert_eq!(
            s.namespace_call(203, &[P + 16, P], &mut m, 16),
            Err(MISSING)
        );
        name(&mut m, P + 128, r"\Device\Harddisk0\Partition3");
        s.namespace_call(67, &[P + 32, P + 128], &mut m, 0).unwrap();
        let mut bytes = vec![];
        s.save(&mut bytes);
        let mut other = s.restore(&mut Decoder::new(&bytes)).unwrap();
        name(&mut m, P + 32, r"Q:\tile.bin");
        assert_eq!(other.key(&m, P).unwrap(), "x/tile.bin");
        let args = [12, P + 256, P + 264];
        assert_eq!(other.namespace_call(215, &args, &mut m, 0), Err(SMALL));
        let expected = br"\Device\CdRom0\art";
        assert_eq!(m.read_word(P + 264), Ok(expected.len() as u32));
        m.write_word(P + 256, 128 << 16).unwrap();
        m.write_word(P + 260, P + 272).unwrap();
        other.namespace_call(215, &args, &mut m, 0).unwrap();
        let mut out = [0; 18];
        m.copy_from_guest(P + 272, &mut out).unwrap();
        assert_eq!(&out, expected);
        assert!(other.close(12));
        assert_eq!(
            other.namespace_call(215, &args, &mut m, 0),
            Err(INVALID_HANDLE)
        );
        assert_eq!(
            s.restore(&mut Decoder::new(&bytes[..bytes.len() - 1]))
                .err(),
            Some(StateError::Corrupt)
        );
    }

    #[test]
    fn enumerate_dos_directory_and_reject_paths_outside_guest_volumes() {
        let mut m = XboxMemory::new(RamSize::Retail);
        let mut s = Storage::default();
        m.write_word(P, DOS).unwrap();
        s.namespace_call(201, &[P + 16, P], &mut m, 8).unwrap();
        let mut a = [8, P + 64, 13, 1, P + 20, P + 24];
        assert_eq!(s.namespace_call(208, &a, &mut m, 0), Err(SMALL));
        assert_eq!(m.read_word(P + 20), Ok(0));
        assert_eq!(m.read_word(P + 24), Ok(14));
        a[2] = 14;
        for &drive in b"DTUXYZ" {
            s.namespace_call(208, &a, &mut m, 0).unwrap();
            assert_eq!(m.read_word(P + 68), Ok(P + 76));
            assert_eq!(
                m.read_word(P + 76),
                Ok(u32::from_le_bytes([drive, b':', 0, 0]))
            );
            a[3] = 0;
        }
        assert_eq!(s.namespace_call(208, &a, &mut m, 0), Err(END));
        name(&mut m, P + 32, r"\??\A:");
        for dest in [
            r"U:\a",
            r"\Device\CdRom0\..\private",
            r"\Device\Harddisk0\Partition5\a:b",
            r"/etc",
            r"\??\A:",
        ] {
            name(&mut m, P + 128, dest);
            assert_eq!(
                s.namespace_call(67, &[P + 32, P + 128], &mut m, 0),
                Err(INVALID_NAME)
            );
        }
    }
}
