//! Kernel data imports name variables in reserved guest RAM. Keep these
//! separate from callable ordinal traps, even for unsupported globals.
use super::*;

pub(super) enum Data {
    Missing,
    Clock(u32),
    Word(u32, u32),
    Bytes(u32, &'static [u8]),
    Ansi(u32, u32, &'static [u8]),
    Object(u32, &'static [u8; 4]),
}

pub(super) fn lookup(ordinal: u16) -> Option<(&'static str, Data)> {
    use Data::*;
    Some(match ordinal {
        16 => ("ExEventObjectType", Object(0xa00, b"Even")),
        22 => ("ExMutantObjectType", Object(0xa20, b"Muta")),
        30 => ("ExSemaphoreObjectType", Object(0xa40, b"Sema")),
        31 => ("ExTimerObjectType", Object(0xa60, b"Time")),
        40 => ("HalDiskCachePartitionCount", Word(0xb00, 3)),
        41 => (
            "HalDiskModelNumber",
            Ansi(0xb10, 0xb20, b"Vektor Virtual Disk\0"),
        ),
        42 => ("HalDiskSerialNumber", Ansi(0xb40, 0xb50, b"VK0000000001\0")),
        64 => ("IoCompletionObjectType", Object(0xa80, b"IoCo")),
        70 => ("IoDeviceObjectType", Object(0xaa0, b"Devi")),
        71 => ("IoFileObjectType", Object(0xac0, b"File")),
        88 => ("KdDebuggerEnabled", Bytes(0xb60, &[0])),
        89 => ("KdDebuggerNotPresent", Bytes(0xb61, &[1])),
        102 => ("MmGlobalData", Missing),
        120 => ("KeInterruptTime", Clock(INTERRUPT_PA)),
        154 => ("KeSystemTime", Clock(SYSTEM_PA)),
        156 => ("KeTickCount", Word(TICK_PA, 0)),
        157 => ("KeTimeIncrement", Word(0xb64, 10_000)),
        162 => ("KiBugCheckData", Bytes(0xb70, &[0; 20])),
        // The export holds the pointer, which is null on a cold boot.
        164 => ("LaunchDataPage", Word(LAUNCH_PA, 0)),
        240 => ("ObDirectoryObjectType", Object(0xae0, b"Dire")),
        245 => ("ObpObjectHandleTable", Missing),
        249 => (
            "ObSymbolicLinkObjectType",
            Object(SYMLINK_TYPE - KERNEL, b"Symb"),
        ),
        259 => ("PsThreadObjectType", Object(THREAD_TYPE - KERNEL, b"Thre")),
        321 => ("XboxEEPROMKey", Missing),
        // A clear flags bit 0 selects direct USB0 ports.
        322 => ("XboxHardwareInfo", Bytes(0x810, &[0; 8])),
        323 => ("XboxHDKey", Missing),
        324 => (
            "XboxKrnlVersion",
            Bytes(0x850, &[1, 0, 0, 0, 0xce, 0x16, 1, 0]),
        ),
        325 => ("XboxSignatureKey", Missing),
        326 => (
            "XeImageFileName",
            Ansi(0x860, 0x870, b"\\Device\\CdRom0\\default.xbe\0"),
        ),
        353 => ("XboxLANKey", Missing),
        354 => ("XboxAlternateSignatureKeys", Missing),
        355 => ("XePublicKeyData", Missing),
        356 => (
            "HalBootSMCVideoMode",
            Word(0xb84, u32::from(console::SMC_VIDEO_MODE)),
        ),
        357 => ("IdexChannelObject", Missing),
        _ => return None,
    })
}

impl Data {
    pub(super) fn install(self, mem: &mut XboxMemory) -> GuestResult<Option<u32>> {
        let pa = match self {
            Self::Missing => return Ok(None),
            Self::Clock(pa) => {
                publish_time(mem, pa, if pa == SYSTEM_PA { BOOT_TIME } else { 0 })?;
                pa
            }
            Self::Word(pa, value) => {
                mem.write_phys(pa, &value.to_le_bytes())?;
                pa
            }
            Self::Bytes(pa, bytes) => {
                mem.write_phys(pa, bytes)?;
                pa
            }
            Self::Ansi(pa, buf, bytes) => {
                // Count bytes without the terminator, include it in capacity.
                let size = bytes.len() as u32;
                mem.write_phys(
                    pa,
                    [(size << 16) | (size - 1), KERNEL + buf]
                        .map(u32::to_le_bytes)
                        .as_flattened(),
                )?;
                mem.write_phys(buf, bytes)?;
                pa
            }
            Self::Object(pa, tag) => {
                // Native HLE owns lifetime. Guest identity comparisons use
                // stable addresses. Never expose host callbacks or pointers.
                mem.write_phys(pa, &[0; 24])?;
                mem.write_phys(pa + 24, tag)?;
                pa
            }
        };
        Ok(Some(KERNEL + pa))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    #[test]
    fn link_all_data_and_register_shutdown_without_clobbering_type_records() {
        let mut m = XboxMemory::new(vektor_common::RamSize::Retail);
        let mut addresses = BTreeSet::new();
        let slot = |n: u16| KERNEL + 0x4000 + u32::from(n) * 4;
        for n in 1..=374 {
            let Some((_, item)) = lookup(n) else { continue };
            assert!(EXPORTS[n as usize].is_none());
            let result = link(&mut m, &[(slot(n), n)]);
            if matches!(item, Data::Missing) {
                assert_eq!(result, Err(Fault::Ordinal(n)));
                assert_eq!(m.read_word(slot(n)), Ok(0));
            } else {
                result.unwrap();
                let addr = m.read_word(slot(n)).unwrap();
                assert!((KERNEL + 0x800..KERNEL + 0x1000).contains(&addr));
                assert!(addresses.insert(addr));
            }
        }
        assert_eq!(addresses.len(), 25);
        let mut k = KernelState::boot(X86Cpu::new(0, KERNEL + 0x8000), 0x20000, 0x40000);
        let record = KERNEL + 0x3000;
        k.deferred.shutdown.register(record, true, &mut m).unwrap();
        let head = m.read_word(record + 8).unwrap();
        assert_eq!(m.read_word(head), Ok(record + 8));
        k.advance(&mut m, CPU_HZ / 1000).unwrap();
        let addr = |n| m.read_word(slot(n)).unwrap();
        for n in [16, 22, 30, 31, 64, 70, 71, 240, 249, 259] {
            let mut callback_fields = [1; 24];
            m.copy_from_guest(addr(n), &mut callback_fields).unwrap();
            assert_eq!(callback_fields, [0; 24]);
            assert_ne!(m.read_word(addr(n) + 24), Ok(0));
        }
        assert_eq!(m.read_word(addr(40)), Ok(3));
        for n in [41, 42, 326] {
            let len = m.read_word(addr(n)).unwrap();
            assert_eq!(len >> 16, (len & 65535) + 1);
            let buf = m.read_word(addr(n) + 4).unwrap();
            let mut raw = vec![1; (len >> 16) as usize];
            m.copy_from_guest(buf, &mut raw).unwrap();
            assert_eq!(raw.pop(), Some(0));
            assert!(raw.iter().all(|v| v.is_ascii_graphic() || *v == b' '));
        }
        assert_eq!(m.read_word(addr(88)).unwrap() & 0xff, 0);
        assert_eq!(m.read_word(addr(89)).unwrap() & 0xff, 1);
        assert_eq!(m.read_word(addr(120)), m.read_word(addr(157)));
        assert_eq!(m.read_word(addr(156)), Ok(1));
        assert_eq!(m.read_word(addr(356)), Ok(6));
        assert_eq!(m.read_word(addr(324) + 4), Ok(65536 + 5838));
    }
}
