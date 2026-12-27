//! Xbox interlocked operations run within one scheduler dispatch. Preflight
//! all affected links before publishing any part of a list mutation.
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

fn pair(mem: &XboxMemory, p: u32) -> GuestResult<u64> {
    let mut b = [0; 8];
    mem.copy_from_guest(p, &mut b)?;
    Ok(u64::from_le_bytes(b))
}
fn update(mem: &mut XboxMemory, fields: &[(u32, u32)]) -> GuestResult<()> {
    for &(p, _) in fields {
        mem.validate(p, 4, true)?;
    }
    for &(p, v) in fields {
        mem.write_word(p, v)?;
    }
    Ok(())
}
fn back(p: u32) -> GuestResult<u32> {
    p.checked_add(4).ok_or(Fault::Read(p))
}

fn list(mem: &mut XboxMemory, n: u16, head: u32, entry: u32) -> GuestResult<u32> {
    let first = mem.read_word(head)?;
    let last = mem.read_word(back(head)?)?;
    if n == 34 && first == head {
        return Ok(0);
    }
    let (prev, next) = match n {
        32 => (head, first),
        33 => (last, head),
        _ => (head, mem.read_word(first)?),
    };
    let old = if n == 33 { last } else { first };
    if n == 34 {
        update(mem, &[(head, next), (back(next)?, head)])?;
    } else {
        update(
            mem,
            &[
                (entry, next),
                (back(entry)?, prev),
                (prev, entry),
                (back(next)?, entry),
            ],
        )?;
    }
    Ok(if old == head { 0 } else { old })
}
fn singly(mem: &mut XboxMemory, n: u16, head: u32, entry: u32) -> GuestResult<u32> {
    let header = pair(mem, head)?;
    let old = header as u32;
    let depth = (header >> 32) as u16;
    let seq = (header >> 48) as u16;
    if old == 0 && n != 58 {
        return Ok(0);
    }
    let (next, count, sequence) = match n {
        56 => (0, 0, seq.wrapping_add(1)),
        57 => (mem.read_word(old)?, depth.wrapping_sub(1), seq),
        _ => (entry, depth.wrapping_add(1), seq.wrapping_add(1)),
    };
    let fields = [
        (entry, old),
        (head, next),
        (back(head)?, u32::from(count) | (u32::from(sequence) << 16)),
    ];
    update(mem, &fields[usize::from(n != 58)..])?;
    Ok(old)
}
pub(super) fn call(n: u16, a: &[u32], mem: &mut XboxMemory) -> GuestResult<u64> {
    let p = a[0];
    let value = a[1];
    match n {
        19..=21 => {
            let old = pair(mem, p)?;
            let new = match n {
                19 => old.wrapping_add(u64::from(value) | (u64::from(a[2]) << 32)),
                20 => old.wrapping_add(u64::from(value)),
                _ => {
                    let exchange = pair(mem, value)?;
                    if old != pair(mem, a[2])? {
                        return Ok(old);
                    }
                    exchange
                }
            };
            mem.copy_to_guest(p, &new.to_le_bytes())?;
            Ok(if n == 20 { 0 } else { old })
        }
        32..=34 => list(mem, n, p, value).map(u64::from),
        51..=55 => {
            let old = mem.read_word(p)?;
            let new = match n {
                51 if old != a[2] => return Ok(u64::from(old)),
                52 => old.wrapping_sub(1),
                53 => old.wrapping_add(1),
                55 => old.wrapping_add(value),
                _ => value,
            };
            mem.write_word(p, new)?;
            Ok(u64::from(if matches!(n, 52 | 53) { new } else { old }))
        }
        56..=58 => singly(mem, n, p, value).map(u64::from),
        _ => Err(Fault::Ordinal(n)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EAX, ECX, EDX, ESP, Effect, KernelState, X86Cpu};
    use vektor_common::RamSize;
    use vektor_mem::KERNEL;
    const HEAD: u32 = KERNEL + 0x1000;
    const A: u32 = HEAD + 32;
    const B: u32 = HEAD + 48;
    #[test]
    fn list_updates_both_directions_and_checks_every_link() {
        let mut m = XboxMemory::new(RamSize::Retail);
        update(&mut m, &[(HEAD, HEAD), (HEAD + 4, HEAD)]).unwrap();
        assert_eq!(list(&mut m, 33, HEAD, A), Ok(0));
        assert_eq!(list(&mut m, 32, HEAD, B), Ok(A));
        assert_eq!(pair(&m, HEAD), Ok((u64::from(A) << 32) | u64::from(B)));
        assert_eq!(m.read_word(A + 4), Ok(B));
        assert_eq!(list(&mut m, 34, HEAD, 0), Ok(B));
        assert_eq!(m.read_word(A + 4), Ok(HEAD));
        m.write_word(A, 0xffff_fffc).unwrap();
        assert!(list(&mut m, 34, HEAD, 0).is_err());
        assert_eq!(m.read_word(HEAD), Ok(A));
        m.write_word(A, HEAD).unwrap();
        assert_eq!(list(&mut m, 34, HEAD, 0), Ok(A));
        assert_eq!(list(&mut m, 34, HEAD, 0), Ok(0));
    }
    #[test]
    fn slist_is_lifo_and_publishes_depth() {
        let mut m = XboxMemory::new(RamSize::Retail);
        assert_eq!(singly(&mut m, 58, HEAD, A), Ok(0));
        assert_eq!(singly(&mut m, 58, HEAD, B), Ok(A));
        assert_eq!(m.read_word(HEAD + 4), Ok(0x20002));
        assert_eq!(singly(&mut m, 57, HEAD, 0), Ok(B));
        assert_eq!(singly(&mut m, 56, HEAD, 0), Ok(A));
        assert_eq!(singly(&mut m, 57, HEAD, 0), Ok(0));
        assert_eq!(m.read_word(HEAD + 4).unwrap() & 65535, 0);
    }
    #[test]
    fn fastcall_compare_exchange_reads_third_argument_and_preserves_carry_out() {
        let mut m = XboxMemory::new(RamSize::Retail);
        let sp = KERNEL + 0x6000;
        let mut k = KernelState::boot(X86Cpu::new(0, sp), 0x10000, 0x20000);
        let mut t = k.scheduler.next(0).unwrap();
        update(
            &mut m,
            &[
                (sp, 123),
                (sp + 4, B),
                (HEAD, u32::MAX),
                (A, 17),
                (A + 4, 9),
                (B + 4, 1),
            ],
        )
        .unwrap();
        assert_eq!(call(20, &[HEAD, 1], &mut m), Ok(0));
        for expected in [0, 9] {
            t.cpu.gpr[ESP] = sp;
            t.cpu.gpr[ECX] = HEAD;
            t.cpu.gpr[EDX] = A;
            assert_eq!(k.dispatch(21, &mut t, &mut m), Ok(Effect::Continue));
            let lo = if expected == 0 { 0 } else { 17 };
            assert_eq!(
                (t.cpu.gpr[EAX], t.cpu.gpr[EDX], t.cpu.gpr[ESP]),
                (lo, expected.max(1), sp + 8)
            );
            assert_eq!(pair(&m, HEAD), Ok(9 << 32 | 17));
        }
    }
}
