//! Synthetic user configuration and a fixed NTSC-M standard AV pack.
//! The disk format holds only user settings. No EEPROM keys or ROM required.
use super::{ACCESS, INVALID, KernelState, NOT_SUPPORTED};
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;
const MAGIC: &[u8; 8] = b"VKTCONF1";
pub(super) const SMC_VIDEO_MODE: u8 = 6;
const VIDEO: u32 = 0x00400100;
const SMALL: u32 = 0xc0000023;
const BINARY: u32 = 3;
const DWORD: u32 = 4;
const OFFSETS: [usize; 19] = [
    0x64, 0x68, 0x78, 0x88, 0x6c, 0x7c, 0x8c, 0x90, 0x94, 0x98, 0x9c, 0xa0, 0xa4, 0xa8, 0xac, 0xb0,
    0xb4, 0xb8, 0xbc,
];
const SERIAL: &[u8; 12] = b"000000000001";
const MAC: [u8; 6] = [0x02, 0x56, 0x45, 0x43, 0x54, 1];
const GAME: u32 = 1;
#[derive(Clone)]
pub(super) struct Console {
    user: [u32; 19],
    pub(super) saved: u32,
    blank: bool,
    flicker: u8,
    soften: bool,
    scratch: u8,
    revision: u8,
}
vektor_common::state_fields!(
    Console {
        user,
        saved,
        blank,
        flicker,
        soften,
        scratch,
        revision
    },
    |s| s.revision < 3 && s.flicker <= 7
);
impl Default for Console {
    fn default() -> Self {
        let mut user = [0; 19];
        user[1] = u32::from_le_bytes(*b"UTC\0");
        user[4] = user[1];
        user[7] = 1;
        Self {
            user,
            saved: 0,
            blank: false,
            flicker: 0,
            soften: false,
            scratch: 0,
            revision: 0,
        }
    }
}
impl Console {
    pub fn load(bytes: Option<[u8; 84]>) -> Self {
        let mut state = Self::default();
        if let Some(b) = bytes.filter(|b| &b[..8] == MAGIC) {
            for (v, word) in state.user.iter_mut().zip(b[8..].chunks_exact(4)) {
                *v = u32::from_le_bytes(word.try_into().unwrap())
            }
        }
        state
    }
    fn file(&self) -> [u8; 84] {
        let mut out = [0; 84];
        out[..8].copy_from_slice(MAGIC);
        out[8..].copy_from_slice(self.user.map(u32::to_le_bytes).as_flattened());
        out
    }
    fn query(&self, index: u32) -> Option<(u32, Vec<u8>)> {
        Some(match index {
            0..=18 => (
                if matches!(index, 1 | 2 | 4 | 5) {
                    BINARY
                } else {
                    DWORD
                },
                self.user[index as usize].to_le_bytes().to_vec(),
            ),
            0xffff => (BINARY, self.image().to_vec()),
            0x100 => (BINARY, SERIAL.to_vec()),
            0x101 => (BINARY, MAC.to_vec()),
            0x103 => (DWORD, VIDEO.to_le_bytes().to_vec()),
            0x104 => (DWORD, GAME.to_le_bytes().to_vec()),
            _ => return None,
        })
    }
    fn image(&self) -> [u8; 256] {
        let mut data = [0; 256];
        data[0x34..0x40].copy_from_slice(SERIAL);
        data[0x40..0x46].copy_from_slice(&MAC);
        data[0x58..0x5c].copy_from_slice(&VIDEO.to_le_bytes());
        for (index, value) in self.user.iter().enumerate() {
            let p = OFFSETS[index];
            data[p..p + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (start, end) in [(0x34, 0x60), (0x64, 0xc0)] {
            let mut sum = 0u32;
            for word in data[start..end].chunks_exact(4) {
                let (low, carry) =
                    sum.overflowing_add(u32::from_le_bytes(word.try_into().unwrap()));
                sum = low + u32::from(carry);
            }
            data[start - 4..start].copy_from_slice(&(!sum).to_le_bytes());
        }
        data
    }
}
impl KernelState {
    pub fn widescreen(&self) -> bool {
        self.console.user[8] & 0x10000 != 0
    }
    pub fn video_blank(&self) -> bool {
        self.console.blank
    }
    fn settings(&mut self, n: u16, a: &[u32], mem: &mut XboxMemory) -> Result<u32, u32> {
        let index = a[0];
        let (kind, bytes) = self.console.query(index).ok_or(0xc0000034u32)?;
        if n == 29 {
            if index >= 19 {
                return Err(0xc0000022);
            }
            if a[1] != kind || a[3] != 4 {
                return Err(INVALID);
            }
            let value = mem.read_word(a[2]).map_err(|_| ACCESS)?;
            let mut updated = self.console.clone();
            updated.user[index as usize] = value;
            self.storage.write_settings(&updated.file())?;
            self.console = updated;
        } else {
            let len = bytes.len() as u32;
            if a[4] != 0 {
                mem.validate(a[4], 4, true).map_err(|_| ACCESS)?;
            }
            if a[3] < len {
                if a[4] != 0 {
                    mem.write_word(a[4], len).map_err(|_| ACCESS)?;
                }
                return Err(SMALL);
            }
            if a[1] != 0 {
                mem.validate(a[1], 4, true).map_err(|_| ACCESS)?;
            }
            mem.copy_to_guest(a[2], &bytes).map_err(|_| ACCESS)?;
            if a[1] != 0 {
                mem.write_word(a[1], kind).map_err(|_| ACCESS)?;
            }
            if a[4] != 0 {
                mem.write_word(a[4], len).map_err(|_| ACCESS)?;
            }
        }
        Ok(0)
    }
    pub(super) fn console_call(
        &mut self,
        n: u16,
        a: &[u32],
        mem: &mut XboxMemory,
    ) -> GuestResult<u32> {
        let state = &mut self.console;
        match n {
            1 => return Ok(state.saved),
            2 => match a[1] {
                6 => {
                    if a[3] != 0 {
                        mem.write_word(a[3], VIDEO | 1 | (state.user[8] & 0x1f0000))?
                    }
                }
                9 => state.blank = a[2] != 0,
                11 => state.flicker = a[2] as u8 & 7,
                14 => state.soften = a[2] != 0,
                _ => return Err(Fault::Unsupported("TV encoder option")),
            },
            4 => state.saved = a[0],
            9 => {
                if a[1] != 0 {
                    mem.validate(a[1], 4, true)?;
                }
                mem.write_word(a[0], 0x60)?;
                if a[1] != 0 {
                    mem.write_word(a[1], 0)?;
                }
            }
            24 | 29 => return Ok(self.settings(n, a, mem).unwrap_or_else(|status| status)),
            45 => {
                let p = a[1] as u8;
                let size = if a[2] as u8 == 0 { 1 } else { 2 };
                mem.validate(a[3], 4, true)?;
                let mut b = [0; 2];
                match a[0] as u8 & !1 {
                    0xa8 => {
                        let image = state.image();
                        b[0] = image[p as usize];
                        b[1] = image[p.wrapping_add(1) as usize];
                    }
                    0x20 if size == 1 => {
                        b[0] = match p {
                            1 => {
                                let b = b"P11"[state.revision as usize];
                                state.revision = (state.revision + 1) % 3;
                                b
                            }
                            3 => 0x60,
                            4 => SMC_VIDEO_MODE,
                            0x1b => state.scratch,
                            _ => return Ok(NOT_SUPPORTED),
                        }
                    }
                    _ => return Ok(NOT_SUPPORTED),
                }
                if size == 1 {
                    b[1] = 0;
                }
                mem.write_word(a[3], u32::from(u16::from_le_bytes(b)))?;
            }
            50 if a[0] as u8 & !1 == 0x20 && a[1] as u8 == 0x1b && a[2] as u8 == 0 => {
                state.scratch = a[3] as u8
            }
            50 => return Ok(NOT_SUPPORTED),
            366 => state.scratch = a[0] as u8,
            _ => return Err(Fault::Ordinal(n)),
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KERNEL, X86Cpu};
    use vektor_common::{RamSize, snapshot::Decoder};
    const P: u32 = KERNEL + 0x5000;
    fn machine() -> KernelState {
        KernelState::boot(X86Cpu::new(0x11000, KERNEL + 0x6000), 0x20000, 0x40000)
    }
    #[test]
    fn cross_title_settings_and_checkpoint_are_independent() {
        let root = std::env::temp_dir().join(format!(
            "vektor-console-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut first = machine();
        first.mount(None, Some(root.clone()), 1);
        assert!(!root.exists());
        assert!(!first.widescreen());
        let mut state = Vec::new();
        first.save(&mut state);
        mem.write_word(P, 0x10000).unwrap();
        assert_eq!(first.console_call(29, &[8, 4, P, 4], &mut mem), Ok(0));
        assert!(first.widescreen());
        let path = root.join("vektor/settings/console.dat");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 84);
        let restored = first.restore(&mut Decoder::new(&state)).unwrap();
        assert!(!restored.widescreen());
        let mut second = machine();
        second.mount(None, Some(root.clone()), 2);
        assert!(second.widescreen());
        second.console_call(2, &[0, 6, 0, P], &mut mem).unwrap();
        assert_eq!(mem.read_word(P), Ok(0x410101));
        mem.write_word(P, 0).unwrap();
        second.console_call(29, &[8, 4, P, 4], &mut mem).unwrap();
        assert!(!second.widescreen());
        std::fs::write(path, b"bad").unwrap();
        second.mount(None, Some(root.clone()), 3);
        assert!(!second.widescreen());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn complete_settings_query_returns_the_same_bytes_as_the_smbus_image() {
        let mut k = machine();
        let mut m = XboxMemory::new(RamSize::Retail);
        assert_eq!(
            k.settings(24, &[0xffff, P, P + 8, 255, P + 4], &mut m),
            Err(SMALL)
        );
        assert_eq!(m.read_word(P + 4), Ok(256));
        assert_eq!(
            k.settings(24, &[0xffff, P, P + 8, 256, P + 4], &mut m),
            Ok(0)
        );
        let mut image = [0; 256];
        m.copy_from_guest(P + 8, &mut image).unwrap();
        assert_eq!(image, k.console.image());
        assert_eq!(m.read_word(P), Ok(BINARY));
    }
    #[test]
    fn guest_invalid_buffers_do_not_change_user_or_factory_values() {
        let mut k = machine();
        let mut m = XboxMemory::new(RamSize::Retail);
        assert_eq!(
            k.settings(24, &[0x100, P, P + 4, 5, P + 16], &mut m),
            Err(SMALL)
        );
        assert_eq!(m.read_word(P + 16), Ok(12));
        assert_eq!(
            k.settings(24, &[7, P, P + 4, 4, u32::MAX], &mut m),
            Err(ACCESS)
        );
        assert_eq!(m.read_word(P + 4), Ok(0));
        assert_eq!(k.settings(29, &[0x103, 4, P, 4], &mut m), Err(0xc0000022));
        assert_eq!(k.settings(29, &[7, 4, 0xfffffff0, 4], &mut m), Err(ACCESS));
        for (index, value) in [(7, 1), (0x103, VIDEO), (0x104, 1)] {
            assert_eq!(k.settings(24, &[index, P, P + 4, 4, P + 8], &mut m), Ok(0));
            assert_eq!(
                [P, P + 4, P + 8].map(|addr| m.read_word(addr).unwrap()),
                [DWORD, value, 4]
            );
        }
    }
    #[test]
    fn eeprom_and_smc_reads_are_zero_extended_and_match_kernel_settings() {
        let mut k = machine();
        let mut m = XboxMemory::new(RamSize::Retail);
        m.write_word(P, 7).unwrap();
        k.settings(29, &[7, 4, P, 4], &mut m).unwrap();
        k.console_call(366, &[0x42], &mut m).unwrap();
        for (device, command, word, expected) in [
            (0xa9, 0x90, 0, 7),
            (0xa8, 0x58, 1, 0x100),
            (0x20, 0x1b, 0, 0x42),
            (0x21, 3, 0, 0x60),
        ] {
            m.write_word(P, u32::MAX).unwrap();
            assert_eq!(
                k.console_call(45, &[device, command, word, P], &mut m),
                Ok(0)
            );
            assert_eq!(m.read_word(P), Ok(expected));
        }
    }
}
