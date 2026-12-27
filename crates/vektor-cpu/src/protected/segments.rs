//! Cached limits and access rights. A descriptor edit becomes visible on
//! the next segment load. The effective offset wraps before the base is added.
use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) struct Bounds {
    limit: u32,
    rights: u32,
}
vektor_common::state_fields!(Bounds { limit, rights });
impl Bounds {
    pub(super) fn initial(selectors: [u16; 6]) -> [Self; 6] {
        std::array::from_fn(|i| Self::flat(i, selectors[i]))
    }
    pub(super) fn flat(i: usize, sel: u16) -> Self {
        let rights = if sel & !3 == 0 {
            0
        } else {
            (if i == 1 { 0xc09b00 } else { 0xc09300 }) | (u32::from(sel & 3) << 13)
        };
        Self {
            limit: u32::MAX,
            rights,
        }
    }
    pub(super) fn clear_on_return(self, level: u16) -> bool {
        (self.rights & 0x1c00) != 0x1c00 && ((self.rights >> 13) & 3) < u32::from(level)
    }
    fn allows(self, offset: u32, len: usize, write: bool) -> bool {
        let Some(last) = offset.checked_add(len as u32 - 1) else {
            return false;
        };
        let access = self.rights >> 8;
        if access & 0x90 != 0x90
            || if write {
                access & 10 != 2
            } else {
                access & 10 == 8
            }
        {
            return false;
        }
        if access & 12 == 4 {
            // expand-down data segment
            offset > self.limit && (self.rights & 0x400000 != 0 || last <= 0xffff)
        } else {
            last <= self.limit
        }
    }
}
impl From<Descriptor> for Bounds {
    fn from(d: Descriptor) -> Self {
        Self {
            limit: d.limit,
            rights: d.rights,
        }
    }
}

impl X86Cpu {
    #[inline]
    pub(crate) fn data_address(
        &self,
        segment: u8,
        offset: u32,
        len: usize,
        write: bool,
    ) -> GuestResult<u32> {
        let i = if segment == 6 { 3 } else { segment };
        if !self.system.bounds[i as usize].allows(offset, len, write) {
            return Err(if i == 2 {
                Fault::Segment {
                    vector: 12,
                    code: 0,
                }
            } else {
                Fault::Protection(0)
            });
        }
        Ok(offset.wrapping_add(self.segment_base(i)))
    }
}

impl X86Cpu {
    #[inline]
    pub(crate) fn code_segment(&self) -> crate::CodeSegment {
        let bound = self.system.bounds[1];
        crate::CodeSegment {
            base: self.system.bases[1],
            limit: bound.limit,
            short: bound.rights & 0x400000 == 0,
        }
    }
    #[inline]
    pub(crate) fn near_target(&self, offset: u32) -> GuestResult<u32> {
        if offset > self.system.bounds[1].limit {
            Err(Fault::Protection(0))
        } else {
            Ok(offset)
        }
    }
}

impl X86Cpu {
    /// SS.B selects the implicit pointer width independently of CS.D and
    /// the instruction's operand size. A 16-bit update retains high ESP.
    #[inline]
    fn stack_mask(&self) -> u32 {
        if self.system.bounds[2].rights & 0x400000 != 0 {
            u32::MAX
        } else {
            0xffff
        }
    }
    #[inline]
    pub(super) fn stack_offset(&self, sp: u32) -> u32 {
        sp & self.stack_mask()
    }
    #[inline]
    pub(crate) fn stack_set(&self, old: u32, value: u32) -> u32 {
        let mask = self.stack_mask();
        (old & !mask) | (value & mask)
    }
    #[inline]
    pub fn stack_adjust(&self, sp: u32, delta: u32) -> u32 {
        self.stack_set(sp, sp.wrapping_add(delta))
    }
    #[inline]
    pub fn stack_address(&self, sp: u32, bytes: usize, write: bool) -> GuestResult<u32> {
        self.data_address(2, self.stack_offset(sp), bytes, write)
    }
}
