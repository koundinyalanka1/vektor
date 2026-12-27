//! Xbox directory records have counted byte names. Each open handle owns
//! a stable scan. A restart refreshes the listing from its mounted volume.
use super::*;
use crate::{BOOT_TIME, KernelState, Thread, threads::Object};
use std::collections::BTreeSet;
use vektor_common::snapshot::{Decoder, Snapshot, StateError::Corrupt, StateResult, put_blob};
use vektor_loader::DirectoryEntry;

const END: u32 = 0x80000006;
const SMALL: u32 = 0xc0000023;
const NOT_DIRECTORY: u32 = 0xc0000103;
const LIMIT: usize = 2 * 1024 * 1024;
const MAX_FOLDERS: usize = 1024;

#[derive(Default)]
pub(super) struct Directories {
    pub(super) scans: BTreeMap<u32, Scan>,
    created: BTreeSet<String>,
}
pub(super) struct Scan {
    pattern: String,
    entries: Vec<DirectoryEntry>,
    next: usize,
}
impl Scan {
    fn size(&self) -> usize {
        self.pattern.len()
            + self
                .entries
                .iter()
                .map(|e| e.name.len() + 16)
                .sum::<usize>()
    }
}

pub(super) fn valid_folder(key: &str) -> bool {
    key.len() <= 1024
        && key
            .strip_suffix('/')
            .is_some_and(|s| !s.ends_with('/') && namespace::valid_key(s))
}
fn valid_pattern(pattern: &str) -> bool {
    !pattern.is_empty()
        && pattern.len() <= 255
        && pattern
            .bytes()
            .all(|b| (32..127).contains(&b) && !br#"\/:"<>|"#.contains(&b))
}
fn matches(pattern: &str, name: &str) -> bool {
    if pattern == "*.*" {
        return true;
    }
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    let (mut i, mut j, mut after_star, mut retry) = (0, 0, None, 0);
    while j < n.len() {
        if p.get(i) == Some(&b'*') {
            i += 1;
            after_star = Some(i);
            retry = j;
        } else if p
            .get(i)
            .is_some_and(|&c| c == b'?' || c.eq_ignore_ascii_case(&n[j]))
        {
            i += 1;
            j += 1;
        } else if let Some(at) = after_star {
            retry += 1;
            j = retry;
            i = at;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == b'*')
}

impl Storage {
    fn entries(&mut self, dir: &str) -> Nt<Vec<DirectoryEntry>> {
        if readonly(dir) {
            if dir == "c/" && self.system.is_none() {
                return Ok(Vec::new());
            }
            let (_, path) = dir.split_once('/').ok_or(INVALID_NAME)?;
            let parts: Vec<_> = path.split_terminator('/').collect();
            return self.source(dir)?.list(&parts).map_err(|_| MISSING);
        }
        let mut rows = BTreeMap::new();
        if let Some(path) = self.parent(dir, false)? {
            for entry in vektor_loader::list_folder(&path).map_err(|_| DENIED)? {
                if !entry.name.starts_with(".vektor-") {
                    rows.insert(entry.name.to_ascii_lowercase(), entry);
                }
            }
        }
        // Dirty or restored save data is authoritative over the host file.
        for (key, bytes) in self
            .cache
            .iter()
            .map(|(k, v)| (k, v.len()))
            .chain(self.directories.created.iter().map(|k| (k, 0)))
        {
            let Some(tail) = key.strip_prefix(dir).filter(|s| !s.is_empty()) else {
                continue;
            };
            let name = tail.split('/').next().unwrap();
            let directory = tail.contains('/');
            if rows.get(name).is_some_and(|e| e.directory != directory) {
                return Err(COLLISION);
            }
            rows.insert(
                name.to_owned(),
                DirectoryEntry {
                    name: name.to_owned(),
                    directory,
                    size: if directory { 0 } else { bytes as u64 },
                },
            );
        }
        if rows.len() > 16384 {
            return Err(NO_MEMORY);
        }
        Ok(rows.into_values().collect())
    }

    pub(super) fn file_ancestor(&self, key: &str) -> bool {
        key.match_indices('/')
            .any(|(i, _)| self.cache.contains_key(&key[..i]))
    }

    pub(super) fn known_directory(&self, dir: &str) -> bool {
        self.cache.keys().any(|k| k.starts_with(dir))
            || self.directories.created.iter().any(|k| k.starts_with(dir))
    }

    pub(super) fn folder_exists(&mut self, dir: &str) -> Nt<bool> {
        if dir.len() == 2 {
            return Ok(true);
        }
        if !valid_folder(dir) {
            return Err(INVALID_NAME);
        }
        if readonly(dir) {
            return Ok(self.entries(dir).is_ok());
        }
        Ok(self.known_directory(dir) || self.parent(dir, false)?.is_some())
    }

    pub(super) fn open_directory(&mut self, dir: &str, disp: u32) -> Nt<u32> {
        if !matches!(disp, 1..=3) {
            return Err(DENIED);
        }
        if self.folder_exists(dir)? {
            return if disp == 2 { Err(COLLISION) } else { Ok(1) };
        }
        if disp == 1 {
            return Err(MISSING);
        }
        if readonly(dir) {
            return Err(DENIED);
        }
        if self.directories.created.len() >= MAX_FOLDERS {
            return Err(NO_MEMORY);
        }
        self.parent(dir, true)?;
        self.directories.created.insert(dir.to_string());
        Ok(2)
    }

    fn scan(&mut self, a: &[u32], mem: &mut XboxMemory) -> Nt<u32> {
        let (h, out, len, class) = (a[0], a[5], a[6] as usize, a[7]);
        let file = self.files.get(&h).ok_or(INVALID_HANDLE)?;
        if !matches!(file.data, Data::Volume) {
            return Err(NOT_DIRECTORY);
        }
        if file.rights & 1 == 0 {
            return Err(DENIED);
        }
        let header = match class {
            1 => 64,
            2 => 68,
            12 => 12,
            _ => return Err(0xc0000003),
        };
        let dir = file.key.clone();
        let first = !self.directories.scans.contains_key(&h);
        if first || a[9] as u8 != 0 {
            let pattern = if a[8] != 0 {
                namespace::counted(mem, a[8])?
            } else {
                self.directories
                    .scans
                    .get(&h)
                    .map_or_else(|| "*".to_string(), |s| s.pattern.clone())
            };
            if !valid_pattern(&pattern) {
                return Err(INVALID_NAME);
            }
            let entries = self
                .entries(&dir)?
                .into_iter()
                .filter(|e| matches(&pattern, &e.name))
                .collect();
            let new = Scan {
                pattern,
                entries,
                next: 0,
            };
            let used: usize = self
                .directories
                .scans
                .iter()
                .filter(|(k, _)| **k != h)
                .map(|(_, s)| s.size())
                .sum();
            if used + new.size() > LIMIT {
                return Err(NO_MEMORY);
            }
            self.directories.scans.insert(h, new);
        }
        let scan = self.directories.scans.get_mut(&h).unwrap();
        let Some(entry) = scan.entries.get(scan.next) else {
            return Err(if first { 0xc000000f } else { END });
        };
        let n = entry.name.len();
        if len < header + n {
            return Err(SMALL);
        }
        let mut record = vec![0; header + n];
        record[4..8].copy_from_slice(&(scan.next as u32).to_le_bytes());
        let name_length = if class == 12 {
            8
        } else {
            for slot in record[8..40].chunks_exact_mut(8) {
                slot.copy_from_slice(&BOOT_TIME.to_le_bytes())
            }
            let disc = dir.starts_with("d/");
            let allocated = entry
                .size
                .checked_next_multiple_of(if disc { 2048 } else { 16384 })
                .ok_or(INVALID)?;
            record[40..48].copy_from_slice(&entry.size.to_le_bytes());
            record[48..56].copy_from_slice(&allocated.to_le_bytes());
            record[56] = if entry.directory {
                16
            } else if readonly(&dir) {
                1
            } else {
                128
            };
            60
        };
        record[name_length..name_length + 4].copy_from_slice(&(n as u32).to_le_bytes());
        record[header..].copy_from_slice(entry.name.as_bytes());
        mem.copy_to_guest(out, &record).map_err(|_| ACCESS)?;
        scan.next += 1;
        Ok(record.len() as u32)
    }
}

impl KernelState {
    pub(crate) fn query_directory(
        &mut self,
        t: &Thread,
        a: &[u32],
        mem: &mut XboxMemory,
    ) -> Nt<u32> {
        let (event, iosb) = (a[1], a[4]);
        if a[2] != 0 {
            return Err(NOT_SUPPORTED);
        }
        if event != 0 && !matches!(self.objects.entries.get(&event), Some(Object::Event { .. })) {
            return Err(INVALID_HANDLE);
        }
        mem.validate(iosb, 8, true).map_err(|_| ACCESS)?;
        let result = self.storage.scan(a, mem);
        let status = Storage::publish(mem, iosb, result);
        if event != 0 {
            self.signal_sync(225, &[event, 0], mem, t.id)?;
        }
        Ok(status)
    }
}

impl Directories {
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        (self.created.len() as u32).encode(out);
        for key in &self.created {
            put_blob(out, key.as_bytes());
        }
        (self.scans.len() as u32).encode(out);
        for (h, s) in &self.scans {
            h.encode(out);
            put_blob(out, s.pattern.as_bytes());
            (s.next as u32).encode(out);
            (s.entries.len() as u32).encode(out);
            for e in &s.entries {
                put_blob(out, e.name.as_bytes());
                e.directory.encode(out);
                e.size.encode(out);
            }
        }
    }
}

impl Storage {
    pub(super) fn restore_directories(&mut self, d: &mut Decoder<'_>) -> StateResult<()> {
        fn text(d: &mut Decoder<'_>, max: usize) -> StateResult<String> {
            std::str::from_utf8(d.blob(max)?)
                .map(String::from)
                .map_err(|_| Corrupt)
        }
        if self.cache.keys().any(|key| self.file_ancestor(key))
            || self.files.values().any(|f| self.file_ancestor(&f.key))
        {
            return Err(Corrupt);
        }

        for _ in 0..d.count(MAX_FOLDERS)? {
            let key = text(d, 1024)?;
            if !valid_folder(&key)
                || readonly(&key)
                || self.file_ancestor(&key)
                || !self.directories.created.insert(key)
            {
                return Err(Corrupt);
            }
        }
        let dirs = &mut self.directories;
        let mut remaining = LIMIT;
        for _ in 0..d.count(self.files.len())? {
            let h = d.read()?;
            if !self
                .files
                .get(&h)
                .is_some_and(|f| matches!(f.data, Data::Volume) && f.rights & 1 != 0)
            {
                return Err(Corrupt);
            }
            let pattern = text(d, 255)?;
            if !valid_pattern(&pattern) {
                return Err(Corrupt);
            }
            remaining = remaining.checked_sub(pattern.len()).ok_or(Corrupt)?;
            let next = d.read::<u32>()? as usize;
            let mut entries = vec![];
            let mut prev = String::new();
            for _ in 0..d.count(16384)? {
                let name = text(d, 255)?;
                remaining = remaining.checked_sub(name.len() + 16).ok_or(Corrupt)?;
                let directory = d.read()?;
                let size = d.read()?;
                let lower = name.to_ascii_lowercase();
                if !valid_component(&name)
                    || !matches(&pattern, &name)
                    || lower <= prev
                    || directory && size != 0
                    || size > i64::MAX as u64
                {
                    return Err(Corrupt);
                }
                prev = lower;
                entries.push(DirectoryEntry {
                    name,
                    directory,
                    size,
                });
            }
            if next > entries.len()
                || dirs
                    .scans
                    .insert(
                        h,
                        Scan {
                            pattern,
                            entries,
                            next,
                        },
                    )
                    .is_some()
            {
                return Err(Corrupt);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;
    use vektor_cpu::X86Cpu;
    const P: u32 = vektor_mem::KERNEL + 0x5000;
    const IO: u32 = P + 256;
    const OUT: u32 = P + 512;
    fn object(mem: &mut XboxMemory, parent: u32, name: &str) {
        mem.write_word(P, parent).unwrap();
        mem.write_word(P + 4, P + 16).unwrap();
        mem.write_word(P + 16, name.len() as u32 * 65537).unwrap();
        mem.write_word(P + 20, P + 32).unwrap();
        mem.copy_to_guest(P + 32, name.as_bytes()).unwrap();
    }
    fn read(mem: &XboxMemory, offset: u32, name: &str) {
        let mut data = vec![0; name.len()];
        mem.copy_from_guest(OUT + offset, &mut data).unwrap();
        assert_eq!(data, name.as_bytes());
    }
    #[test]
    fn relative_open_scan_event_restart_and_resume() {
        let mut k = KernelState::boot(X86Cpu::default(), 0x10000, 0x40000);
        let mut t = k.scheduler.next(0).unwrap();
        let mut m = XboxMemory::new(RamSize::Retail);
        object(&mut m, 0, r"U:\Progress\");
        let dir = k.new_handle().unwrap();
        let create = [P + 224, 3, P, IO, 0, 0, 3, 3, 0x21];
        assert_eq!(k.storage.call(190, &create, &mut m, dir), 0);
        k.storage.information(210, &[P, OUT], &mut m).unwrap();
        assert_eq!(m.read_word(OUT + 48), Ok(16));
        for bad in [r"..\else", r"\X:\test", "a//", "a/b//c"] {
            object(&mut m, dir, bad);
            assert_eq!(k.storage.key(&m, P), Err(INVALID_NAME));
        }
        object(&mut m, dir, "SAVE.bin");
        let file = k.new_handle().unwrap();
        let mut normal = create;
        normal[8] = 0x60;
        assert_eq!(k.storage.call(190, &normal, &mut m, file), 0);
        assert_eq!(k.storage.files[&file].key, "u/progress/save.bin");
        k.storage
            .commit("u/progress/save.bin", vec![1, 2, 3])
            .unwrap();
        k.storage
            .commit("u/progress/sole.txt", vec![4; 20000])
            .unwrap();
        k.storage.commit("u/progress/info", vec![]).unwrap();
        k.object_call(189, &[P + 228, 0, 1, 0], &mut m, &mut t)
            .unwrap();
        let event = m.read_word(P + 228).unwrap();
        object(&mut m, 0, "S??E.*");
        let mut a = [dir, event, 0, 0, IO, OUT, 71, 1, P + 16, 0];
        assert_eq!(k.query_directory(&t, &a, &mut m), Ok(SMALL));
        assert_eq!(m.read_word(IO), Ok(SMALL));
        assert_eq!(m.read_word(IO + 4), Ok(0));
        assert_eq!(
            k.object_call(233, &[event, 0, P + 240], &mut m, &mut t),
            Ok(0)
        );
        a[6] = 120;
        a[5] = 0xffff_fffe;
        assert_eq!(k.query_directory(&t, &a, &mut m), Ok(ACCESS));
        a[5] = OUT;
        assert_eq!(k.query_directory(&t, &a, &mut m), Ok(0));
        assert_eq!(m.read_word(IO + 4), Ok(72));
        for (i, v) in [(4, 0), (40, 3), (48, 16384), (56, 128), (60, 8)] {
            assert_eq!(m.read_word(OUT + i), Ok(v));
        }
        read(&m, 64, "save.bin");
        k.storage.commit("u/progress/sale.bin", vec![9]).unwrap();
        let mut bytes = vec![];
        k.storage.save(&mut bytes);
        let mut restored = k.storage.restore(&mut Decoder::new(&bytes)).unwrap();
        a[7] = 2;
        a[8] = 0;
        assert_eq!(restored.scan(&a, &mut m), Ok(76));
        read(&m, 68, "sole.txt");
        assert_eq!(m.read_word(OUT + 48), Ok(32768));
        assert_eq!(restored.scan(&a, &mut m), Err(END));
        a[7] = 12;
        a[9] = 1;
        assert_eq!(restored.scan(&a, &mut m), Ok(20));
        read(&m, 12, "sale.bin");
        assert!(restored.close(dir));
        assert!(restored.directories.scans.is_empty());
        let i = bytes.windows(8).rposition(|v| v == b"sole.txt").unwrap();
        bytes[i..i + 8].copy_from_slice(b"../a.txt");
        assert!(matches!(
            k.storage.restore(&mut Decoder::new(&bytes)),
            Err(Corrupt)
        ));
    }

    #[test]
    fn directories_are_distinct_from_files_with_or_without_a_save_root() {
        let root = std::env::temp_dir().join(format!("vektor-dir-{}", std::process::id()));
        let mut m = XboxMemory::new(RamSize::Retail);
        for persisted in [false, true] {
            let mut s = Storage::default();
            s.mount(None, persisted.then(|| root.clone()), "test".into());
            let mut a = [P + 224, 3, P, IO, 0, 0, 3, 3, 1];
            object(&mut m, 0, r"U:\One\Empty");
            assert_eq!(s.call(190, &a, &mut m, 4), 0);
            s.commit("u/foo", vec![1; 5]).unwrap();
            for key in [r"U:\One", r"U:\One\Empty"] {
                object(&mut m, 0, key);
                a[8] = 0x40;
                assert_eq!(s.call(190, &a, &mut m, 8), 0xc00000ba);
            }
            object(&mut m, 0, r"U:\foo\x");
            assert_eq!(s.call(190, &a, &mut m, 8), NOT_DIRECTORY);
            if persisted {
                let mut cold = Storage::default();
                cold.mount(None, Some(root.clone()), "test".into());
                s = cold;
            }
            object(&mut m, 0, r"U:\");
            a[8] = 1;
            assert_eq!(s.call(190, &a, &mut m, 12), 0);
            object(&mut m, 0, "*.*");
            let scan = [12, 0, 0, 0, IO, OUT, 256, 1, P + 16, 0];
            assert_eq!(s.scan(&scan, &mut m), Ok(67));
            read(&m, 64, "foo");
            assert_eq!(s.scan(&scan, &mut m), Ok(67));
            read(&m, 64, "one");
            assert_eq!(m.read_word(OUT + 56), Ok(16));
            assert_eq!(s.scan(&scan, &mut m), Err(END));
        }
        fs::remove_dir_all(root).unwrap();
    }
}
