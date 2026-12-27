//! NV1A PFIFO, single active CACHE1 channel. Register layout follows the
//! public envytools rnndb/fifo/nv4_pfifo.xml description.
use super::{Nv2aState, PfifoCommandProcessor};
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

const RAMIN: u32 = 0xfd70_0000;
const CACHE: u32 = 0xfd00_3200;
const USER: u32 = 0xfd80_0000;
const MAX_WORDS: usize = 4096;
const FRAME_WORDS: usize = 262144;
const FRAME_PIXELS: usize = 32 * 1024 * 1024;
const MAX_CONTROL_WORDS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Region {
    pub base: u32,
    pub limit: u32, // last legal byte, relative to base
}
impl Region {
    pub fn address(self, offset: u32, len: usize, ram_len: usize) -> GuestResult<u32> {
        let end = u64::from(offset) + len as u64;
        if end > u64::from(self.limit) + 1 || u64::from(self.base) + end > ram_len as u64 {
            return Err(Fault::InvalidPacket(offset));
        }
        self.base
            .checked_add(offset)
            .ok_or(Fault::InvalidPacket(offset))
    }
}

pub(super) struct Dma {
    // PRAMIN aperture, addressed in 16-byte instances by the FIFO.
    ramin: Box<[u32]>,
    ramht: u32,
    mode: u32,
    intr: u32,
    enables: u32,
    push: u32,
    push1: u32,
    pull: u32,
    dma_push: u32,
    fetch: u32,
    instance: u32,
    put: u32,
    get: u32,
    reference: u32,
    return_pc: Option<u32>,
    error: u32,
    branch_count: usize,
    classes: [u8; 8],
    pub words: u64,
    frame_words: usize,
    pixels_left: usize,
}
vektor_common::state_fields!(Region { base, limit });
vektor_common::state_fields!(
    Dma {
        ramin,
        ramht,
        mode,
        intr,
        enables,
        push,
        push1,
        pull,
        dma_push,
        fetch,
        instance,
        put,
        get,
        reference,
        return_pc,
        error,
        branch_count,
        classes,
        words,
        frame_words,
        pixels_left
    },
    |d| d.ramin.len() == 0x40000
        && d.instance <= 0xffff
        && d.frame_words <= FRAME_WORDS
        && d.branch_count <= MAX_CONTROL_WORDS
        && d.pixels_left <= FRAME_PIXELS
);

impl Default for Dma {
    fn default() -> Self {
        Self {
            ramin: vec![0; 0x40000].into_boxed_slice(),
            ramht: 0,
            mode: 0,
            intr: 0,
            enables: 0,
            push: 0,
            push1: 0,
            pull: 0,
            dma_push: 0,
            fetch: 0,
            instance: 0,
            put: 0,
            get: 0,
            reference: 0,
            return_pc: None,
            error: 0,
            branch_count: 0,
            classes: [0; 8],
            words: 0,
            frame_words: 0,
            pixels_left: FRAME_PIXELS,
        }
    }
}
impl Dma {
    pub fn irq(&self) -> bool {
        self.intr & self.enables != 0
    }
    pub fn vblank(&mut self) {
        self.frame_words = 0;
        self.pixels_left = FRAME_PIXELS;
    }
    fn channel(&self) -> u32 {
        self.push1 & 31
    }
    pub fn pending(&self) -> bool {
        self.get != self.put
            && self.push & self.pull & self.dma_push & 1 != 0
            && self.push1 & 0x100 != 0
            && self.mode & (1 << self.channel()) != 0
            && self.dma_push & 0x1000 == 0
            && self.error == 0
    }
    fn register(&self, va: u32) -> u32 {
        let user = USER + (self.channel() << 16);
        match va.wrapping_sub(user) {
            off @ (0x40 | 0x44 | 0x48) => CACHE + off,
            _ => va,
        }
    }
    pub fn read(&self, va: u32, parser: &PfifoCommandProcessor) -> GuestResult<u32> {
        if va & 3 != 0 {
            return Err(Fault::Mmio(va));
        }
        Ok(match self.register(va) {
            RAMIN..=0xfd7f_fffc => self.ramin[((va - RAMIN) / 4) as usize],
            0xfd00_2100 => self.intr,
            0xfd00_2140 => self.enables,
            0xfd00_2210 => self.ramht,
            0xfd00_2504 => self.mode,
            0xfd00_3200 => self.push,
            0xfd00_3204 => self.push1,
            0xfd00_3214 => u32::from(self.get == self.put) << 4,
            0xfd00_3220 => {
                self.dma_push
                    | (u32::from(self.get == self.put) << 8)
                    | (u32::from(self.pending()) << 4)
            }
            0xfd00_3224 => self.fetch,
            0xfd00_3228 => {
                (self.error << 29)
                    | (u32::from(parser.pending) << 18)
                    | (u32::from(parser.channel) << 13)
                    | u32::from(parser.offset & 0x1ffc)
                    | u32::from(!parser.increment && parser.pending != 0)
            }
            0xfd00_322c => self.instance,
            0xfd00_3240 => self.put,
            0xfd00_3244 => self.get,
            0xfd00_3248 => self.reference,
            0xfd00_324c => self.return_pc.map_or(0, |pc| pc | 1),
            0xfd00_3250 => self.pull,
            _ => return Err(Fault::Mmio(va)),
        })
    }
    pub fn write(
        &mut self,
        va: u32,
        v: u32,
        parser: &mut PfifoCommandProcessor,
    ) -> GuestResult<()> {
        if va & 3 != 0 {
            return Err(Fault::Mmio(va));
        }
        match self.register(va) {
            RAMIN..=0xfd7f_fffc => self.ramin[((va - RAMIN) / 4) as usize] = v,
            0xfd00_2100 => self.intr &= !v,
            0xfd00_2140 => self.enables = v,
            0xfd00_2210 => self.ramht = v,
            0xfd00_2504 => self.mode = v,
            0xfd00_3200 => self.push = v & 1,
            0xfd00_3204 => {
                if v & 31 != self.channel() {
                    if self.get != self.put || parser.pending != 0 || self.return_pc.is_some() {
                        return Err(Fault::Unsupported("active PFIFO channel switch"));
                    }
                    self.classes = [0; 8];
                }
                self.push1 = v & 0x11f;
            }
            0xfd00_3220 => self.dma_push = v & 0x1001,
            0xfd00_3224 => self.fetch = v,
            0xfd00_3228 => {
                parser.pending = ((v >> 18) & 0x7ff) as u16;
                parser.channel = ((v >> 13) & 7) as u8;
                parser.offset = (v & 0x1ffc) as u16;
                parser.increment = v & 1 == 0;
                self.error = v >> 29;
            }
            0xfd00_322c => self.instance = v & 0xffff,
            0xfd00_3240 => self.put = v,
            0xfd00_3244 => {
                self.get = v;
                self.branch_count = 0;
            }
            0xfd00_3248 => self.reference = v,
            0xfd00_324c => self.return_pc = (v & 1 != 0).then_some(v & !3),
            0xfd00_3250 => self.pull = v & 1,
            _ => return Err(Fault::Mmio(va)),
        }
        Ok(())
    }
    fn instance_word(&self, mem: &XboxMemory, at: usize) -> u32 {
        // The low part of PRAMIN may be a RAM alias. Higher instances
        // and guests using the raw aperture retain the device storage.
        mem.read_word(RAMIN + 4 * at as u32)
            .unwrap_or_else(|_| self.ramin[at])
    }
    fn object(&self, mem: &XboxMemory, handle: u32) -> GuestResult<usize> {
        let bits = 9 + ((self.ramht >> 16) & 3);
        let mask = (1u32 << bits) - 1;
        let mut hash = self.channel() << (bits - 4);
        let mut part = handle;
        while part != 0 {
            hash ^= part & mask;
            part >>= bits;
        }
        let base = ((self.ramht & 0x1f0) << 8) as usize;
        let probes = 16 << ((self.ramht >> 24) & 3);
        for step in 0..probes {
            let at = (base / 4) + (((hash + step) & mask) as usize) * 2;
            let context = self.instance_word(mem, at + 1);
            if self.instance_word(mem, at) == handle
                && context >> 31 != 0
                && (context >> 24) & 31 == self.channel()
            {
                return Ok(((context & 0xffff) * 4) as usize);
            }
        }
        Err(Fault::InvalidPacket(handle))
    }
    fn region(&self, mem: &XboxMemory, at: usize) -> GuestResult<Region> {
        let flags = self.instance_word(mem, at);
        if !matches!(flags & 0xfff, 2 | 3 | 0x3d) {
            return Err(Fault::InvalidPacket(flags));
        }
        let base = (self.instance_word(mem, at + 2) & !4095) | (flags >> 20);
        Ok(Region {
            base,
            limit: self.instance_word(mem, at + 1),
        })
    }
    pub fn copy_instance(&self, mem: &XboxMemory, handle: u32) -> GuestResult<u16> {
        let at = self.object(mem, handle)?;
        if !matches!(self.instance_word(mem, at) & 255, 0x42 | 0x62) {
            return Err(Fault::InvalidPacket(handle));
        }
        Ok((at / 4) as u16)
    }
    pub fn context(&self, mem: &XboxMemory, handle: u32) -> GuestResult<Region> {
        self.region(mem, self.object(mem, handle)?)
    }
    fn control(&mut self, word: u32, next: u32) -> GuestResult<Option<u32>> {
        let target = if word & 0xe000_0003 == 0x2000_0000 {
            word & 0x1fff_fffc
        } else if word & 3 == 1 {
            word & !3
        } else if word & 3 == 2 {
            if self.return_pc.is_some() {
                self.error = 1;
                return Err(Fault::InvalidPacket(word));
            }
            self.return_pc = Some(next);
            word & !3
        } else if word == 0x0002_0000 {
            let Some(pc) = self.return_pc.take() else {
                self.error = 3;
                return Err(Fault::InvalidPacket(word));
            };
            pc
        } else {
            return Ok(None);
        };
        self.branch_count += 1;
        if self.branch_count > MAX_CONTROL_WORDS || target == self.get {
            return Err(Fault::InvalidPacket(word));
        }
        Ok(Some(target))
    }
}

impl Nv2aState {
    pub fn pending(&self) -> bool {
        self.master.engines & 0x1100 == 0x1100
            && self.master.graph_intr & 0x10_0000 == 0
            && self.setup.fifo_enabled()
            && self.dma.pending()
    }
    pub fn dma_words(&self) -> u64 {
        self.dma.words
    }
    pub fn service(&mut self, mem: &mut XboxMemory) -> GuestResult<()> {
        if !self.pending() {
            return Ok(());
        }
        let result = self.drain(mem);
        if result.is_err() {
            self.dma.intr |= 1 << 12;
            self.dma.dma_push |= 1 << 12;
            if self.dma.error == 0 {
                self.dma.error = 4;
            }
        }
        result
    }
    fn drain(&mut self, mem: &mut XboxMemory) -> GuestResult<()> {
        let dma = &mut self.dma;
        let region = dma.region(mem, dma.instance as usize * 4)?;
        let stop = dma.put;
        if (stop | dma.get | region.base) & 3 != 0 {
            return Err(Fault::InvalidPacket(stop));
        }
        region.address(stop, 0, mem.ram().len())?;
        for _ in 0..MAX_WORDS {
            if dma.get == stop {
                break;
            }
            if dma.frame_words == FRAME_WORDS {
                return Err(Fault::Unsupported("PFIFO frame limit"));
            }
            dma.frame_words += 1;
            let at = region.address(dma.get, 4, mem.ram().len())? as usize;
            let word = u32::from_le_bytes(mem.ram()[at..at + 4].try_into().unwrap());
            let next = dma
                .get
                .checked_add(4)
                .ok_or(Fault::InvalidPacket(dma.get))?;
            dma.words = dma.words.wrapping_add(1);
            if self.fifo.pending == 0 {
                if let Some(target) = dma.control(word, next)? {
                    region.address(target, 0, mem.ram().len())?;
                    dma.get = target;
                    continue;
                }
            }
            dma.branch_count = 0;
            if let Some(method) = self.fifo.word(word)? {
                let index = method.subchannel as usize;
                match method.offset {
                    0 => {
                        let at = dma.object(mem, method.data)?;
                        dma.classes[index] = (dma.instance_word(mem, at) & 0xff) as u8;
                        self.copies.bind(index, (at / 4) as u16, dma.classes[index]);
                    }
                    0x50 => dma.reference = method.data,
                    0x100 if dma.classes[index] == 0x97 && method.data != 0 => {
                        self.setup.trap(dma.channel(), method)?;
                        self.master.graph_intr |= 0x10_0000;
                        dma.get = next;
                        break;
                    }
                    0x180
                        if matches!(
                            dma.classes[index],
                            0x39 | 0x42 | 0x62 | 0x5f | 0x9f | 0x97
                        ) =>
                    {
                        if method.data != 0 {
                            dma.context(mem, method.data)?;
                        }
                        self.setup.notify[index] = method.data;
                    }
                    _ if matches!(dma.classes[index], 0x39 | 0x42 | 0x62 | 0x5f | 0x9f) => {
                        let mut pixels = dma.pixels_left;
                        self.copies.method(method, dma, mem, &mut pixels)?;
                        dma.pixels_left = pixels;
                    }
                    _ if dma.classes[index] == 0x97 => {
                        if !self.setup.kelvin(method, dma, mem)? {
                            let mut pixels = dma.pixels_left;
                            self.graph.method(method, dma, mem, &mut pixels)?;
                            dma.pixels_left = pixels;
                            if matches!(method.offset, 0x1d8c | 0x1d90) {
                                let addr = if method.offset == 0x1d8c {
                                    0xfd40_1a88
                                } else {
                                    0xfd40_186c
                                };
                                self.setup.write(addr, method.data)?;
                            }
                        }
                    }
                    _ => return Err(Fault::Unsupported("unbound or unsupported PFIFO object")),
                }
            }
            dma.get = next;
        }
        Ok(())
    }
}
