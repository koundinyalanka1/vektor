//! Ordered HAL shutdown callbacks. Guest LIST_ENTRY links mirror the
//! registration order, but the host never follows guest-supplied links.
use super::*;
const LIMIT: usize = 256;
const HEAD: u32 = KERNEL + 0x940;

#[derive(Default)]
pub(crate) struct Shutdown {
    queue: Vec<(u32, i32)>,
    started: bool,
}
impl Snapshot for Shutdown {
    fn encode(&self, out: &mut Vec<u8>) {
        self.started.encode(out);
        (self.queue.len() as u32).encode(out);
        for (ptr, priority) in &self.queue {
            ptr.encode(out);
            priority.encode(out);
        }
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 32 {
            return Ok(Self::default());
        }
        let mut s = Self {
            started: d.read()?,
            queue: vec![],
        };
        for _ in 0..d.count(LIMIT)? {
            let p: u32 = d.read()?;
            let priority: i32 = d.read()?;
            if p == 0 || p > u32::MAX - 15 || s.queue.iter().any(|&(x, y)| x == p || y < priority) {
                return Err(StateError::Corrupt);
            }
            s.queue.push((p, priority));
        }
        Ok(s)
    }
}

impl Shutdown {
    pub(crate) fn register(&mut self, p: u32, add: bool, mem: &mut XboxMemory) -> GuestResult<u32> {
        let mut next = self.queue.clone();
        let existing = next.iter().position(|&(k, _)| k == p);
        if add {
            if self.started || existing.is_some() {
                return Ok(0);
            }
            if next.len() == LIMIT || p == 0 {
                return Err(Fault::Unsupported("invalid HAL shutdown registration"));
            }
            mem.validate(p, 16, true)?;
            let priority = mem.read_word(p + 4)? as i32;
            let at = next.partition_point(|&(_, x)| x >= priority);
            next.insert(at, (p, priority));
        } else if let Some(at) = existing {
            next.remove(at);
        } else {
            return Ok(0);
        }
        // Preflight every modified record before relinking the circular list.
        mem.validate(p, 16, true)?;
        for &(k, _) in &next {
            mem.validate(k, 16, true)?
        }
        if !add {
            mem.copy_to_guest(p + 8, &[0; 8])?;
        }
        let mut prev = HEAD;
        for item in next.iter().map(|&(k, _)| k + 8).chain([HEAD]) {
            mem.write_word(prev, item)?;
            mem.write_word(item + 4, prev)?;
            prev = item;
        }
        self.queue = next;
        Ok(0)
    }

    pub(crate) fn enter(&mut self, cpu: &mut X86Cpu, mem: &mut XboxMemory) -> GuestResult<bool> {
        let Some(&(p, _)) = self.queue.first() else {
            return Ok(false);
        };
        let target = mem.read_word(p)?;
        let sp = cpu.stack_adjust(cpu.gpr[ESP], 0u32.wrapping_sub(8));
        let frame = cpu.stack_address(sp, 8, true)?;
        if cpu.paging().is_some() {
            return Err(Fault::Unsupported("paged shutdown callback stack"));
        }
        mem.validate(frame, 8, true)?;
        self.register(p, false, mem)?;
        self.started = true;
        // RET 4 re-enters HalReturnToFirmware with its original arguments.
        mem.write_word(frame, cpu.eip)?;
        mem.write_word(frame + 4, p)?;
        cpu.gpr[ESP] = sp;
        cpu.eip = target;
        Ok(true)
    }
}
