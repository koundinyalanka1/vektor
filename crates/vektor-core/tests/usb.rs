//! An actual IA-32 guest controls the root hub and builds the USB schedule.
//! The host only supplies controller samples and inspects the completed DMA.
#![forbid(unsafe_code)]
use vektor_common::{Pad, RamSize};
use vektor_core::{State, XboxCore, probe};
const USB: u32 = 0xfed0_0000;
const HCCA: u32 = 0x11400;

fn words(xbe: &mut [u8], pa: u32, data: &[u32]) {
    let start = (pa - 0x10000) as usize;
    for (v, slot) in data.iter().zip(xbe[start..].chunks_exact_mut(4)) {
        slot.copy_from_slice(&v.to_le_bytes());
    }
}
fn store(code: &mut Vec<u8>, reg: u32, value: u32) {
    code.extend([0xc7, 5]); // MOV dword ptr [abs],imm32
    code.extend((USB + reg).to_le_bytes());
    code.extend(value.to_le_bytes());
}
fn usb_guest() -> Vec<u8> {
    let mut xbe = probe::xbe();
    let mut code = Vec::new();
    store(&mut code, 0x18, HCCA);
    store(&mut code, 0x04, 0x80);
    store(&mut code, 0x5c, 16); // front port one is OHCI port three
    code.push(0xa1);
    code.extend((USB + 0x5c).to_le_bytes());
    code.extend([0xa9, 2, 0, 0, 0, 0x74, 0xf4]); // TEST EAX,2 / JZ -12
    store(&mut code, 0x5c, 1 << 20);
    store(&mut code, 0x0c, u32::MAX);
    store(&mut code, 0x10, 0x8000_0002);
    store(&mut code, 0x20, 0x11500);
    store(&mut code, 0x08, 2);
    store(&mut code, 0x04, 0x94); // operational, control and periodic
    // Sleep through the remaining frame and the next one.
    code.extend([
        0x68, 0x30, 0x17, 1, 0, 0x6a, 0, 0x6a, 0, 0xff, 0x15, 8, 0x18, 1, 0, 0xeb, 0xef,
    ]);
    xbe[0x1000..0x1000 + code.len()].copy_from_slice(&code);
    words(&mut xbe, 0x11808, &[0x8000_0063, 0x8000_0142, 0]);
    words(&mut xbe, HCCA, &[0x11520; 32]);
    // Set address at 0, configure at 5. The dummy tail TD isn't consumed.
    words(&mut xbe, 0x11500, &[64 << 16, 0x11620, 0x11600, 0x11510]);
    words(&mut xbe, 0x11510, &[(64 << 16) | 5, 0x11650, 0x11630, 0]);
    words(&mut xbe, 0x11600, &[0xf000_0000, 0x11700, 0x11610, 0x11707]);
    words(&mut xbe, 0x11610, &[0xf010_0000, 0, 0x11620, 0]);
    words(&mut xbe, 0x11630, &[0xf000_0000, 0x11708, 0x11640, 0x1170f]);
    words(&mut xbe, 0x11640, &[0xf010_0000, 0, 0x11650, 0]);
    words(&mut xbe, 0x11700, &[0x0005_0500, 0, 0x0001_0900, 0]);
    words(&mut xbe, 0x11730, &[(-1_000_000i32) as u32, u32::MAX]);
    // IN crosses a page boundary into a lower physical page, second IN
    // re-arms until a controller change. OUT provides two motor strengths.
    words(&mut xbe, 0x11520, &[0x0020_1105, 0x11680, 0x11660, 0x11530]);
    words(&mut xbe, 0x11530, &[0x0020_0905, 0x116a0, 0x11690, 0]);
    words(&mut xbe, 0x11660, &[0xf000_0000, 0x20ff8, 0x11670, 0x1f00b]);
    words(&mut xbe, 0x11670, &[0xf004_0000, 0x21000, 0x11680, 0x2101f]);
    words(&mut xbe, 0x11690, &[0xf000_0000, 0x11720, 0x116a0, 0x11725]);
    words(&mut xbe, 0x11720, &[0x4567_0600, 0x1234]);
    xbe
}

#[test]
fn guest_configures_xid_reads_split_report_and_sends_rumble() {
    let mut core = XboxCore::boot(Some(&usb_guest()), RamSize::Retail).unwrap();
    let mut pads = [Pad::default(); 4];
    pads[0] = Pad {
        buttons: 0x0118,
        axes: [123, -456, -789, 32767],
        triggers: [15, 223],
    };
    core.run_frame(pads).unwrap();
    let read = |core: &XboxCore, index: usize| {
        u32::from_le_bytes(core.ram()[index..index + 4].try_into().unwrap())
    };
    assert_eq!(core.state(), State::Running);
    assert_eq!(read(&core, 0x1180c), 0x8000_0810); // XboxHardwareInfo
    assert_eq!(read(&core, 0x11480), 16);
    assert_eq!(read(&core, 0x11484), 0x11690);
    assert_eq!(read(&core, 0x11698), 0x11660);
    assert!(core.usb_irq());
    assert_eq!(core.rumble(), [[0x4567, 0x1234], [0; 2], [0; 2], [0; 2]]);
    assert_eq!(&core.ram()[0x20ff8..0x21000], &pads[0].xid()[..8]);
    assert_eq!(&core.ram()[0x1f000..0x1f00c], &pads[0].xid()[8..]);
    assert_eq!(read(&core, 0x11670) >> 28, 15); // unchanged input NAK
    pads[0].buttons = 0x200;
    core.run_frame(pads).unwrap();
    assert_eq!(read(&core, 0x11480), 33);
    assert_eq!(read(&core, 0x11670) >> 28, 0);
    assert_eq!(read(&core, 0x11674), 0x21014); // residual for a short transfer
    assert_eq!(core.ram()[0x21000..0x21014], pads[0].xid());
    core.connect_controller(0, false);
    assert_eq!(core.rumble(), [[0; 2]; 4]);
    core.run_frame(pads).unwrap();
    assert_eq!(read(&core, 0x11480), 50);
}
