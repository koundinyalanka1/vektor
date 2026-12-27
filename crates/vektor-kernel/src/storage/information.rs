//! Xbox NT information classes. All records are little endian, with 32-bit
//! guest pointers and byte strings. Host device control is never involved.
use super::*;
use crate::{BOOT_TIME, KernelState, Thread, threads::Object};

const LENGTH_MISMATCH: u32 = 0xc0000004;
const BUFFER_TOO_SMALL: u32 = 0xc0000023;
const BAD_CLASS: u32 = 0xc0000003;
const DEVICE_BUSY: u32 = 0x80000011;
const DISK_CLUSTER: u64 = 16384;
const DISC_SECTOR: u64 = 2048;

fn put(d: &mut [u8], i: usize, v: u32) {
    d[i..i + 4].copy_from_slice(&v.to_le_bytes());
}
fn large(d: &mut [u8], i: usize, v: u64) {
    d[i..i + 8].copy_from_slice(&v.to_le_bytes());
}
fn output(mem: &mut XboxMemory, p: u32, n: u32, d: &[u8]) -> Nt<u32> {
    if (n as usize) < d.len() {
        return Err(LENGTH_MISMATCH);
    }
    mem.copy_to_guest(p, d).map_err(|_| ACCESS)?;
    Ok(d.len() as u32)
}

struct Metadata {
    readonly: bool,
    directory: bool,
    disc: bool,
    size: u64,
}
impl Metadata {
    fn new(key: &str, size: u64) -> Self {
        Self {
            readonly: readonly(key),
            directory: key.ends_with('/'),
            disc: key.starts_with("d/"),
            size,
        }
    }
    fn record(&self, class: u32) -> Nt<Vec<u8>> {
        let attrs = match (self.directory, self.readonly) {
            (true, _) => 0x10,
            (false, true) => 1,
            (false, false) => 0x80,
        };
        let unit = if self.disc { DISC_SECTOR } else { DISK_CLUSTER };
        let mut data = vec![
            0;
            match class {
                4 => 40,
                5 => 24,
                34 => 56,
                35 => 8,
                _ => return Err(BAD_CLASS),
            }
        ];
        if matches!(class, 4 | 34) {
            for i in 0..4 {
                large(&mut data, 8 * i, BOOT_TIME);
            }
            put(&mut data, if class == 4 { 32 } else { 48 }, attrs);
        }
        if matches!(class, 5 | 34) {
            let at = if class == 5 { 0 } else { 32 };
            large(&mut data, at, self.size.next_multiple_of(unit));
            large(&mut data, at + 8, self.size);
        }
        if class == 5 {
            put(&mut data, 16, 1);
            data[21] = self.directory as u8;
        }
        if class == 35 {
            put(&mut data, 0, attrs);
        }
        Ok(data)
    }
}

struct Volume {
    disc: bool,
    label: &'static [u8],
    partition: u32,
    bytes: u64,
    free: u64,
}
impl Volume {
    fn sector(&self) -> u32 {
        if self.disc { DISC_SECTOR as u32 } else { 512 }
    }
    fn record(&self, class: u32) -> Nt<Vec<u8>> {
        let sector = self.sector();
        let unit = if self.disc { DISC_SECTOR } else { DISK_CLUSTER };
        let mut data = vec![0; 32];
        let n = match class {
            1 => {
                large(&mut data, 0, BOOT_TIME);
                put(&mut data, 8, 0x564b5400 | self.partition);
                put(&mut data, 12, self.label.len() as u32);
                data[17..17 + self.label.len()].copy_from_slice(self.label);
                17 + self.label.len()
            }
            3 | 7 => {
                large(&mut data, 0, self.bytes / unit);
                large(&mut data, 8, self.free / unit);
                let i = if class == 7 {
                    large(&mut data, 16, self.free / unit);
                    24
                } else {
                    16
                };
                put(&mut data, i, unit as u32 / sector);
                put(&mut data, i + 4, sector);
                i + 8
            }
            4 => {
                put(&mut data, 0, if self.disc { 2 } else { 7 });
                put(&mut data, 4, if self.disc { 3 } else { 0 });
                8
            }
            5 => {
                let fs: &[u8] = if self.disc { b"XDVDFS" } else { b"FATX" };
                put(
                    &mut data,
                    0,
                    if self.disc || self.partition == 2 {
                        0x80002
                    } else {
                        2
                    },
                );
                put(&mut data, 4, if self.disc { 255 } else { 42 });
                put(&mut data, 8, fs.len() as u32);
                data[12..12 + fs.len()].copy_from_slice(fs);
                12 + fs.len()
            }
            _ => return Err(BAD_CLASS),
        };
        data.truncate(n);
        Ok(data)
    }
    fn control(&self, code: u32) -> Nt<Vec<u8>> {
        let sector = self.sector();
        let mut d = vec![0; 32];
        let n = match code {
            0x70000 | 0x24000 if code == 0x70000 || self.disc => {
                let sectors = if self.disc { 1 } else { 32 };
                large(&mut d, 0, self.bytes / u64::from(sector * sectors));
                put(&mut d, 8, if self.disc { 11 } else { 12 });
                put(&mut d, 12, 1);
                put(&mut d, 16, sectors);
                put(&mut d, 20, sector);
                24
            }
            0x74004 if !self.disc => {
                large(&mut d, 8, self.bytes);
                put(&mut d, 20, self.partition);
                d[24] = 0x0b;
                d[26] = 1;
                32
            }
            0x7405c => {
                large(&mut d, 0, self.bytes);
                8
            }
            0x24800 | 0x74800 | 0x2d4800 | 0x2d0800 => 0, // mounted media, no change counter
            _ => return Err(NOT_SUPPORTED),
        };
        d.truncate(n);
        Ok(d)
    }
}

impl Storage {
    fn volume(&self, key: &str) -> Volume {
        let (partition, label): (u32, &[u8]) = match key.as_bytes()[0] {
            b'd' => (0, b"DVD"),
            b'c' => (2, b"SYSTEM"),
            b't' => (1, b"TDATA"),
            b'u' => (1, b"UDATA"),
            b'x' => (3, b"X"),
            b'y' => (4, b"Y"),
            _ => (5, b"Z"),
        };
        let disc = partition == 0;
        let (bytes, free) = if partition == 2 {
            (500 * 1024 * 1024, 0)
        } else if disc {
            // A loose tree has no disc length. Use a synthetic single-layer disc.
            (
                self.media
                    .as_ref()
                    .and_then(Media::image_bytes)
                    .unwrap_or(4_700_000_000)
                    / DISC_SECTOR
                    * DISC_SECTOR,
                0,
            )
        } else {
            let used = self
                .cache
                .values()
                .map(|v| (v.len() as u64).next_multiple_of(DISK_CLUSTER))
                .sum();
            (MAX_CACHE as u64, (MAX_CACHE as u64).saturating_sub(used))
        };
        Volume {
            disc,
            partition,
            label,
            bytes,
            free,
        }
    }
    fn attributes(&mut self, key: &str) -> Nt<Metadata> {
        match self.file_attributes(key) {
            Err(code @ (DENIED | MISSING)) if key.len() < 1024 => {
                let path = format!("{key}/");
                if self.folder_exists(&path)? {
                    Ok(Metadata::new(&path, 0))
                } else {
                    Err(code)
                }
            }
            result => result,
        }
    }
    fn file_attributes(&mut self, key: &str) -> Nt<Metadata> {
        let size = if key.ends_with('/') {
            0
        } else if readonly(key) {
            self.asset(key)?.size()
        } else if let Some(data) = self.cache.get(key) {
            data.len() as u64
        } else {
            let dest = self.backing(key, false)?.ok_or(MISSING)?;
            regular_component(&dest).map_err(|_| MISSING)?.len()
        };
        Ok(Metadata::new(key, size))
    }
    fn query(&self, f: &OpenFile, class: u32) -> Nt<Vec<u8>> {
        let value = match class {
            9 => {
                let name = f.key[1..].replace('/', "\\");
                let mut data = (name.len() as u32).to_le_bytes().to_vec();
                data.extend(name.as_bytes());
                return Ok(data);
            }
            14 => return Ok(f.cursor.to_le_bytes().to_vec()),
            16 => {
                if f.synchronous {
                    0x20u32
                } else {
                    0
                }
            }
            17 => 0,
            _ => {
                let size = match &f.data {
                    Data::Volume => 0,
                    Data::Disc(asset) => asset.size(),
                    Data::Save => self.cache.get(&f.key).ok_or(MISSING)?.len() as u64,
                };
                return Metadata::new(&f.key, size).record(class);
            }
        };
        Ok(value.to_le_bytes().to_vec())
    }
    fn file_request(&mut self, n: u16, a: &[u32], mem: &mut XboxMemory) -> Nt<u32> {
        let f = self.files.get(&a[0]).ok_or(INVALID_HANDLE)?;
        if matches!(n, 198 | 226) && self.busy(a[0]) {
            return Err(DEVICE_BUSY);
        }
        if n == 198 {
            return Ok(0);
        } // persist() synchronizes completed writes
        let (p, len, class) = (a[2], a[3], a[4]);
        if n == 226 {
            if !matches!(class, 14 | 20) {
                return Err(BAD_CLASS);
            }
            if len < 8 {
                return Err(LENGTH_MISMATCH);
            }
            let v = offset(mem, p)?;
            if matches!(f.data, Data::Volume) || v > i64::MAX as u64 {
                return Err(INVALID);
            }
            if class == 14 {
                if !f.synchronous || (matches!(f.data, Data::Save) && v > MAX_IO as u64) {
                    return Err(INVALID);
                }
                self.files.get_mut(&a[0]).unwrap().cursor = v;
            } else {
                if f.rights & 2 == 0 || !matches!(f.data, Data::Save) {
                    return Err(DENIED);
                }
                if v > MAX_IO as u64 {
                    return Err(INVALID);
                }
                let key = f.key.clone();
                let mut bytes = self.cache.get(&key).ok_or(MISSING)?.clone();
                bytes.resize(v as usize, 0);
                self.commit(&key, bytes)?;
            }
            return Ok(0);
        }
        let record = if n == 218 {
            self.volume(&f.key).record(class)?
        } else {
            self.query(f, class)?
        };
        output(mem, p, len, &record)
    }
    pub(crate) fn information(&mut self, n: u16, a: &[u32], mem: &mut XboxMemory) -> Nt<u32> {
        if n == 210 {
            let key = self.key(mem, a[0])?;
            let d = self.attributes(&key)?.record(34)?;
            output(mem, a[1], 56, &d)?;
            return Ok(0);
        }
        mem.validate(a[1], 8, true).map_err(|_| ACCESS)?;
        let result = self.file_request(n, a, mem);
        Ok(Self::publish(mem, a[1], result))
    }
}
impl KernelState {
    pub(crate) fn device_control(
        &mut self,
        t: &Thread,
        a: &[u32],
        mem: &mut XboxMemory,
    ) -> Nt<u32> {
        let (h, event, iosb, code) = (a[0], a[1], a[4], a[5]);
        let file = self.storage.files.get(&h).ok_or(INVALID_HANDLE)?;
        if a[2] != 0 {
            return Err(NOT_SUPPORTED);
        }
        if event != 0 && !matches!(self.objects.entries.get(&event), Some(Object::Event { .. })) {
            return Err(INVALID_HANDLE);
        }
        mem.validate(iosb, 8, true).map_err(|_| ACCESS)?;
        let result = self
            .storage
            .volume(&file.key)
            .control(code)
            .and_then(|bytes| {
                if bytes.len() > a[9] as usize {
                    return Err(BUFFER_TOO_SMALL);
                }
                if bytes.is_empty() {
                    return Ok(0);
                }
                output(mem, a[8], a[9], &bytes)
            });
        let status = Storage::publish(mem, iosb, result);
        if event != 0 {
            self.signal_sync(225, &[event, 0], mem, t.id)?;
        }
        Ok(status)
    }
}
