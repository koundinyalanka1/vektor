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

#[test]
fn recursive_critical_section_parks_and_transfers_after_restore() {
    let (mut k, mut mem, mut main) = setup();
    k.scheduler.enqueue(main);
    k.prepare_main(&mut mem, None, 0x30000, 0x40000).unwrap();
    main = k.scheduler.next(0).unwrap();
    k.spawn(&mut mem, &[OUT + 64, 0, 0, 0, 0, 0x20000, 0, 0, 0, 0])
        .unwrap();
    let mut worker = k.scheduler.next(0).unwrap();
    let p = OUT;
    let mut op = |n, t: &mut Thread| k.critical(n, t, &mut mem, p).unwrap();
    assert_eq!(op(291, &mut main), 0);
    op(278, &mut main);
    assert_eq!(op(306, &mut main), 1);
    assert_eq!(op(306, &mut worker), 0);
    op(277, &mut worker);
    assert_eq!(worker.wake, u64::MAX);
    assert_eq!(mem.read_word(main.cpu.fs_base + 0x168), Ok(u32::MAX));
    assert_eq!(mem.read_word(p + 16), Ok(2));
    assert_eq!(mem.read_word(p + 20), Ok(2));
    assert_eq!(mem.read_word(p + 24), Ok(main.cpu.fs_base + 0x100));
    k.scheduler.enqueue(worker);
    k.scheduler.enqueue(main);
    let mut k = checkpoint(&k);
    let mut main = k.scheduler.next(0).unwrap();
    k.critical(294, &mut main, &mut mem, p).unwrap();
    assert!(k.scheduler.next(0).is_none());
    k.critical(295, &mut main, &mut mem, p).unwrap();
    assert_eq!(mem.read_word(main.cpu.fs_base + 0x168), Ok(0));
    let mut worker = k.scheduler.next(0).unwrap();
    assert_eq!(mem.read_word(p + 24), Ok(worker.cpu.fs_base + 0x100));
    assert_eq!(mem.read_word(p + 16), Ok(0));
    assert_eq!(mem.read_word(p + 20), Ok(1));
    assert!(k.critical(294, &mut main, &mut mem, p).is_err());
    k.critical(294, &mut worker, &mut mem, p).unwrap();
    assert_eq!(mem.read_word(p + 16), Ok(u32::MAX));
    assert_eq!(mem.read_word(p + 24), Ok(0));
    assert!(k.critical(278, &mut main, &mut mem, BAD).is_err());
    assert_eq!(mem.read_word(main.cpu.fs_base + 0x168), Ok(0));
}
#[test]
fn queued_dpcs_can_be_cancelled_and_requeued_without_duplicate_execution() {
    let (mut k, mut mem, main) = setup();
    k.scheduler.enqueue(main);
    for i in 0..3 {
        let p = OUT + 32 * i;
        assert_eq!(k.dpc(107, &mut mem, &[p, 0x11000, i]), Ok(0));
        assert_eq!(k.dpc(119, &mut mem, &[p, i + 5, i + 6]), Ok(1));
        assert_eq!(k.dpc(119, &mut mem, &[p, 0, 0]), Ok(0));
        assert_eq!(mem.read_word(p + 20), Ok(i + 5));
    }
    let mut k = checkpoint(&k);
    assert_eq!(k.dpc(137, &mut mem, &[OUT + 32]), Ok(1));
    assert_eq!(k.dpc(137, &mut mem, &[OUT + 32]), Ok(0));
    assert_eq!(mem.read_word(OUT + 4), Ok(OUT + 68));
    assert_eq!(mem.read_word(OUT + 72), Ok(OUT + 4));
    assert_eq!(k.dpc(119, &mut mem, &[OUT + 32, 0, 0]), Ok(1));
    assert_eq!(mem.read_word(OUT + 68), Ok(OUT + 36));
    assert_eq!(mem.read_word(OUT + 40), Ok(OUT + 68));
    assert!(k.dpc(107, &mut mem, &[OUT, 0, 0]).is_err());
    assert!(k.dpc(107, &mut mem, &[BAD, 0, 0]).is_err());
}

#[test]
fn user_apc_interrupts_another_threads_alertable_wait_after_restore() {
    let (mut k, mut mem, mut main) = setup();
    k.object_call(189, &[OUT, 0, 1, 0], &mut mem, &mut main)
        .unwrap();
    let h = mem.read_word(OUT).unwrap();
    k.object_call(254, &[OUT + 4, 0, 0x11000, 0, 0], &mut mem, &mut main)
        .unwrap();
    let id = mem.read_word(OUT + 4).unwrap();
    let mut child = k.scheduler.next(0).unwrap();
    assert_eq!(
        k.object_call(233, &[h, 1, 0], &mut mem, &mut child),
        Ok(TIMEOUT)
    );
    k.scheduler.enqueue(child);
    k.scheduler.enqueue(main);
    let mut k = checkpoint(&k);
    let mut main = k.scheduler.next(0).unwrap();
    assert_eq!(
        k.queue_apc(&mut main, &[h, 0x11100, 2, 3, 4]),
        Err(INVALID_HANDLE)
    );
    k.queue_apc(&mut main, &[id, 0x11100, 2, 3, 4]).unwrap();
    let mut child = k.scheduler.next(0).unwrap();
    assert_eq!((child.id, child.cpu.gpr[EAX]), (id, apc::USER_APC));
    let sp = child.cpu.gpr[ESP];
    k.start_apc(&mut child, &mut mem).unwrap();
    assert_eq!(child.cpu.eip, 0x11100);
    assert_eq!(mem.read_word(sp - 4), Ok(4));
    assert!(k.finish_callback(&mut child, &mut mem).is_err());
    child.cpu.gpr[ESP] = sp;
    k.finish_callback(&mut child, &mut mem).unwrap();
    assert_eq!(child.cpu.eip, 0x11000);
    assert_eq!(
        k.object_call(233, &[h, 1, ZERO], &mut mem, &mut child),
        Ok(TIMEOUT)
    );
}
#[test]
fn timed_out_wait_keeps_its_result_and_defers_the_apc() {
    let (mut k, mut mem, mut t) = setup();
    k.object_call(189, &[OUT, 0, 1, 0], &mut mem, &mut t)
        .unwrap();
    let h = mem.read_word(OUT).unwrap();
    mem.copy_to_guest(OUT + 8, &(-1000i64).to_le_bytes())
        .unwrap();
    assert_eq!(
        k.object_call(234, &[h, 1, 1, OUT + 8], &mut mem, &mut t),
        Ok(TIMEOUT)
    );
    k.cycles = t.wake;
    t.cpu.gpr[EAX] = TIMEOUT;
    k.queue_apc(&mut t, &[u32::MAX - 1, 0x11200, 0, 0, 0])
        .unwrap();
    assert_eq!(t.cpu.gpr[EAX], TIMEOUT);
    assert_eq!(
        k.object_call(234, &[h, 0, 1, ZERO], &mut mem, &mut t),
        Ok(TIMEOUT)
    );
    assert_eq!(
        k.object_call(234, &[h, 1, 1, ZERO], &mut mem, &mut t),
        Ok(apc::USER_APC)
    );
}

#[test]
fn guest_events_and_semaphores_are_atomic_across_aliases() {
    let (mut k, mut mem, mut t) = setup();
    mem.map_image(0x4000, 4096, vektor_mem::RW).unwrap();
    let event = 0x4000;
    let sem = OUT + 32;
    let array = OUT + 64;
    k.guest_dispatch(108, &mut t, &mut mem, &[event, 1, 1])
        .unwrap();
    k.guest_dispatch(112, &mut t, &mut mem, &[sem, 0, 2])
        .unwrap();
    assert_eq!(mem.read_word(OUT + 8), Ok(event + 8));
    mem.write_word(array, OUT).unwrap();
    mem.write_word(array + 4, event).unwrap();
    let args = [2, array, 0, 0, 0, 0, ZERO, 0];
    assert_eq!(k.guest_dispatch(158, &mut t, &mut mem, &args), Err(INVALID));
    mem.write_word(array + 4, BAD).unwrap();
    assert_eq!(k.guest_dispatch(158, &mut t, &mut mem, &args), Err(ACCESS));
    mem.write_word(array + 4, sem).unwrap();
    assert_eq!(k.guest_dispatch(158, &mut t, &mut mem, &args), Ok(TIMEOUT));
    assert_eq!(mem.read_word(event + 4), Ok(1));
    assert_eq!(
        k.guest_dispatch(132, &mut t, &mut mem, &[sem, 0, 3, 0]),
        Err(0xc0000047)
    );
    assert_eq!(
        k.guest_dispatch(132, &mut t, &mut mem, &[sem, 0, 2, 0]),
        Ok(0)
    );
    assert_eq!(k.guest_dispatch(158, &mut t, &mut mem, &args), Ok(0));
    assert_eq!(mem.read_word(event + 4), Ok(0));
    let mut any = args;
    any[2] = 1;
    assert_eq!(k.guest_dispatch(158, &mut t, &mut mem, &any), Ok(1));
    assert_eq!(mem.read_word(sem + 4), Ok(0));
    assert_eq!(
        k.guest_dispatch(145, &mut t, &mut mem, &[event, 0, 0]),
        Ok(0)
    );
    assert_eq!(k.guest_dispatch(138, &mut t, &mut mem, &[OUT]), Ok(1));
    for manual in [false, true] {
        k.guest_dispatch(108, &mut t, &mut mem, &[event, u32::from(!manual), 0])
            .unwrap();
        for id in [4, 8] {
            let mut w = t.clone();
            w.id = id;
            assert_eq!(
                k.guest_dispatch(159, &mut w, &mut mem, &[event, 0, 0, 0, 0]),
                Ok(TIMEOUT)
            );
            k.scheduler.enqueue(w);
        }
        assert_eq!(k.guest_dispatch(123, &mut t, &mut mem, &[OUT, 0, 0]), Ok(0));
        assert_eq!(mem.read_word(event + 4), Ok(0));
        assert_eq!(k.scheduler.next(0).unwrap().id, 4);
        assert_eq!(k.scheduler.next(0).is_some(), manual);
        k.scheduler.queue.clear();
    }
}
#[test]
fn guest_mutant_hands_off_to_waiter_on_owner_exit() {
    let (mut k, mut mem, mut t) = setup();
    let mut w = t.clone();
    w.id = 4;
    w.cpu.fs_base = OUT + 4096;
    k.guest_dispatch(110, &mut t, &mut mem, &[OUT, 1]).unwrap();
    let wait = [OUT, 0, 0, 0, 0];
    let release = [OUT, 0, 0, 0];
    assert_eq!(k.guest_dispatch(159, &mut t, &mut mem, &wait), Ok(0));
    assert_eq!(mem.read_word(OUT + 4), Ok(u32::MAX));
    assert_eq!(
        k.guest_dispatch(131, &mut w, &mut mem, &release),
        Err(0xc0000046)
    );
    assert_eq!(
        k.guest_dispatch(131, &mut t, &mut mem, &release),
        Ok(u32::MAX)
    );
    k.scheduler.enqueue(t);
    let mut k = checkpoint(&k);
    let t = k.scheduler.next(0).unwrap();
    assert_eq!(k.guest_dispatch(159, &mut w, &mut mem, &wait), Ok(TIMEOUT));
    k.scheduler.enqueue(w);
    k.abandon_guest_mutants(&t, &mut mem).unwrap();
    let mut w = k.scheduler.next(0).unwrap();
    assert_eq!(w.cpu.gpr[EAX], 0x80);
    assert_eq!(mem.read_word(OUT + 24), Ok(w.cpu.fs_base + 0x100));
    assert_eq!(k.guest_dispatch(131, &mut w, &mut mem, &release), Ok(0));
    assert_eq!(mem.read_word(OUT + 4), Ok(1));
}
#[test]
fn guest_timer_preserves_phase_across_restore_and_cancels_by_address() {
    let (mut k, mut mem, mut t) = setup();
    let ms = CPU_HZ / 1000;
    k.guest_dispatch(113, &mut t, &mut mem, &[OUT, 1]).unwrap();
    let arm = [OUT, (-10000i32) as u32, u32::MAX, 2, 0];
    assert_eq!(k.guest_dispatch(150, &mut t, &mut mem, &arm), Ok(0));
    assert_eq!(k.guest_dispatch(150, &mut t, &mut mem, &arm), Ok(1));
    assert_eq!(mem.read_word(OUT + 16), Ok(10000));
    assert_eq!(
        k.guest_dispatch(159, &mut t, &mut mem, &[OUT, 0, 0, 0, 0]),
        Ok(TIMEOUT)
    );
    k.scheduler.enqueue(t);
    let mut k = checkpoint(&k);
    assert_eq!(k.timer_deadline(), Some(ms));
    k.advance(&mut mem, ms * 8).unwrap();
    assert_eq!(k.timer_deadline(), Some(9 * ms));
    let mut w = k.scheduler.next(k.cycles).unwrap();
    assert_eq!(w.cpu.gpr[EAX], 0);
    assert_eq!(mem.read_word(OUT + 4), Ok(0));
    k.advance(&mut mem, ms).unwrap();
    assert_eq!(mem.read_word(OUT + 4), Ok(1));
    assert_eq!(k.guest_dispatch(97, &mut w, &mut mem, &[OUT]), Ok(1));
    assert_eq!(k.guest_dispatch(97, &mut w, &mut mem, &[OUT]), Ok(0));
    assert_eq!(k.timer_deadline(), None);
    assert_eq!(mem.read_word(OUT + 4), Ok(1));
}

fn control_setup() -> (KernelState, XboxMemory, Thread, u32, u32) {
    let mut mem = XboxMemory::new(RamSize::Retail);
    let mut k = KernelState::boot(X86Cpu::new(0, KERNEL + 0x9000), 0x10000, 0x40000);
    k.prepare_main(&mut mem, None, KERNEL + 0x6000, KERNEL + 0x9000)
        .unwrap();
    let mut main = k.scheduler.next(0).unwrap();
    k.spawn(&mut mem, &[OUT, 0, 0, 0, 0, 0x15000, 0, 0, 0, 0])
        .unwrap();
    let h = mem.read_word(OUT).unwrap();
    assert_eq!(
        k.object_call(246, &[h, SYMLINK_TYPE, OUT], &mut mem, &mut main),
        Err(0xc0000024)
    );
    assert_eq!(
        k.object_call(246, &[h, THREAD_TYPE, BAD], &mut mem, &mut main),
        Err(ACCESS)
    );
    assert!(k.objects.references.is_empty());
    k.object_call(246, &[h, THREAD_TYPE, OUT], &mut mem, &mut main)
        .unwrap();
    let p = mem.read_word(OUT).unwrap();
    assert_eq!(p, k.scheduler.queue[0].cpu.fs_base + 0x100);
    (k, mem, main, h, p)
}

#[test]
fn nested_suspend_survives_checkpoint_and_priority_controls_scheduling() {
    let (mut k, mut mem, mut main, h, p) = control_setup();
    assert_eq!(
        k.object_call(231, &[h, BAD], &mut mem, &mut main),
        Err(ACCESS)
    );
    k.object_call(231, &[h, OUT], &mut mem, &mut main).unwrap();
    assert_eq!(mem.read_word(OUT), Ok(0));
    assert_eq!(k.object_call(152, &[p], &mut mem, &mut main), Ok(1));
    assert_eq!(mem.read_word(p + 0x74).unwrap() >> 8 & 255, 2);
    k.scheduler.enqueue(main);
    let mut k = checkpoint(&k);
    let mut main = k.scheduler.next(0).unwrap();
    assert_eq!(main.id, 1);
    assert_eq!(k.object_call(224, &[h, OUT], &mut mem, &mut main), Ok(0));
    assert_eq!(mem.read_word(OUT), Ok(2));
    assert!(k.scheduler.next(0).is_none());
    assert_eq!(k.object_call(140, &[p], &mut mem, &mut main), Ok(1));
    assert_eq!(k.object_call(140, &[p], &mut mem, &mut main), Ok(0));
    assert_eq!(k.object_call(143, &[p, 3], &mut mem, &mut main), Ok(0));
    assert_eq!(k.object_call(148, &[p, 6], &mut mem, &mut main), Ok(11));
    assert_eq!(k.object_call(124, &[p], &mut mem, &mut main), Ok(3));
    assert_eq!(k.object_call(144, &[p, 1], &mut mem, &mut main), Ok(0));
    assert_eq!(k.object_call(144, &[p, 0], &mut mem, &mut main), Ok(1));
    k.scheduler.enqueue(main);
    let mut main = k.scheduler.next(0).unwrap();
    assert_eq!(main.id, 1);
    assert_eq!(k.object_call(143, &[p, 20], &mut mem, &mut main), Ok(3));
    assert_eq!(mem.read_word(p + 0x30).unwrap() >> 16 & 255, 15);
    k.scheduler.enqueue(main);
    assert_eq!(k.scheduler.next(0).unwrap().id, h);
}

#[test]
fn thread_reference_outlives_close_exit_and_save_without_pinning_the_stack() {
    let (mut k, mut mem, mut main, h, p) = control_setup();
    let (stack, fs) = k.objects.allocations[&h];
    k.object_call(248, &[p, THREAD_TYPE], &mut mem, &mut main)
        .unwrap();
    k.object_call(187, &[h], &mut mem, &mut main).unwrap();
    assert_eq!(
        k.object_call(246, &[h, 0, OUT], &mut mem, &mut main),
        Err(INVALID_HANDLE)
    );
    k.scheduler.enqueue(main);
    let mut worker = k.scheduler.next(0).unwrap();
    assert_eq!(worker.id, h);
    assert_eq!(
        k.dispatch(258, &mut worker, &mut mem),
        Ok(Effect::Terminate)
    );
    assert_eq!(mem.read_word(p + 4), Ok(1));
    assert!(!k.memory.private_at(stack));
    assert!(k.memory.private_at(fs));
    let mut k = checkpoint(&k);
    let mut main = k.scheduler.next(0).unwrap();
    k.object_call(250, &[p], &mut mem, &mut main).unwrap();
    assert!(k.memory.private_at(fs));
    k.object_call(250, &[p], &mut mem, &mut main).unwrap();
    assert!(!k.memory.private_at(fs));
    assert!(k.objects.references.is_empty() && k.objects.retired.is_empty());
    assert_eq!(
        k.object_call(250, &[p], &mut mem, &mut main),
        Err(INVALID_HANDLE)
    );
}

#[test]
fn suspended_current_thread_stops_at_127_without_wrapping() {
    let (mut k, mut mem, mut main, _, _) = control_setup();
    let h = u32::MAX - 1;
    for expected in 0..127 {
        k.object_call(231, &[h, OUT], &mut mem, &mut main).unwrap();
        assert_eq!(mem.read_word(OUT), Ok(expected));
    }
    assert_eq!(
        k.object_call(231, &[h, OUT], &mut mem, &mut main),
        Err(0xc000004a)
    );
    assert_eq!(main.suspend_count, 127);
    k.object_call(224, &[h, OUT], &mut mem, &mut main).unwrap();
    assert_eq!(mem.read_word(OUT), Ok(127));
}
