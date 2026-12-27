//! Explicit RTL software exceptions on a flat guest stack. Guest handlers
//! run in the interpreter and return a disposition to the callback sentinel.
use super::*;

// Xbox FLOATING_SAVE_AREA has a 512-byte FX image and a CR0 NPX word.
// Integer and control state follow that area in the Xbox CONTEXT layout.
const SIZE: usize = 568;
const INTEGER: usize = 520;
const REGISTERS: [usize; 7] = [7, 6, 3, EDX, ECX, EAX, 5];
const BAD: Fault = Fault::Unsupported("invalid Xbox exception frame");
const END: u32 = u32::MAX;
const RECORD: u32 = 80;

fn capture(cpu: &mut X86Cpu, ret: u32, sp: u32) -> [u8; SIZE] {
    let mut context = [0u8; SIZE];
    context[..4].copy_from_slice(&0x1000bu32.to_le_bytes());
    context[4..468].copy_from_slice(&cpu.numeric.fx_image());
    let (cs, ss) = cpu.context_segments();
    let control = [
        ret,
        u32::from(cs),
        cpu.flags.materialize(),
        sp,
        u32::from(ss),
    ];
    for (slot, value) in context[INTEGER..]
        .chunks_exact_mut(4)
        .zip(REGISTERS.map(|i| cpu.gpr[i]).into_iter().chain(control))
    {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    context
}
fn resume(cpu: &mut X86Cpu, mem: &XboxMemory, ptr: u32) -> GuestResult<()> {
    let mut data = [0; SIZE];
    mem.copy_from_guest(ptr, &mut data)?;
    let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let flags = word(0);
    let (cs, ss) = cpu.context_segments();
    if flags & 0x10003 != 0x10003 || word(552) != u32::from(cs) || word(564) != u32::from(ss) {
        return Err(BAD);
    }
    if flags & 8 != 0 {
        cpu.numeric
            .restore_fx_image(data[4..468].try_into().unwrap())?;
    }
    for (i, reg) in REGISTERS.into_iter().enumerate() {
        cpu.gpr[reg] = word(INTEGER + i * 4);
    }
    cpu.eip = word(548);
    cpu.restore_context_flags(word(556));
    cpu.gpr[ESP] = word(560);
    Ok(())
}

#[derive(Debug, Clone)]
pub(super) struct Dispatch {
    pub(super) apc_depth: u8,
    record: u32,
    code: u32,
    continuable: bool,
    address: u32,
    context: u32,
    frame: u32,
    high: u32,
    remaining: u16,
}
vektor_common::state_fields!(
    Dispatch {
        apc_depth,
        record,
        code,
        continuable,
        address,
        context,
        frame,
        high,
        remaining
    },
    |d| d.valid()
);

impl Dispatch {
    fn valid(&self) -> bool {
        self.apc_depth <= NESTING_LIMIT as u8
            && self.context >= 20
            && self.context % 16 == 12
            && self
                .context
                .checked_add(SIZE as u32)
                .is_some_and(|p| p <= self.high)
            && self.record <= u32::MAX - RECORD
            && self.valid_node(self.frame)
            && self.remaining <= 256
    }
    fn valid_node(&self, node: u32) -> bool {
        node % 4 == 0
            && node >= self.context.saturating_add(SIZE as u32)
            && node.checked_add(8).is_some_and(|p| p <= self.high)
    }
    fn fault(&self) -> Fault {
        Fault::GuestException {
            code: self.code,
            address: self.address,
        }
    }
    fn enter(&mut self, cpu: &mut X86Cpu, mem: &mut XboxMemory) -> GuestResult<()> {
        if self.frame == END {
            return Err(self.fault());
        }
        if self.remaining == 0 || !self.valid() {
            return Err(BAD);
        }
        let handler = mem.read_word(self.frame + 4)?;
        if handler == 0 {
            return Err(BAD);
        }
        let sp = self.context - 20;
        // EXCEPTION_ROUTINE(record, establisher, context, dispatcher).
        mem.copy_to_guest(
            sp,
            [CALLBACK_RETURN, self.record, self.frame, self.context, 0]
                .map(u32::to_le_bytes)
                .as_flattened(),
        )?;
        self.remaining -= 1;
        cpu.gpr[ESP] = sp;
        cpu.eip = handler;
        Ok(())
    }
}

impl Thread {
    pub(crate) fn rtl_exception(
        &mut self,
        mem: &mut XboxMemory,
        n: u16,
        arg: u32,
        ret: u32,
        sp: u32,
    ) -> GuestResult<Effect> {
        let cpu = &mut self.cpu;
        let context = capture(cpu, ret, sp);
        // The executive and RTL entry points share the guest record ABI.
        let n = match n {
            26 => 302,
            27 => 303,
            other => other,
        };
        if n == 265 {
            mem.validate(arg, SIZE, true)?;
            mem.copy_to_guest(arg, &context)?;
            cpu.gpr[ESP] = sp;
            cpu.eip = ret;
            return Ok(Effect::Continue);
        }
        if self.irql != 0 || cpu.paging().is_some() || self.apc.exceptions.len() >= NESTING_LIMIT {
            return Err(Fault::Unsupported("raised or nested exception limit"));
        }
        let fs = cpu.fs_base;
        if fs == 0 || fs > u32::MAX - 12 {
            return Err(BAD);
        }
        let frame = mem.read_word(fs)?;
        let high = mem.read_word(fs + 4)?;
        let low = mem.read_word(fs + 8)?;
        let top = cpu.gpr[ESP];
        let (record, ceiling, code, continuable) = if n == 302 {
            mem.validate(arg, RECORD as usize, false)?;
            if mem.read_word(arg + 16)? > 15 {
                return Err(BAD);
            }
            (
                arg,
                top,
                mem.read_word(arg)?,
                mem.read_word(arg + 4)? & 1 == 0,
            )
        } else {
            let p = top.checked_sub(RECORD).ok_or(BAD)?;
            (p, p, arg, false)
        };
        let ptr = (ceiling.checked_sub(SIZE as u32 + 16).ok_or(BAD)? & !15) + 12;
        let bottom = ptr.checked_sub(20).ok_or(BAD)?;
        let bytes = (top - bottom) as usize;
        if bottom < low
            || sp > high
            || cpu.stack_address(bottom, bytes, true)? != bottom
            || (n == 302 && record < top && record.saturating_add(RECORD) > bottom)
        {
            return Err(BAD);
        }
        mem.validate(bottom, bytes, true)?;
        if n == 303 {
            mem.copy_to_guest(record, &[0; RECORD as usize])?;
            mem.write_word(record, code)?;
            mem.write_word(record + 4, 1)?;
        }
        mem.write_word(record + 12, ret)?;
        let mut dispatch = Dispatch {
            apc_depth: self.apc.active.len() as u8,
            record,
            code,
            continuable,
            address: ret,
            context: ptr,
            frame,
            high,
            remaining: 256,
        };
        if frame == END {
            return Err(dispatch.fault());
        }
        if frame < sp {
            return Err(BAD);
        }
        mem.copy_to_guest(ptr, &context)?;
        dispatch.enter(cpu, mem)?;
        self.apc.exceptions.push(dispatch);
        Ok(Effect::Continue)
    }

    pub(super) fn finish_exception(&mut self, mem: &mut XboxMemory) -> GuestResult<()> {
        let d = self.apc.exceptions.last_mut().ok_or(BAD)?;
        let sp = self.cpu.gpr[ESP];
        if self.irql != 0 || !(sp == d.context - 16 || sp == d.context) {
            return Err(BAD);
        }
        match self.cpu.gpr[EAX] {
            0 if d.continuable => {
                resume(&mut self.cpu, mem, d.context)?;
                self.apc.exceptions.pop();
                Ok(())
            }
            0 => Err(d.fault()),
            1 => {
                let next = mem.read_word(d.frame)?;
                if next <= d.frame {
                    return Err(BAD);
                }
                d.frame = next;
                d.enter(&mut self.cpu, mem)
            }
            _ => Err(Fault::Unsupported("nested or collided exception unwind")),
        }
    }
}
