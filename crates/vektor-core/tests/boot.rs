use std::io::Cursor;
use vektor_common::{CPU_HZ, Fault, HEIGHT, Pad, RamSize, WIDTH};
use vektor_core::{State, XboxCore, probe};
use vektor_loader::{Build, Xbe, from_disc};

#[test]
fn load_both_builds_and_reject_broken_pointers() {
    let mut data = probe::xbe();
    let image = Xbe::parse(&data).unwrap();
    assert_eq!(image.build, Build::Retail);
    assert_eq!(image.certificate.unwrap().name, "Vektor probe");
    for n in [0, 3, 0x10c, 0x170, 0x1000, 0x1fff] {
        assert!(Xbe::parse(&data[..n]).is_err())
    }
    data[0x128..0x12c].copy_from_slice(&(0x11000u32 ^ 0x94859d4b).to_le_bytes());
    data[0x158..0x15c].copy_from_slice(&(0x11800u32 ^ 0xefb1f152).to_le_bytes());
    assert_eq!(Xbe::parse(&data).unwrap().build, Build::Debug);
    for at in [
        0x104, 0x108, 0x10c, 0x118, 0x11c, 0x120, 0x128, 0x12c, 0x158, 0x404, 0x408, 0x40c, 0x410,
    ] {
        let mut bad = data.clone();
        bad[at..at + 4].fill(255);
        assert!(Xbe::parse(&bad).is_err(), "field {at:x}");
    }
}
#[test]
fn bounded_directory_walk() {
    let mut disc = probe::xiso();
    assert_eq!(from_disc(&mut Cursor::new(&disc)).unwrap(), probe::xbe());
    let root = 34 * 2048;
    disc[root + 14] = b'X';
    disc[root] = 8;
    disc[root + 32] = 8;
    assert!(from_disc(&mut Cursor::new(&disc)).is_err());
    disc[32 * 2048 + 2028] = 0;
    assert!(from_disc(&mut Cursor::new(&disc)).is_err());
}
#[test]
fn xiso_to_guest_to_pcrtc() {
    let bytes = from_disc(&mut Cursor::new(probe::xiso())).unwrap();
    let mut core = XboxCore::boot(Some(&bytes), RamSize::Retail).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Halted);
    assert!(core.decodes() < 100);
    for (row, color) in core.video().chunks_exact(WIDTH * HEIGHT / 8).zip([
        0x0b1120, 0x182f54, 0x215b85, 0x208f9e, 0x37cba6, 0x93edc7, 0xffbd67, 0xf46d53,
    ]) {
        assert!(row.iter().all(|&v| v == color));
    }
    assert_eq!(core.cycles(), CPU_HZ / 60);
    assert_eq!(core.audio(), [0; 1600]);
}
#[test]
fn fault_is_sticky() {
    let mut file = probe::xbe();
    file[0x1000..0x1002].copy_from_slice(&[0x0f, 0x0b]);
    let mut core = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    for _ in 0..2 {
        assert_eq!(
            core.run_frame([Pad::default(); 4]),
            Err(Fault::Instruction {
                eip: 0x11000,
                opcode: 0x0f
            })
        );
    }
}

#[test]
fn mixed_numeric_guest_writes_scanout_through_the_kernel_alias() {
    let mut file = probe::xbe();
    // Keep the probe's AvSetDisplayMode call and EDI setup. Compute four
    // pixels in the guest using the same memory as the display controller.
    let entry = 0x1000 + 6 * 5 + 6 + 5;
    let code = [
        0xd9, 0xe8, // FLD1
        0xd9, 0xc0, // FLD st(0)
        0xde, 0xc1, // FADDP
        0xd9, 0x1f, // FSTP dword [edi]
        0xf3, 0x0f, 0x10, 0x07, // MOVSS xmm0,[edi]
        0x0f, 0xc6, 0xc0, 0, // SHUFPS broadcast
        0x0f, 0x59, 0xc0, // MULPS
        0x0f, 0x2c, 0xc0, // CVTTPS2PI mm0,xmm0
        0x0f, 0xfe, 0xc0, // PADDD mm0,mm0
        0x0f, 0x7f, 0x07, // MOVQ [edi],mm0
        0x0f, 0xef, 0xc0, // PXOR mm0,mm0
        0x0f, 0x7f, 0x47, 8, // MOVQ [edi+8],mm0
        0x0f, 0x77, // EMMS
        0xd9, 0xe8, 0xdb, 0x5f, 12, // FLD1 and FISTP
        0x6a, 0, 0xff, 0x15, 4, 0x18, 1, 0, // HalReturnToFirmware
    ];
    file[entry..entry + code.len()].copy_from_slice(&code);
    let mut core = XboxCore::boot(Some(&file), RamSize::Retail).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Halted);
    assert_eq!(&core.video()[..4], &[8, 8, 0, 1]);
}

#[test]
fn guest_mcpx_adpcm_loop_cursor_pause_and_restore() {
    let mut core = XboxCore::boot(Some(&probe::voice_xbe()), RamSize::Retail).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(&core.audio()[..6], &[1024, -2048, 1024, -2049, 1025, -2049]);
    assert_eq!(&core.audio()[256..258], &[-4096, 8192]);
    assert_eq!(&core.audio()[512..514], &[1024, -2048]);
    assert_eq!(core.ram()[0x11458], 16);
    let state = core.save_state().unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(core.state(), State::Halted);
    assert_eq!(core.ram()[0x230000], 16);
    assert_eq!(core.ram()[0x11456] & 4, 4);
    let second = core.audio().to_vec();
    assert!(second[..512].iter().all(|x| *x != 0));
    assert!(second[512..].iter().all(|x| *x == 0));
    core.load_state(&state).unwrap();
    core.run_frame([Pad::default(); 4]).unwrap();
    assert_eq!(second, core.audio());
}

#[test]
fn guest_uploaded_dsp_program_halves_front_bins_and_resumes() {
    use vektor_common::snapshot::StateError;
    let xbe = probe::dsp_xbe();
    let mut reference = XboxCore::boot(Some(&xbe), RamSize::Retail).unwrap();
    let mut dsp = XboxCore::boot(Some(&xbe), RamSize::Retail).unwrap();
    dsp.set_dsp(true);
    for i in 0..2 {
        let state = dsp.save_state().unwrap();
        assert_eq!(reference.load_state(&state), Err(StateError::Dsp));
        reference.run_frame([Pad::default(); 4]).unwrap();
        dsp.run_frame([Pad::default(); 4]).unwrap();
        let expected: Vec<_> = reference.audio().iter().map(|s| s >> 1).collect();
        assert_eq!(dsp.audio(), expected, "frame {i}");
        dsp.load_state(&state).unwrap();
        dsp.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(dsp.audio(), expected);
    }
    assert_eq!(dsp.state(), State::Halted);
}

#[test]
fn gp_scratch_to_ep_fifo_matches_each_half_volume_sample_and_replays() {
    let mut reference = XboxCore::boot(Some(&probe::dsp_xbe()), RamSize::Retail).unwrap();
    let mut dma = XboxCore::boot(Some(&probe::dma_audio_xbe()), RamSize::Retail).unwrap();
    reference.set_dsp(true);
    dma.set_dsp(true);
    for i in 0..2 {
        reference.run_frame([Pad::default(); 4]).unwrap();
        let checkpoint = dma.save_state().unwrap();
        for replay in [false, true] {
            if replay {
                dma.load_state(&checkpoint).unwrap();
            }
            dma.run_frame([Pad::default(); 4]).unwrap();
            assert_eq!(dma.audio(), reference.audio());
            let pos = 0x260000 + 3200 * i;
            let bytes: Vec<_> = dma.audio().iter().flat_map(|v| v.to_le_bytes()).collect();
            assert_eq!(&dma.ram()[pos..pos + 3200], bytes);
            assert_eq!(dma.aci_irq(), i == 1);
        }
    }
    assert_eq!(dma.state(), State::Halted);
}

#[test]
fn disc_and_mounted_folder_listings_preserve_names_and_reject_ambiguity() {
    use std::fs;
    use vektor_loader::Media;
    let root = std::env::temp_dir().join(format!("vektor-disc-list-{}", std::process::id()));
    fs::create_dir_all(root.join("Art")).unwrap();
    let image = root.join("guest.xiso");
    let mut disc = probe::xiso();
    let table = 34 * 2048;
    disc[table] = 8;
    disc[table + 32 + 12] = 0x10;
    disc[table + 32 + 13] = 3;
    disc[table + 32 + 14..table + 32 + 17].copy_from_slice(b"Art");
    fs::write(&image, &disc).unwrap();
    let (xbe, mut media) = Media::load(&image).unwrap();
    let entries = media.list(&[]).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "Art");
    assert!(entries[0].directory);
    assert!(media.list(&["art"]).unwrap().is_empty());
    assert!(media.open(&["Art"]).is_err());
    assert_eq!(entries[1].name, "DeFaUlT.XbE");
    assert_eq!(entries[1].size, xbe.len() as u64);
    assert!(media.list(&["default.xbe"]).is_err());
    drop(media);
    fs::remove_file(image).unwrap();
    fs::write(root.join("DeFaUlT.XbE"), &xbe).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&root, root.join("recursive")).unwrap();
    let (_, mut folder) = Media::load(&root).unwrap();
    assert_eq!(entries, folder.list(&[]).unwrap());
    assert!(folder.list(&[".."]).is_err());
    assert!(folder.list(&["recursive"]).is_err());
    assert!(folder.list(&["ART"]).unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
    disc[table + 32 + 12] = 0;
    disc[table + 32 + 13] = 11;
    disc[table + 32 + 14..table + 32 + 25].copy_from_slice(b"default.xbe");
    assert!(from_disc(&mut Cursor::new(&disc)).is_err());
    disc[table + 32 + 14] = b'x';
    disc[table + 32 + 4..table + 32 + 8].fill(255);
    assert!(from_disc(&mut Cursor::new(&disc)).is_err());
}
