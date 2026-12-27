//! Xbox byte streams. The guest never supplies an absolute host path.
mod information;
mod requests;
use super::{ACCESS, INVALID, INVALID_HANDLE, NO_MEMORY, NOT_SUPPORTED};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::PathBuf,
};
use vektor_loader::{Asset, Media, regular_component, valid_component};
use vektor_mem::XboxMemory;
const MISSING: u32 = 0xc0000034;
const COLLISION: u32 = 0xc0000035;
const SHARING: u32 = 0xc0000043;
const DENIED: u32 = 0xc0000022;
const EOF: u32 = 0xc0000011;
const INVALID_NAME: u32 = 0xc0000033;
const MAX_IO: usize = 8 * 1024 * 1024;
const MAX_CACHE: usize = 32 * 1024 * 1024;
type Nt<T> = Result<T, u32>;

enum Data {
    Volume,
    Disc(Asset),
    Save,
}
struct OpenFile {
    data: Data,
    key: String,
    cursor: u64,
    rights: u32,
    share: u32,
    synchronous: bool,
}
#[derive(Default)]
pub(super) struct Storage {
    media: Option<Media>,
    root: Option<PathBuf>,
    title: String,
    files: BTreeMap<u32, OpenFile>,
    pending: std::collections::VecDeque<requests::Request>,
    cache: BTreeMap<String, Vec<u8>>,
}
impl Storage {
    pub fn mount(&mut self, media: Option<Media>, save: Option<PathBuf>, title: String) {
        self.media = media;
        self.root = save;
        self.title = title;
    }
    pub fn close(&mut self, handle: u32) -> bool {
        self.files.remove(&handle).is_some()
    }
    pub fn count(&self) -> usize {
        self.files.len()
    }
    fn key(mem: &XboxMemory, attrs: u32) -> Nt<String> {
        let mut obj = [0; 12];
        mem.copy_from_guest(attrs, &mut obj).map_err(|_| ACCESS)?;
        if obj[..4] != [0; 4] {
            return Err(NOT_SUPPORTED);
        }
        let mut name = [0; 8];
        mem.copy_from_guest(u32::from_le_bytes(obj[4..8].try_into().unwrap()), &mut name)
            .map_err(|_| ACCESS)?;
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
        let path = std::str::from_utf8(&path)
            .map_err(|_| INVALID_NAME)?
            .to_ascii_lowercase()
            .replace('\\', "/");
        let path = path.strip_prefix("/??/").unwrap_or(&path);
        let (drive, tail) = if let Some(dev) = path.strip_prefix("/device/") {
            let (name, tail) = dev
                .strip_prefix("harddisk0/")
                .map(|p| p.split_once('/').unwrap_or((p, "")))
                .unwrap_or_else(|| dev.split_once('/').unwrap_or((dev, "")));
            let drive = match (dev.starts_with("harddisk0/"), name) {
                (false, "cdrom0") => "d",
                (true, "partition1") => "u",
                (true, "partition3") => "x",
                (true, "partition4") => "y",
                (true, "partition5") => "z",
                _ => return Err(INVALID_NAME),
            };
            (drive, tail)
        } else if let Some(drive) = path.strip_suffix(':') {
            (drive, "")
        } else {
            path.split_once(":/").ok_or(INVALID_NAME)?
        };
        if !matches!(drive, "d" | "t" | "u" | "x" | "y" | "z")
            || tail.split('/').count() > 32
            || (!tail.is_empty() && !tail.split('/').all(valid_component))
        {
            return Err(INVALID_NAME);
        }
        Ok(format!("{drive}/{tail}"))
    }

    // Keep parent directories inside a frontend-selected root. Persist a whole
    // file via a new sibling and rename, so opening a file never truncates a link.
    fn backing(&self, key: &str, create: bool) -> Nt<Option<PathBuf>> {
        let Some(root) = &self.root else {
            return Ok(None);
        };
        let (drive, path) = key.split_once('/').ok_or(INVALID_NAME)?;
        let volume = match drive {
            "settings" if path == "console.dat" => "settings",
            "u" => "UDATA",
            "t" => "TDATA",
            "x" => "X",
            "y" => "Y",
            "z" => "Z",
            _ => return Err(DENIED),
        };
        if create {
            fs::create_dir_all(root).map_err(|_| DENIED)?;
        } else if !root.try_exists().map_err(|_| DENIED)? {
            return Ok(None);
        }
        let root = root.canonicalize().map_err(|_| DENIED)?;
        let mut parent = root.clone();
        let mut parts = path.split('/').collect::<Vec<_>>();
        let file = parts.pop().ok_or(INVALID_NAME)?;
        let title = (drive != "settings").then_some(self.title.as_str());
        for part in ["vektor", volume].into_iter().chain(title).chain(parts) {
            parent.push(part);
            if create {
                match fs::create_dir(&parent) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                    Err(_) => return Err(DENIED),
                }
            } else if !parent.try_exists().map_err(|_| DENIED)? {
                return Ok(None);
            }
            if !regular_component(&parent).is_ok_and(|m| m.is_dir()) {
                return Err(DENIED);
            }
        }
        if !parent.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
            return Err(DENIED);
        }
        let dest = parent.join(file);
        match regular_component(&dest) {
            Ok(m) if m.is_file() && m.len() <= MAX_IO as u64 => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(DENIED),
        }
        Ok(Some(dest))
    }
    fn commit(&mut self, key: &str, bytes: Vec<u8>) -> Nt<()> {
        let total = self
            .cache
            .iter()
            .filter(|(k, _)| *k != key)
            .map(|(_, v)| v.len())
            .sum::<usize>();
        if total + bytes.len() > MAX_CACHE
            || (!self.cache.contains_key(key) && self.cache.len() >= 1024)
        {
            return Err(NO_MEMORY);
        }
        self.persist(key, &bytes)?;
        self.cache.insert(key.to_owned(), bytes);
        Ok(())
    }
    pub(super) fn read_settings(&self) -> Option<[u8; 84]> {
        // A cold load without persistent settings must not create a save tree.
        let root = self.root.as_ref()?;
        if !root.join("vektor/settings/console.dat").exists() {
            return None;
        }
        let path = self.backing("settings/console.dat", false).ok()??;
        let mut data = [0; 84];
        let mut f = fs::File::open(path).ok()?;
        if f.metadata().ok()?.len() != data.len() as u64 {
            return None;
        }
        io::Read::read_exact(&mut f, &mut data).ok()?;
        Some(data)
    }
    pub(super) fn write_settings(&self, bytes: &[u8; 84]) -> Nt<()> {
        self.persist("settings/console.dat", bytes)
    }
    fn persist(&self, key: &str, bytes: &[u8]) -> Nt<()> {
        if let Some(dest) = self.backing(key, true)? {
            let tmp = dest.with_file_name(format!(".vektor-{}-pending", std::process::id()));
            if tmp == dest {
                return Err(INVALID_NAME);
            }
            let mut f = fs::File::create_new(&tmp).map_err(|_| DENIED)?;
            let written = f.write_all(bytes).and_then(|_| f.sync_all());
            drop(f);
            if written.and_then(|_| fs::rename(&tmp, &dest)).is_err() {
                let _ = fs::remove_file(&tmp);
                return Err(DENIED);
            }
        }
        Ok(())
    }
    fn open(&mut self, mem: &mut XboxMemory, args: &[u32], create: bool, handle: u32) -> Nt<u32> {
        let (share, disp, options) = if create {
            (args[6], args[7], args[8])
        } else {
            (args[4], 1, args[5])
        };
        if options & 0x1000 != 0 || disp > 5 {
            return Err(NOT_SUPPORTED);
        }
        if create && args[4] != 0 && offset(mem, args[4])? != 0 {
            return Err(NOT_SUPPORTED);
        }
        mem.validate(args[0], 4, true).map_err(|_| ACCESS)?;
        let key = Self::key(mem, args[2])?;
        let rights =
            u32::from(args[1] & 0x90000001 != 0) | (u32::from(args[1] & 0x50000002 != 0) << 1);
        if self
            .files
            .values()
            .any(|f| f.key == key && ((f.rights & !share) != 0 || (rights & !f.share) != 0))
        {
            return Err(SHARING);
        }
        let (data, info) = if key.ends_with('/') {
            if (key == "d/" && rights & 2 != 0) || !matches!(disp, 1 | 3) {
                return Err(DENIED);
            }
            (Data::Volume, 1)
        } else if options & 1 != 0 {
            return Err(NOT_SUPPORTED);
        } else if let Some(path) = key.strip_prefix("d/") {
            if rights & 2 != 0 || !matches!(disp, 1 | 3) {
                return Err(DENIED);
            }
            let file = self
                .media
                .as_mut()
                .ok_or(MISSING)?
                .open(&path.split('/').collect::<Vec<_>>())
                .map_err(|_| MISSING)?;
            (Data::Disc(file), 1)
        } else {
            if !self.cache.contains_key(&key) {
                if let Some(dest) = self.backing(&key, false)? {
                    match fs::read(dest) {
                        Ok(bytes) => {
                            if self.cache.len() >= 1024
                                || self.cache.values().map(Vec::len).sum::<usize>() + bytes.len()
                                    > MAX_CACHE
                            {
                                return Err(NO_MEMORY);
                            }
                            self.cache.insert(key.clone(), bytes);
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                        Err(_) => return Err(DENIED),
                    }
                }
            }
            let exists = self.cache.contains_key(&key);
            let info = match (exists, disp) {
                (false, 1 | 4) => return Err(MISSING),
                (true, 2) => return Err(COLLISION),
                (true, 1 | 3) => 1,
                _ => {
                    if rights & 2 == 0 {
                        return Err(DENIED);
                    }
                    self.commit(&key, vec![])?;
                    if !exists {
                        2
                    } else if disp == 0 {
                        0
                    } else {
                        3
                    }
                }
            };
            (Data::Save, info)
        };
        self.files.insert(
            handle,
            OpenFile {
                data,
                key,
                cursor: 0,
                synchronous: options & 0x30 != 0,
                rights,
                share,
            },
        );
        mem.write_word(args[0], handle).map_err(|_| ACCESS)?;
        Ok(info)
    }
    fn position(&self, mem: &XboxMemory, a: &[u32], write: bool) -> Nt<u64> {
        let file = self.files.get(&a[0]).ok_or(INVALID_HANDLE)?;
        if matches!(file.data, Data::Volume) {
            return Err(INVALID);
        }
        if file.rights & (if write { 2 } else { 1 }) == 0 {
            return Err(DENIED);
        }
        let n = a[6] as usize;
        if n > MAX_IO {
            return Err(INVALID);
        }
        mem.validate(a[5], n, !write).map_err(|_| ACCESS)?;
        let mut pos = if a[7] == 0 {
            file.cursor
        } else {
            offset(mem, a[7])?
        };
        if pos == u64::MAX - 1 {
            pos = file.cursor
        }
        if write && pos != u64::MAX && pos > (MAX_IO - n) as u64 || !write && pos > i64::MAX as u64
        {
            return Err(INVALID);
        }
        Ok(pos)
    }
    fn transfer(&mut self, mem: &mut XboxMemory, a: &[u32], write: bool, mut pos: u64) -> Nt<u32> {
        let file = self.files.get_mut(&a[0]).ok_or(INVALID_HANDLE)?;
        let n = a[6] as usize;
        if n > MAX_IO {
            return Err(INVALID);
        }
        if n == 0 {
            return Ok(0);
        }
        let mut buf = vec![0; n];
        if write {
            let key = file.key.clone();
            let mut bytes = self.cache.get(&key).ok_or(DENIED)?.clone();
            if pos == u64::MAX {
                pos = bytes.len() as u64
            }
            if pos > (MAX_IO - n) as u64 {
                return Err(INVALID);
            }
            mem.copy_from_guest(a[5], &mut buf).map_err(|_| ACCESS)?;
            let end = pos as usize + n;
            bytes.resize(bytes.len().max(end), 0);
            bytes[pos as usize..end].copy_from_slice(&buf);
            self.commit(&key, bytes)?;
            self.files.get_mut(&a[0]).ok_or(INVALID_HANDLE)?.cursor = end as u64;
            Ok(n as u32)
        } else {
            if pos > i64::MAX as u64 {
                return Err(INVALID);
            }
            let count = match &mut file.data {
                Data::Volume => return Err(INVALID),
                Data::Disc(asset) => asset.read_at(pos, &mut buf).map_err(|_| DENIED)?,
                Data::Save => {
                    let bytes = self.cache.get(&file.key).ok_or(MISSING)?;
                    let start = pos.min(bytes.len() as u64) as usize;
                    let count = n.min(bytes.len() - start);
                    buf[..count].copy_from_slice(&bytes[start..start + count]);
                    count
                }
            };
            if count == 0 {
                return Err(EOF);
            }
            mem.copy_to_guest(a[5], &buf[..count]).map_err(|_| ACCESS)?;
            file.cursor = pos + count as u64;
            Ok(count as u32)
        }
    }
    pub fn call(&mut self, n: u16, a: &[u32], mem: &mut XboxMemory, handle: u32) -> u32 {
        let iosb = if matches!(n, 190 | 202) { a[3] } else { a[4] };
        if mem.validate(iosb, 8, true).is_err() {
            return ACCESS;
        }
        let result = match n {
            190 | 202 => self.open(mem, a, n == 190, handle),
            219 | 236 => self
                .position(mem, a, n == 236)
                .and_then(|pos| self.transfer(mem, a, n == 236, pos)),
            _ => Err(NOT_SUPPORTED),
        };
        Self::publish(mem, iosb, result)
    }
    fn publish(mem: &mut XboxMemory, iosb: u32, result: Nt<u32>) -> u32 {
        let (status, info) = match result {
            Ok(v) => (0u32, v),
            Err(e) => (e, 0),
        };
        if mem
            .write_word(iosb, status)
            .and_then(|_| mem.write_word(iosb + 4, info))
            .is_err()
        {
            return ACCESS;
        }
        status
    }
}
fn offset(mem: &XboxMemory, p: u32) -> Nt<u64> {
    let mut bytes = [0; 8];
    mem.copy_from_guest(p, &mut bytes).map_err(|_| ACCESS)?;
    Ok(u64::from_le_bytes(bytes))
}

impl Storage {
    pub(super) fn save(&self, out: &mut Vec<u8>) {
        use vektor_common::snapshot::{Snapshot, put_blob};
        (self.cache.len() as u32).encode(out);
        for (key, bytes) in &self.cache {
            put_blob(out, key.as_bytes());
            put_blob(out, bytes);
        }
        (self.files.len() as u32).encode(out);
        for (handle, file) in &self.files {
            handle.encode(out);
            put_blob(out, file.key.as_bytes());
            file.cursor.encode(out);
            file.rights.encode(out);
            file.share.encode(out);
            file.synchronous.encode(out);
        }
        (self.pending.len() as u32).encode(out);
        for request in &self.pending {
            request.encode(out)
        }
    }
    pub(super) fn handles(&self) -> impl Iterator<Item = u32> + '_ {
        self.files.keys().copied()
    }
    pub(super) fn restore(
        &self,
        input: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        use vektor_common::snapshot::{
            Decoder,
            StateError::{Corrupt, Media},
            StateResult,
        };
        fn key(input: &mut Decoder<'_>) -> StateResult<String> {
            let name = std::str::from_utf8(input.blob(1024)?).map_err(|_| Corrupt)?;
            let (drive, tail) = name.split_once('/').ok_or(Corrupt)?;
            if !matches!(drive, "d" | "u" | "t" | "x" | "y" | "z")
                || tail.split('/').count() > 32
                || name.bytes().any(|b| b.is_ascii_uppercase())
                || (!tail.is_empty() && !tail.split('/').all(valid_component))
            {
                return Err(Corrupt);
            }
            Ok(name.to_owned())
        }
        // Keep the trusted mount and title from the running machine. Never
        // create host files, rename saves or publish cache contents on load.
        let mut candidate = Self {
            media: self
                .media
                .as_ref()
                .map(|m| m.try_clone())
                .transpose()
                .map_err(|_| Media)?,
            root: self.root.clone(),
            title: self.title.clone(),
            ..Self::default()
        };
        let mut remaining = MAX_CACHE;
        for _ in 0..input.count(1024)? {
            let name = key(input)?;
            let bytes = input.blob(remaining.min(MAX_IO))?;
            remaining -= bytes.len();
            if name.ends_with('/')
                || name.starts_with("d/")
                || candidate.cache.insert(name, bytes.to_vec()).is_some()
            {
                return Err(Corrupt);
            }
        }
        for _ in 0..input.count(4096)? {
            let handle = input.read()?;
            let name = key(input)?;
            let cursor = input.read()?;
            let rights = input.read::<u32>()?;
            let share = input.read::<u32>()?;
            let synchronous = input.version() < 17 || input.read()?;
            if rights > 3
                || candidate.files.contains_key(&handle)
                || candidate.files.values().any(|f| {
                    f.key == name && ((f.rights & !share) != 0 || (rights & !f.share) != 0)
                })
            {
                return Err(Corrupt);
            }
            let data = if name.ends_with('/') {
                if cursor != 0 || (name == "d/" && rights & 2 != 0) {
                    return Err(Corrupt);
                }
                Data::Volume
            } else if let Some(tail) = name.strip_prefix("d/") {
                if rights & 2 != 0 {
                    return Err(Corrupt);
                }
                Data::Disc(
                    candidate
                        .media
                        .as_mut()
                        .ok_or(Media)?
                        .open(&tail.split('/').collect::<Vec<_>>())
                        .map_err(|_| Media)?,
                )
            } else {
                if !candidate.cache.contains_key(&name) || cursor > MAX_IO as u64 {
                    return Err(Corrupt);
                }
                Data::Save
            };
            candidate.files.insert(
                handle,
                OpenFile {
                    data,
                    key: name,
                    synchronous,
                    cursor,
                    rights,
                    share,
                },
            );
        }
        if input.version() >= 17 {
            candidate.restore_requests(input)?;
        }
        Ok(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;
    use vektor_mem::KERNEL;
    const BASE: u32 = KERNEL + 0x5000;
    fn object(m: &mut XboxMemory, name: &str) {
        m.write_word(BASE + 4, BASE + 16).unwrap();
        m.write_word(BASE + 16, (name.len() as u32) * 0x10001)
            .unwrap();
        m.write_word(BASE + 20, BASE + 32).unwrap();
        m.copy_to_guest(BASE + 32, name.as_bytes()).unwrap();
    }
    #[test]
    fn no_parent_devices_or_streams() {
        let mut m = XboxMemory::new(RamSize::Retail);
        for path in [
            r"D:\..\pass",
            r"U:\foo:bar",
            r"U:\Con.dat",
            r"T:\bad.",
            r"X:\\a",
            r"Z:\a\..\b",
            "Y:\\name\0",
        ] {
            object(&mut m, path);
            assert_eq!(Storage::key(&m, BASE), Err(INVALID_NAME));
        }
        for path in [
            r"D:\Art\Test",
            r"\Device\CdRom0\ART\Test",
            r"\??\D:\Art\Test",
        ] {
            object(&mut m, path);
            assert_eq!(Storage::key(&m, BASE).unwrap(), "d/art/test");
        }
    }
    #[test]
    fn restore_keeps_cursors_and_rejects_untrusted_paths() {
        use vektor_common::snapshot::{Decoder, StateError};
        let mut s = Storage::default();
        s.cache.insert("u/file".into(), vec![1, 2, 3, 4]);
        s.files.insert(
            4,
            OpenFile {
                key: "u/file".into(),
                data: Data::Save,
                cursor: 2,
                rights: 3,
                synchronous: false,
                share: 0,
            },
        );
        let mut bytes = vec![];
        s.save(&mut bytes);
        let t = s.restore(&mut Decoder::new(&bytes)).unwrap();
        assert_eq!(t.files[&4].cursor, 2);
        assert_eq!(&t.cache["u/file"], &[1, 2, 3, 4]);
        for name in [b"u/../x", b"u/COM1", b"u/x:/y", b"u/x//y", b"d/file"] {
            bytes[8..14].copy_from_slice(name);
            assert!(matches!(
                s.restore(&mut Decoder::new(&bytes)),
                Err(StateError::Corrupt)
            ));
        }
    }

    #[test]
    fn volume_handles_survive_restore_and_cannot_be_truncated() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut s = Storage::default();
        let (io, buf) = (BASE + 256, BASE + 512);
        for (i, path) in [r"\Device\CdRom0", r"U:\", r"\Device\Harddisk0\Partition4"]
            .into_iter()
            .enumerate()
        {
            object(&mut mem, path);
            let h = 4 + i as u32 * 4;
            let open = [BASE + 240, 0x80000000, BASE, io, 3, 0x21];
            assert_eq!(s.call(202, &open, &mut mem, h), 0);
            assert_eq!(s.information(211, &[h, io, buf, 24, 5], &mut mem), Ok(0));
            assert_eq!(mem.read_word(buf + 20), Ok(0x100));
            assert_eq!(
                s.information(226, &[h, io, buf, 8, 20], &mut mem),
                Ok(INVALID)
            );
            assert_eq!(
                s.call(219, &[h, 0, 0, 0, io, buf, 4, 0], &mut mem, 0),
                INVALID
            );
        }
        let mut bytes = Vec::new();
        s.save(&mut bytes);
        let mut s = s
            .restore(&mut vektor_common::snapshot::Decoder::new(&bytes))
            .unwrap();
        for (h, fs) in [(4, "XDVDFS"), (8, "FATX"), (12, "FATX")] {
            assert_eq!(s.information(218, &[h, io, buf, 24, 5], &mut mem), Ok(0));
            let mut name = vec![0; fs.len()];
            mem.copy_from_guest(buf + 12, &mut name).unwrap();
            assert_eq!(name, fs.as_bytes());
        }
        assert!(s.cache.is_empty());
    }

    #[test]
    fn queries_never_create_files_and_rejected_sizes_preserve_the_save() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let root = std::env::temp_dir().join(format!("vektor-query-{}", std::process::id()));
        let mut s = Storage {
            root: Some(root.clone()),
            ..Default::default()
        };
        let (io, buf) = (BASE + 256, BASE + 512);
        object(&mut mem, r"U:\missing\data");
        assert_eq!(s.information(210, &[BASE, buf], &mut mem), Err(MISSING));
        assert!(!root.exists());
        s.root = None;
        assert_eq!(
            s.call(
                190,
                &[BASE + 240, 0xc0000000, BASE, io, 0, 0, 0, 3, 0x60],
                &mut mem,
                4
            ),
            0
        );
        mem.write_word(buf, MAX_IO as u32 + 1).unwrap();
        assert_eq!(
            s.information(226, &[4, io, buf, 8, 20], &mut mem),
            Ok(INVALID)
        );
        assert_eq!(
            s.information(226, &[4, io, 0xfffffff8, 8, 20], &mut mem),
            Ok(ACCESS)
        );
        assert!(s.cache["u/missing/data"].is_empty());
        assert_eq!(
            s.information(211, &[4, io, buf, 23, 5], &mut mem),
            Ok(0xc0000004)
        );
        assert_eq!(mem.read_word(buf), Ok(MAX_IO as u32 + 1));
        assert_eq!(mem.read_word(io + 4), Ok(0));
        assert_eq!(s.information(211, &[4, io, buf, 32, 9], &mut mem), Ok(0));
        assert_eq!(mem.read_word(io + 4), Ok(17));
    }

    #[test]
    fn rejected_buffers_preserve_cursor_and_data() {
        let mut m = XboxMemory::new(RamSize::Retail);
        let mut s = Storage::default();
        let io = BASE + 256;
        let buf = BASE + 512;
        object(&mut m, r"U:\File");
        let create = [BASE + 240, 0xc0000000, BASE, io, 0, 0, 0, 3, 0x60];
        assert_eq!(s.call(190, &create, &mut m, 4), 0);
        assert_eq!(m.read_word(io + 4), Ok(2));
        assert_eq!(s.call(190, &create, &mut m, 8), SHARING);
        assert!(s.close(4));
        assert_eq!(s.call(190, &create, &mut m, 8), 0);
        assert_eq!(m.read_word(io + 4), Ok(1));
        m.write_word(buf, 0x11223344).unwrap();
        let mut rw = [8, 0, 0, 0, io, buf, 4, 0];
        assert_eq!(s.call(236, &rw, &mut m, 0), 0);
        rw[5] = KERNEL + 0x4000000 - 2;
        assert_eq!(s.call(236, &rw, &mut m, 0), ACCESS);
        assert_eq!(s.files[&8].cursor, 4);
        assert_eq!(&s.cache["u/file"], &[0x44, 0x33, 0x22, 0x11]);
        rw[5] = buf + 8;
        assert_eq!(s.call(219, &rw, &mut m, 0), EOF);
        rw[7] = buf + 32;
        assert_eq!(s.call(219, &rw, &mut m, 0), 0);
        assert_eq!(m.read_word(buf + 8), Ok(0x11223344));
        assert_eq!(m.read_word(io + 4), Ok(4));
        assert_eq!(
            s.call(219, &[4, 0, 0, 0, io, buf, 4, 0], &mut m, 0),
            INVALID_HANDLE
        );
        object(&mut m, r"D:\File");
        assert_eq!(s.call(190, &create, &mut m, 12), DENIED);
    }
}
