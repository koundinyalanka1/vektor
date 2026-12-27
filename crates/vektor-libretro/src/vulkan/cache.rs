//! One native VkPipelineCache per live device. Trust only a local frontend
//! save directory, outside the guest mounts. Never accept a cache from an XBE,
//! a disc image, a save state or a different host ABI.
use super::*;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
const LIMIT: usize = 16 * 1024 * 1024;
const PREFIX: usize = 32;
const MAGIC: &[u8; 8] = b"VKTVPC01";

#[derive(Clone, Copy)]
struct Identity {
    vendor: u32,
    device: u32,
    driver: u32,
    uuid: [u8; 16],
}
impl Identity {
    fn header(&self) -> [u8; 32] {
        let mut bytes = [0; 32];
        for (dst, value) in bytes
            .chunks_exact_mut(4)
            .zip([32, 1, self.vendor, self.device])
        {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        bytes[16..].copy_from_slice(&self.uuid);
        bytes
    }
    fn matches_device(&self, data: &[u8]) -> bool {
        // A driver can pad the header before the private payload. Validate
        // the complete public prefix and the bounds of the reported header.
        data.len() >= 32
            && (32..=data.len())
                .contains(&(u32::from_le_bytes(data[..4].try_into().unwrap()) as usize))
            && data[4..32] == self.header()[4..]
    }
    fn prefix(&self, data: &[u8]) -> [u8; PREFIX] {
        let mut out = [0; PREFIX];
        out[..8].copy_from_slice(MAGIC);
        out[8..12].copy_from_slice(&self.driver.to_le_bytes());
        out[12..16].copy_from_slice(&usize::BITS.to_le_bytes());
        out[16..24].copy_from_slice(&(data.len() as u64).to_le_bytes());
        // Corruption check only. Opaque driver data must be locally generated.
        let checksum = data.iter().fold(0xcbf29ce484222325_u64, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
        out[24..].copy_from_slice(&checksum.to_le_bytes());
        out
    }
    fn unpack<'a>(&self, bytes: &'a [u8]) -> Option<&'a [u8]> {
        let data = bytes.get(PREFIX..)?;
        (data.len() <= LIMIT && self.matches_device(data) && self.prefix(data) == bytes[..PREFIX])
            .then_some(data)
    }
}

fn load(path: &Path) -> io::Result<Vec<u8>> {
    let f = File::open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("invalid cache path"));
    }
    let mut bytes = Vec::new();
    f.take((LIMIT + PREFIX + 1) as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(super) struct Cache {
    pub handle: u64,
    id: Identity,
    path: PathBuf,
    pub restored: bool,
}
impl Cache {
    pub fn open(root: &Path, v: &Interface, a: &Api) -> Option<Self> {
        // SAFETY: the supplied GPU is live. GpuProperties has an aligned,
        // oversized tail, with only integer/byte fields and a zeroed prefix.
        let props = unsafe {
            let mut props: GpuProperties = std::mem::zeroed();
            (a.properties)(v.gpu, &mut props);
            props
        };
        let id = Identity {
            vendor: props.vendor,
            device: props.device,
            driver: props.driver,
            uuid: props.uuid,
        };
        let directory = root.join("vektor").join("vulkan-v1");
        fs::create_dir_all(&directory).ok()?;
        let path = directory.join(format!(
            "{}-{}.vpc",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
        let bytes = load(&path).unwrap_or_default();
        let initial = id.unpack(&bytes);
        let create = |data: &[u8]| {
            let info = CacheInfo {
                size: data.len(),
                data: if data.is_empty() {
                    0
                } else {
                    data.as_ptr() as usize
                },
                ..Default::default()
            };
            let mut h = 0;
            // SAFETY: optional payload was returned by this driver and kept
            // in the trusted host cache. Both pointers live through creation.
            let result = unsafe { (a.create_cache)(v.device, &info, null(), &mut h) };
            (result == 0).then_some(h)
        };
        let warm = initial.and_then(create);
        Some(Self {
            handle: warm.or_else(|| create(&[]))?,
            id,
            path,
            restored: warm.is_some(),
        })
    }

    fn store(&self, d: usize, a: &Api) -> io::Result<()> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut size = 0;

        // SAFETY: frontend is idle. Query the byte count, then pass that
        // exact capacity to the second call. Never persist VK_INCOMPLETE.
        if unsafe { (a.cache_data)(d, self.handle, &mut size, null_mut()) } != 0
            || !(32..=LIMIT).contains(&size)
        {
            return Err(io::Error::other(format!(
                "invalid driver cache length {size}"
            )));
        }
        let mut bytes = vec![0u8; size];
        if unsafe { (a.cache_data)(d, self.handle, &mut size, bytes.as_mut_ptr().cast()) } != 0
            || size > bytes.len()
        {
            return Err(io::Error::other("incomplete driver cache"));
        }
        if size < 32 && bytes.len() < LIMIT {
            // A short response cannot even contain a v1 header. Try once
            // with extra space. Never infer the returned length from the
            // allocation or synthesize missing bytes.
            bytes.resize((bytes.len() + 4096).min(LIMIT), 0);
            bytes.fill(0);
            size = bytes.len();
            if unsafe { (a.cache_data)(d, self.handle, &mut size, bytes.as_mut_ptr().cast()) } != 0
                || size > bytes.len()
            {
                return Err(io::Error::other("incomplete driver cache retry"));
            }
        }
        bytes.truncate(size);
        if size < 32 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("truncated Vulkan pipeline cache header ({size} bytes)"),
            ));
        }
        if !self.id.matches_device(&bytes) {
            return Err(io::Error::other(format!(
                "unexpected Vulkan header at {size} bytes, expected {:02x?}, got {:02x?}",
                self.id.header(),
                &bytes[..size.min(32)]
            )));
        }
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .path
            .with_extension(format!("{}-{serial}.tmp", std::process::id()));
        let mut file = File::create_new(&tmp)?;
        let written = file
            .write_all(&self.id.prefix(&bytes))
            .and_then(|()| file.write_all(&bytes));
        drop(file);
        let result = written.and_then(|()| fs::rename(&tmp, &self.path));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
    pub fn close(self, d: usize, a: &Api) -> io::Result<()> {
        let saved = self.store(d, a);
        // SAFETY: this object exclusively owns the cache and no pipeline
        // creation is in progress during context teardown.
        unsafe { (a.destroy_cache)(d, self.handle, null()) };
        saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_changed_driver_device_uuid_abi_and_damage() {
        let id = Identity {
            vendor: 5,
            device: 77,
            driver: 42,
            uuid: [7; 16],
        };
        let mut payload = id.header().to_vec();
        payload.extend_from_slice(&[1, 2, 3, 4]);
        let bytes = [id.prefix(&payload).as_slice(), &payload].concat();
        assert_eq!(id.unpack(&bytes), Some(payload.as_slice()));
        let mut padded = payload.clone();
        padded[..4].copy_from_slice(&36u32.to_le_bytes());
        assert!(id.matches_device(&padded));
        padded[..4].copy_from_slice(&37u32.to_le_bytes());
        assert!(!id.matches_device(&padded));
        for i in 0..bytes.len() {
            assert!(id.unpack(&bytes[..i]).is_none());
            let mut damaged = bytes.clone();
            damaged[i] ^= 0x80;
            assert!(id.unpack(&damaged).is_none());
        }
        for other in [
            Identity { vendor: 6, ..id },
            Identity { device: 78, ..id },
            Identity { driver: 43, ..id },
            Identity {
                uuid: [8; 16],
                ..id
            },
        ] {
            assert!(other.unpack(&bytes).is_none());
        }
    }
}
