//! Offline XBE import inspection using the same image and thunk validation as boot.
//! No kernel initialization, device activity, guest execution or writable mounts.
use super::{Media, Path, RamSize, Xbe, XboxMemory, io};
use vektor_kernel::catalog::symbol;
pub use vektor_kernel::catalog::{Binding, Symbol, symbols};
pub use vektor_loader::{Build, Certificate};

#[derive(Debug)]
pub struct Report {
    pub build: Build,
    pub entry: u32,
    pub certificate: Option<Certificate>,
    /// Original thunk addresses in image order, including repeated imports.
    pub imports: Vec<(u32, Symbol)>,
}

pub fn inspect(path: &Path) -> io::Result<Report> {
    let (data, _) = Media::load(path)?;
    inspect_xbe(&data)
}

pub fn inspect_xbe(data: &[u8]) -> io::Result<Report> {
    let image = Xbe::parse(data)?;
    // Permit development images even when the default boot configuration
    // is retail. Installation is private and does not resolve any thunks.
    let mut mem = XboxMemory::new(RamSize::Debug);
    image.install(&mut mem).map_err(io::Error::other)?;
    let imports = image
        .imports(&mem)
        .map_err(io::Error::other)?
        .into_iter()
        .map(|(slot, ordinal)| (slot, symbol(ordinal)))
        .collect();
    Ok(Report {
        build: image.build,
        entry: image.entry,
        certificate: image.certificate,
        imports,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{put, xbe};
    #[test]
    fn unresolved_data_allows_complete_inventory() {
        let mut data = xbe();
        for (i, n) in [102, 356, 3, 350, 373, 3].into_iter().enumerate() {
            put(&mut data, 0x1800 + i * 4, 0x8000_0000 | n);
        }
        let info = inspect_xbe(&data).unwrap();
        assert_eq!(info.entry, 0x11000);
        assert_eq!(info.certificate.unwrap().title_id, 0x564b0001);
        let imports = info.imports;
        assert_eq!(imports.len(), 6);
        assert_eq!(imports[0].1.name, "MmGlobalData");
        assert!(matches!(imports[0].1.binding, Binding::MissingData));
        assert!(matches!(imports[1].1.binding, Binding::Data));
        assert!(matches!(imports[2].1.binding, Binding::Function(_)));
        assert!(matches!(imports[3].1.binding, Binding::MissingFunction));
        assert!(matches!(imports[4].1.binding, Binding::Reserved));
        assert_eq!((imports[5].0, imports[5].1.ordinal), (0x11814, 3));
        put(&mut data, 0x1804, 0x8000_0177);
        assert!(inspect_xbe(&data).is_err());
    }
}
