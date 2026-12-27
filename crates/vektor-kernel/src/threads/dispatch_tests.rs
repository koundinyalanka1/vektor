use super::*;
use vektor_common::{RamSize, snapshot::Decoder};

const OUT: u32 = KERNEL + 0x4000;
const ZERO: u32 = OUT + 100;
const BAD: u32 = 0x5000_0000;

fn setup() -> (KernelState, XboxMemory, Thread) {
    let mut k = KernelState::boot(X86Cpu::default(), 0x10000, 0x40000);
    let main = k.scheduler.next(0).unwrap();
    (k, XboxMemory::new(RamSize::Retail), main)
}
fn checkpoint(k: &KernelState) -> KernelState {
    let mut bytes = vec![];
    k.save(&mut bytes);
    let mut decoder = Decoder::new(&bytes);
    let restored = k.restore(&mut decoder).unwrap();
    decoder.finish().unwrap();
    restored
}

#[test]
fn semaphore_releases_in_fifo_order_and_rejects_bad_outputs() {
    let (mut k, mut mem, mut main) = setup();
    assert_eq!(
        k.object_call(193, &[OUT, 0, 3, 2], &mut mem, &mut main),
        Err(INVALID)
    );
    assert_eq!(
        k.object_call(193, &[OUT, 0, 0, 2], &mut mem, &mut main),
        Ok(0)
    );
    let h = mem.read_word(OUT).unwrap();
    for id in [4, 8, 12] {
        let mut worker = main.clone();
        worker.id = id;
        assert_eq!(
            k.object_call(234, &[h, 0, 0, 0], &mut mem, &mut worker),
            Ok(TIMEOUT)
        );
        k.scheduler.enqueue(worker);
    }
    for (amount, output, status) in [(0, 0, INVALID), (3, 0, 0xc0000047), (1, BAD, ACCESS)] {
        assert_eq!(
            k.object_call(222, &[h, amount, output], &mut mem, &mut main),
            Err(status)
        );
        assert!(k.scheduler.next(0).is_none());
    }
    assert_eq!(k.object_call(222, &[h, 2, OUT], &mut mem, &mut main), Ok(0));
    assert_eq!(mem.read_word(OUT), Ok(0));
    for id in [4, 8] {
        assert_eq!(k.scheduler.next(0).unwrap().id, id);
    }
    assert!(k.scheduler.next(0).is_none());
    assert_eq!(k.object_call(222, &[h, 2, 0], &mut mem, &mut main), Ok(0));
    assert_eq!(k.scheduler.next(0).unwrap().id, 12);
    k.object_call(214, &[h, OUT], &mut mem, &mut main).unwrap();
    assert_eq!((mem.read_word(OUT), mem.read_word(OUT + 4)), (Ok(1), Ok(2)));
}

#[test]
fn mutant_recursion_previous_count_and_abandonment() {
    let (mut k, mut mem, mut main) = setup();
    k.object_call(192, &[OUT, 0, 1], &mut mem, &mut main)
        .unwrap();
    let h = mem.read_word(OUT).unwrap();
    let mut worker = main.clone();
    worker.id = 4;
    assert_eq!(k.object_call(233, &[h, 0, 0], &mut mem, &mut main), Ok(0));
    assert_eq!(
        k.object_call(221, &[h, 0], &mut mem, &mut worker),
        Err(0xc0000046)
    );
    assert_eq!(
        k.object_call(221, &[h, BAD], &mut mem, &mut main),
        Err(ACCESS)
    );
    k.object_call(213, &[h, OUT], &mut mem, &mut main).unwrap();
    assert_eq!(
        (mem.read_word(OUT), mem.read_word(OUT + 4)),
        (Ok(u32::MAX), Ok(1))
    );
    assert_eq!(
        k.object_call(233, &[h, 0, 0], &mut mem, &mut worker),
        Ok(TIMEOUT)
    );
    k.scheduler.enqueue(worker);
    k.object_call(221, &[h, OUT], &mut mem, &mut main).unwrap();
    assert_eq!(mem.read_word(OUT), Ok(u32::MAX));
    assert!(k.scheduler.next(0).is_none());
    k.terminate(main.id);
    let mut owner = k.scheduler.next(0).unwrap();
    assert_eq!(owner.cpu.gpr[EAX], 0x80);
    k.object_call(213, &[h, OUT], &mut mem, &mut owner).unwrap();
    assert_eq!((mem.read_word(OUT), mem.read_word(OUT + 4)), (Ok(0), Ok(1)));
    k.object_call(221, &[h, OUT], &mut mem, &mut owner).unwrap();
    assert_eq!(mem.read_word(OUT), Ok(0));
}

#[test]
fn wait_all_survives_checkpoint_and_consumes_once() {
    let (mut k, mut mem, mut main) = setup();
    k.object_call(193, &[OUT, 0, 1, 2], &mut mem, &mut main)
        .unwrap();
    k.object_call(189, &[OUT + 4, 0, 1, 0], &mut mem, &mut main)
        .unwrap();
    let sem = mem.read_word(OUT).unwrap();
    let event = mem.read_word(OUT + 4).unwrap();
    assert_eq!(
        k.object_call(235, &[2, OUT, 0, 0, 0, 0], &mut mem, &mut main),
        Ok(TIMEOUT)
    );
    k.scheduler.enqueue(main);
    let mut k = checkpoint(&k);
    let mut other = k.scheduler.queue[0].clone();
    other.id = 4;
    other.wait = None;
    assert_eq!(
        k.object_call(187, &[event], &mut mem, &mut other),
        Err(NOT_SUPPORTED)
    );
    k.object_call(214, &[sem, OUT + 8], &mut mem, &mut other)
        .unwrap();
    assert_eq!(mem.read_word(OUT + 8), Ok(1));
    k.object_call(205, &[event, 0], &mut mem, &mut other)
        .unwrap();
    let mut main = k.scheduler.next(0).unwrap();
    assert_eq!(main.cpu.gpr[EAX], 0);
    for h in [event, sem] {
        assert_eq!(
            k.object_call(233, &[h, 0, ZERO], &mut mem, &mut main),
            Ok(TIMEOUT)
        );
    }
    k.object_call(225, &[event, 0], &mut mem, &mut main)
        .unwrap();
    assert_eq!(
        k.object_call(235, &[2, OUT, 1, 0, 0, 0], &mut mem, &mut main),
        Ok(1)
    );
    mem.write_word(OUT, event).unwrap();
    assert_eq!(
        k.object_call(235, &[2, OUT, 0, 0, 0, 0], &mut mem, &mut main),
        Err(INVALID)
    );
}

#[test]
fn signal_and_wait_validates_first_and_does_not_wake_expired_waiter() {
    let (mut k, mut mem, mut t) = setup();
    k.object_call(189, &[OUT, 0, 1, 0], &mut mem, &mut t)
        .unwrap();
    let h = mem.read_word(OUT).unwrap();
    assert_eq!(
        k.object_call(230, &[h, 99, 0, 0, ZERO], &mut mem, &mut t),
        Err(INVALID_HANDLE)
    );
    assert_eq!(
        k.object_call(230, &[h, h, 0, 0, BAD], &mut mem, &mut t),
        Err(ACCESS)
    );
    k.object_call(209, &[h, OUT], &mut mem, &mut t).unwrap();
    assert_eq!(mem.read_word(OUT + 4), Ok(0));
    let mut worker = t.clone();
    worker.id = 4;
    mem.copy_to_guest(OUT, &(-1i64).to_le_bytes()).unwrap();
    worker.cpu.gpr[EAX] = k
        .object_call(233, &[h, 0, OUT], &mut mem, &mut worker)
        .unwrap();
    k.scheduler.enqueue(worker);
    k.advance(&mut mem, 74).unwrap();
    assert_eq!(
        k.object_call(230, &[h, h, 0, 0, ZERO], &mut mem, &mut t),
        Ok(0)
    );
    assert_eq!(k.scheduler.next(74).unwrap().cpu.gpr[EAX], TIMEOUT);
    assert_eq!(
        k.object_call(233, &[h, 0, ZERO], &mut mem, &mut t),
        Ok(TIMEOUT)
    );
}

#[test]
fn periodic_timers_keep_phase_across_restore_and_cancel() {
    let (mut k, mut mem, mut main) = setup();
    k.object_call(194, &[OUT, 0, 1], &mut mem, &mut main)
        .unwrap();
    let h = mem.read_word(OUT).unwrap();
    mem.copy_to_guest(OUT, &(-10_000i64).to_le_bytes()).unwrap();
    k.object_call(229, &[h, OUT, 0, 0, 0, 0, 2, 0], &mut mem, &mut main)
        .unwrap();
    let ms = CPU_HZ / 1000;
    assert_eq!(k.timer_deadline(), Some(ms));
    assert_eq!(
        k.object_call(233, &[h, 0, 0], &mut mem, &mut main),
        Ok(TIMEOUT)
    );
    k.scheduler.enqueue(main);
    let mut k = checkpoint(&k);
    k.advance(&mut mem, ms - 1).unwrap();
    assert!(k.scheduler.next(k.cycles).is_none());
    k.advance(&mut mem, 10).unwrap();
    let mut t = k.scheduler.next(k.cycles).unwrap();
    assert_eq!(t.cpu.gpr[EAX], 0);
    assert_eq!(k.timer_deadline(), Some(ms * 3));
    k.advance(&mut mem, ms * 6).unwrap();
    assert_eq!(k.timer_deadline(), Some(ms * 9));
    k.object_call(216, &[h, OUT], &mut mem, &mut t).unwrap();
    assert_eq!(mem.read_word(OUT + 8), Ok(1));
    mem.write_word(OUT, u32::MAX).unwrap();
    k.object_call(185, &[h, OUT], &mut mem, &mut t).unwrap();
    assert_eq!(mem.read_word(OUT), Ok(0xffff_ff01));
    assert_eq!(k.timer_deadline(), None);
    assert_eq!(k.object_call(233, &[h, 0, ZERO], &mut mem, &mut t), Ok(0));
    assert_eq!(
        k.object_call(233, &[h, 0, ZERO], &mut mem, &mut t),
        Ok(TIMEOUT)
    );
}
