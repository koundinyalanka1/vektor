//! Exercise the HLE console settings and AV path from a loaded guest.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};

#[test]
fn av_query_aspect_and_blank_control_survive_a_halt() {
    for blank in [false, true] {
        let mut xbe = probe::xbe();
        for (n, ordinal) in [2u32, 29].into_iter().enumerate() {
            let p = 0x1808 + 4 * n;
            xbe[p..p + 4].copy_from_slice(&(ordinal | 0x80000000).to_le_bytes());
        }
        let mut code = Vec::new();
        for (offset, words) in [
            (12, [8u32, 4, 0x11300, 4]),
            (8, [0xfd000000, 6, 0, 0x80005100]),
            (8, [0xfd000000, 9, u32::from(blank), 0]),
        ] {
            for word in words.into_iter().rev() {
                code.push(0x68);
                code.extend(word.to_le_bytes());
            }
            code.extend([0xff, 0x15, offset, 0x18, 1, 0]);
        }
        xbe.copy_within(0x1000..0x1200, 0x1000 + code.len());
        xbe[0x1000..0x1000 + code.len()].copy_from_slice(&code);
        xbe[0x1300..0x1304].copy_from_slice(&0x10000u32.to_le_bytes());
        let mut core = XboxCore::boot(Some(&xbe), RamSize::Retail).unwrap();
        core.run_frame([Pad::default(); 4]).unwrap();
        assert_eq!(core.state(), State::Halted);
        assert!(core.widescreen());
        assert_eq!(&core.ram()[0x5100..0x5104], &0x410101u32.to_le_bytes());
        assert_eq!(core.video().iter().all(|p| *p == 0), blank);
    }
}
