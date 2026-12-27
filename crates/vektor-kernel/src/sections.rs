//! XBE section residency. Only the validated boot image can supply bytes,
//! extents and permissions. The caller supplies a descriptor address.
use super::{GuestResult, INVALID, KernelState};
use std::{collections::BTreeMap, sync::Arc};
use vektor_common::snapshot::{Decoder, Snapshot, StateError, StateResult};
use vektor_loader::Xbe;
use vektor_mem::{PAGE, Permissions, RO, XboxMemory};

const MASK: u32 = !(PAGE as u32 - 1);
const PRELOAD: u32 = 2;
#[derive(Clone)]
struct Region {
    header: u32,
    start: u32,
    end: u32,
    flags: u32,
    bytes: Arc<[u8]>,
    refs: u32,
    edges: [u32; 2],
}
impl Region {
    fn head(&self) -> u32 {
        self.start & MASK
    }
    fn tail(&self) -> u32 {
        (self.end - 1) & MASK
    }
    fn rights(&self, page: u32) -> Permissions {
        Permissions {
            execute: self.flags & 4 != 0,
            write: self.flags & 1 != 0
                && (page != self.head() || self.flags & 16 == 0)
                && (page != self.tail() || self.flags & 32 == 0),
        }
    }
}
#[derive(Default, Clone)]
pub(super) struct Sections {
    image_base: u32,
    header_end: u32,
    entries: Vec<Region>,
}
impl KernelState {
    /// Capture initialized bytes after the thunk linker has patched the image.
    pub fn install_sections(&mut self, mem: &mut XboxMemory, image: &Xbe<'_>) -> GuestResult<()> {
        let mut sections = Sections {
            image_base: image.base,
            header_end: image.header_end(),
            entries: Vec::with_capacity(image.sections.len()),
        };
        let first = image.sections.iter().map(|s| s.header).min().unwrap_or(0);
        let end = first + image.sections.len() as u32 * 56;
        for s in &image.sections {
            let range = s.address..s.address + s.size;
            let mut edges = [0; 2];
            for (i, p) in edges.iter_mut().enumerate() {
                let v = mem.read_word(s.header + 28 + i as u32 * 4)?;
                if v >= image.base + 0x178
                    && v <= image.header_end() - 2
                    && v & 1 == 0
                    && !(first..end).contains(&v)
                {
                    *p = v;
                }
            }
            let active = s.flags & PRELOAD != 0
                || range.contains(&image.entry)
                || range.contains(&image.thunk_table)
                || image.tls.as_ref().is_some_and(|t| {
                    (range.start < t.end && t.start < range.end)
                        || range.contains(&t.index)
                        || range.contains(&t.callbacks)
                });
            let start = s.address as usize;
            let bytes = Arc::from(&mem.ram()[start..start + s.data.len()]);
            if !active {
                mem.physical_bytes_mut(s.address, s.size as usize)?.fill(0);
            }
            sections.entries.push(Region {
                header: s.header,
                start: s.address,
                end: range.end,
                flags: s.flags,
                bytes,
                refs: u32::from(active),
                edges,
            });
        }
        for s in &sections.entries {
            if s.refs == 0 || s.flags & 48 != 0 {
                sections.remap(mem, s)?;
            }
        }
        self.sections = sections;
        self.publish_section_counts(mem)
    }
    pub fn publish_section_counts(&self, mem: &mut XboxMemory) -> GuestResult<()> {
        let mut counts = BTreeMap::<u32, u16>::new();
        for s in &self.sections.entries {
            mem.write_phys(s.header + 24, &s.refs.to_le_bytes())?;
            for (i, p) in s.edges.into_iter().enumerate() {
                if p != 0 && (i == 0 || p != s.edges[0]) {
                    *counts.entry(p).or_default() += u16::from(s.refs != 0);
                }
            }
        }
        for (p, n) in counts {
            mem.write_phys(p, &n.to_le_bytes())?;
        }
        Ok(())
    }
}
impl Sections {
    pub(super) fn base(&self) -> u32 {
        self.image_base
    }
    fn remap(&self, mem: &mut XboxMemory, changed: &Region) -> GuestResult<()> {
        // Adjacent regions may share a page. Remove only permissions no
        // longer contributed by another resident region or the image header.
        let mut index = self.entries.partition_point(|s| s.end <= changed.head());
        for page in (changed.head()..=changed.tail()).step_by(PAGE) {
            while index < self.entries.len() && self.entries[index].end <= page {
                index += 1;
            }
            let mut rights = (page < self.header_end).then_some(RO);
            for r in self.entries[index..]
                .iter()
                .take_while(|r| r.start < page + PAGE as u32)
            {
                if r.refs != 0 {
                    let v = r.rights(page);
                    let out = rights.get_or_insert(RO);
                    out.execute |= v.execute;
                    out.write |= v.write;
                }
            }
            mem.map_user_page(page, rights, false)?;
        }
        Ok(())
    }
    pub(super) fn change(
        &mut self,
        mem: &mut XboxMemory,
        header: u32,
        load: bool,
    ) -> GuestResult<u32> {
        let Some(i) = self.entries.iter().position(|r| r.header == header) else {
            return Ok(INVALID);
        };
        let r = &mut self.entries[i];
        let old = r.refs;
        if load {
            if old == i32::MAX as u32 {
                return Ok(INVALID);
            }
            r.refs += 1;
        } else {
            if old == 0 {
                return Ok(INVALID);
            }
            r.refs -= 1;
        }
        mem.write_phys(header + 24, &r.refs.to_le_bytes())?;
        if old != 0 && r.refs != 0 {
            return Ok(0);
        }
        let out = mem.physical_bytes_mut(r.start, (r.end - r.start) as usize)?;
        out.fill(0);
        if load {
            out[..r.bytes.len()].copy_from_slice(&r.bytes);
        }
        let r = &self.entries[i];
        self.remap(mem, r)?;
        for (edge, p) in r.edges.into_iter().enumerate() {
            if p == 0 || (edge == 1 && p == r.edges[0]) {
                continue;
            }
            let count = self
                .entries
                .iter()
                .filter(|s| s.refs != 0 && s.edges.contains(&p))
                .count();
            mem.write_phys(p, &(count as u16).to_le_bytes())?;
        }
        Ok(0)
    }
    pub(super) fn save(&self, out: &mut Vec<u8>) {
        (self.entries.len() as u32).encode(out);
        for r in &self.entries {
            r.refs.encode(out);
        }
    }
    pub(super) fn restore(&self, input: &mut Decoder<'_>) -> StateResult<Self> {
        let mut candidate = self.clone();
        if input.version() >= 25 && input.count(4096)? != self.entries.len() {
            return Err(StateError::Corrupt);
        }
        for r in &mut candidate.entries {
            r.refs = if input.version() >= 25 {
                input.read()?
            } else {
                1
            };
            if r.refs > i32::MAX as u32 {
                return Err(StateError::Corrupt);
            }
        }
        Ok(candidate)
    }
}
