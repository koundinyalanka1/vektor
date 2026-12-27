//! Bounded host cache for translated SPIR-V modules. Guest RAM, save states
//! and the command stream never select file names or supply host bytecode.
use super::FinalCombiner;
use super::vertex::{Transform, VertexProgram};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use vektor_common::snapshot::{Decoder, Snapshot, StateResult};

const MAGIC: &[u8; 8] = b"VKTSPV03";
const MAX_BYTES: usize = 256 * 1024;
const SLOTS: u64 = 256;
const RESIDENT: usize = 64;
const PER_FRAME: u32 = 32;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderStats {
    pub memory_hits: u64,
    pub disk_hits: u64,
    pub compiled: u64,
    pub failures: u64,
    pub deferred: u64,
}
#[derive(Default)]
pub(super) struct Shaders {
    directory: Option<PathBuf>,
    entries: BTreeMap<Vec<u32>, Arc<[u32]>>,
    pub stats: ShaderStats,
    work: u32,
    pub replay: bool,
    pub raw: Vec<[f32; 16]>,
    pub capture: Option<super::replay::Capture>,
    pub previous: Option<super::replay::Capture>,
}
// Paths, cached binaries and statistics belong to the host session.
impl Snapshot for Shaders {
    fn encode(&self, _: &mut Vec<u8>) {}
    fn decode(_: &mut Decoder<'_>) -> StateResult<Self> {
        Ok(Self::default())
    }
}

fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &v| {
        (h ^ u64::from(v)).wrapping_mul(0x100000001b3)
    })
}

fn read_module(path: &Path, key: &[u8]) -> io::Result<Option<Arc<[u32]>>> {
    let data = match File::open(path) {
        Ok(file) if file.metadata()?.is_file() => {
            let mut bytes = Vec::new();
            file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
            bytes
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(_) => return Err(io::Error::other("expected a regular file")),
    };
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid shader cache entry");
    if data.len() > MAX_BYTES
        || data.len() < 16 + key.len() + 20
        || data.len() % 4 != 0
        || &data[..8] != MAGIC
    {
        return Err(invalid());
    }
    if data[8..16] != fingerprint(&data[16..]).to_le_bytes() {
        return Err(invalid());
    }
    // A direct-mapped disk collision is an ordinary miss.
    if !data[16..].starts_with(key) {
        return Ok(None);
    }
    let words: Vec<_> = data[16 + key.len()..]
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    if words[0] != 0x07230203 || words[1] != 0x10000 || words[4] != 0 {
        return Err(invalid());
    }
    Ok(Some(words.into()))
}
fn publish(path: &Path, key: &[u8], binary: &[u32]) -> io::Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let mut bytes = Vec::with_capacity(16 + key.len() + binary.len() * 4);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&[0; 8]);
    bytes.extend_from_slice(key);
    for word in binary {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("oversized shader module"));
    }
    let checksum = fingerprint(&bytes[16..]);
    bytes[8..16].copy_from_slice(&checksum.to_le_bytes());
    let suffix = SERIAL.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}-{suffix}.tmp", std::process::id()));
    let mut file = File::create_new(&tmp)?;
    let result = file.write_all(&bytes);
    drop(file);
    let commit = result.and_then(|()| fs::rename(&tmp, path));
    if commit.is_err() {
        let _ = fs::remove_file(tmp);
    }
    commit
}

impl Shaders {
    pub fn open(root: &Path) -> io::Result<Self> {
        let directory = root.join("vektor").join("spirv-v1");
        fs::create_dir_all(&directory)?;
        Ok(Self {
            directory: Some(directory),
            ..Self::default()
        })
    }
    pub fn vblank(&mut self) {
        self.work = 0;
    }
    fn resolve(&mut self, key: &[u32], compile: impl FnOnce() -> Vec<u32>) -> Option<Arc<[u32]>> {
        if let Some(hit) = self.entries.get(key) {
            self.stats.memory_hits += 1;
            return Some(hit.clone());
        }
        if self.work >= PER_FRAME {
            self.stats.deferred += 1;
            return None;
        }
        self.work += 1;
        let mut bytes = Vec::with_capacity((key.len() + 1) * 4);
        bytes.extend_from_slice(&(key.len() as u32).to_le_bytes());
        for word in key {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        let path = self
            .directory
            .as_ref()
            .map(|dir| dir.join(format!("{:02x}.vsc", fingerprint(&bytes) % SLOTS)));
        let mut module = None;
        if let Some(path) = &path {
            match read_module(path, &bytes) {
                Ok(Some(found)) => {
                    self.stats.disk_hits += 1;
                    module = Some(found);
                }
                Ok(None) => (),
                Err(_) => self.stats.failures += 1,
            }
        }
        let binary = module.unwrap_or_else(|| {
            self.stats.compiled += 1;
            let binary = compile();
            if path
                .as_ref()
                .is_some_and(|p| publish(p, &bytes, &binary).is_err())
            {
                self.stats.failures += 1;
            }
            binary.into()
        });
        if self.entries.len() == RESIDENT {
            self.entries.pop_first();
        }
        self.entries.insert(key.to_vec(), binary.clone());
        Some(binary)
    }
    pub fn prepare(
        &mut self,
        transform: &Transform,
        program: Option<&FinalCombiner>,
    ) -> Option<super::replay::Modules> {
        if self.directory.is_none() && !self.replay {
            return None;
        }
        let vertex = if let Some((words, program)) = transform.current_program() {
            // Fixed projection has a one-word key. Guest programs use a
            // multiple of four words, fragments use 3 + 4 per stage.
            let key = if program.fixed {
                &[1][..]
            } else {
                words.as_flattened()
            };
            self.resolve(key, || program.spirv())
        } else {
            self.resolve(&[], || VertexProgram::screen().spirv())
        }?;
        let plain = FinalCombiner::decode([4, 0x1400]).ok()?;
        let combiner = program.unwrap_or(&plain);
        let fragment = self.resolve(&combiner.key(), || combiner.spirv())?;
        Some((vertex, fragment))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cold_warm_collision_corrupt_and_budget() {
        let dir = std::env::temp_dir().join(format!(
            "vektor-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut cache = Shaders::open(&dir).unwrap();
        let key = [4, 0x1400];
        let compile = || FinalCombiner::decode(key).unwrap().spirv();
        let expected = cache.resolve(&key, compile).unwrap();
        assert_eq!(cache.resolve(&key, || panic!()).unwrap(), expected);
        assert_eq!((cache.stats.compiled, cache.stats.memory_hits), (1, 1));
        let path = fs::read_dir(cache.directory.as_ref().unwrap())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(read_module(&path, &[1, 2, 3, 4]).unwrap().is_none());
        let mut cache = Shaders::open(&dir).unwrap();
        assert_eq!(cache.resolve(&key, || panic!()).unwrap(), expected);
        assert_eq!(cache.stats.disk_hits, 1);
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, &bytes).unwrap();
        let mut cache = Shaders::open(&dir).unwrap();
        assert_eq!(cache.resolve(&key, compile).unwrap(), expected);
        assert_eq!((cache.stats.failures, cache.stats.compiled), (1, 1));
        assert_ne!(fs::read(path).unwrap(), bytes);
        cache.work = PER_FRAME;
        assert!(cache.resolve(&[1, 2], || panic!()).is_none());
        assert_eq!(cache.stats.deferred, 1);
        cache.vblank();
        assert!(cache.resolve(&[1, 2], compile).is_some());
        fs::remove_dir_all(dir).unwrap();
    }
}
