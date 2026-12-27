//! USB0, a four-port OpenHCI 1.0 controller. All guest pointers are physical.
//! https://xboxdevwiki.net/USB documents the root hub and Xbox port order.
mod dma;
mod xid;
use vektor_common::{CPU_HZ, Fault, GuestResult};
use vektor_mem::XboxMemory;
use xid::Gamepad;

const BASE: u32 = 0xfed0_0000;
const FRAME: u64 = CPU_HZ / 1000;
const WDH: u32 = 1 << 1;
const SOF: u32 = 1 << 2;
const UE: u32 = 1 << 4;
const FNO: u32 = 1 << 5;
const RHSC: u32 = 1 << 6;
const IRQ_MASK: u32 = 0xc000_007f;

struct Port {
    status: u32,
    resetting: u8,
    pad: Gamepad,
}
impl Default for Port {
    fn default() -> Self {
        Self {
            status: 0x101,
            resetting: 0,
            pad: Gamepad::default(),
        }
    }
}
impl Port {
    fn enabled(&self) -> bool {
        self.status & 0x17 == 3
    }
    fn command(&mut self, value: u32) {
        self.status &= !(value & 0x1f_0000);
        if self.status & 1 == 0 {
            return;
        }
        if value & 1 != 0 {
            self.status &= !2;
            self.pad.motors = [0; 2];
        }
        if value & 2 != 0 {
            self.status |= 2;
        }
        if value & 4 != 0 && self.enabled() {
            self.status |= 4;
        }
        if value & 8 != 0 && self.status & 4 != 0 {
            self.status = (self.status & !4) | 0x4_0000;
        }
        if value & 16 != 0 {
            self.status = (self.status & !6) | 16;
            self.pad = Gamepad::default();
            self.resetting = 10;
        }
    }
}

pub(super) struct Ohci {
    ports: [Port; 4],
    control: u32,
    command: u32,
    status: u32,
    enabled: u32,
    hcca: u32,
    control_head: u32,
    control_current: u32,
    bulk_head: u32,
    bulk_current: u32,
    done: u32,
    delay: u8,
    interval: u32,
    period_start: u32,
    threshold: u32,
    frame: u16,
    next_frame: u64,
}
vektor_common::state_fields!(
    Port {
        status,
        resetting,
        pad
    },
    |p| p.resetting <= 10
);
vektor_common::state_fields!(
    Ohci {
        ports,
        control,
        command,
        status,
        enabled,
        hcca,
        control_head,
        control_current,
        bulk_head,
        bulk_current,
        done,
        delay,
        interval,
        period_start,
        threshold,
        frame,
        next_frame
    },
    |o| o.delay <= 7
);
impl Ohci {
    pub(super) fn aligned_with(&self, now: u64) -> bool {
        self.next_frame == now / FRAME * FRAME + FRAME
    }
}

impl Default for Ohci {
    fn default() -> Self {
        Self {
            ports: std::array::from_fn(|_| Port::default()),
            control: 0,
            command: 0,
            status: 0,
            enabled: 0,
            hcca: 0,
            control_head: 0,
            control_current: 0,
            bulk_head: 0,
            bulk_current: 0,
            done: 0,
            delay: 7,
            interval: 0x2edf,
            period_start: 0,
            threshold: 0x628,
            frame: 0,
            next_frame: FRAME,
        }
    }
}

impl Ohci {
    pub fn connect(&mut self, front: usize, present: bool) {
        let Some(port) = self.ports.get_mut(front ^ 2) else {
            return;
        };
        if (port.status & 1 != 0) != present {
            let was_enabled = port.status & 2 != 0;
            *port = Port::default();
            port.status = 0x1_0100 | u32::from(present) | (u32::from(was_enabled) << 17);
            self.status |= RHSC;
        }
    }
    pub fn motors(&self) -> [[u16; 2]; 4] {
        std::array::from_fn(|i| self.ports[i ^ 2].pad.motors)
    }
    pub fn irq(&self) -> bool {
        self.enabled >> 31 != 0 && self.status & self.enabled & 0x7fff_ffff != 0
    }
    fn running(&self) -> bool {
        self.control & 0xc0 == 0x80
    }
    pub fn deadline(&self) -> Option<u64> {
        self.running().then_some(self.next_frame)
    }
    pub fn read(&self, va: u32) -> GuestResult<u32> {
        Ok(match va.wrapping_sub(BASE) {
            0x00 => 0x10,
            0x04 => self.control,
            0x08 => self.command,
            0x0c => self.status,
            0x10 | 0x14 => self.enabled,
            0x18 => self.hcca,
            0x1c => 0, // Lists are walked synchronously at a USB frame edge.
            0x20 => self.control_head,
            0x24 => self.control_current,
            0x28 => self.bulk_head,
            0x2c => self.bulk_current,
            0x30 => self.done,
            0x34 => self.interval,
            0x38 => self.interval & 0x8000_3fff,
            0x3c => self.frame.into(),
            0x40 => self.period_start,
            0x44 => self.threshold,
            0x48 => 0x0100_1204,
            0x4c | 0x50 => 0,
            off @ 0x54..=0x60 if off % 4 == 0 => self.ports[((off - 0x54) / 4) as usize].status,
            _ => return Err(Fault::Mmio(va)),
        })
    }
    pub fn write(&mut self, va: u32, value: u32) -> GuestResult<()> {
        match va.wrapping_sub(BASE) {
            0x04 => self.control = value & 0x7ff,
            0x08 if value & 1 != 0 => {
                let ports = std::mem::take(&mut self.ports);
                *self = Self {
                    ports,
                    control: 0xc0,
                    next_frame: self.next_frame,
                    ..Self::default()
                };
            }
            0x08 => self.command |= value & 6,
            0x0c => self.status &= !(value & IRQ_MASK),
            0x10 => self.enabled |= value & IRQ_MASK,
            0x14 => self.enabled &= !(value & IRQ_MASK),
            0x18 => self.hcca = value & !255,
            0x20 => self.control_head = value & !15,
            0x24 => self.control_current = value & !15,
            0x28 => self.bulk_head = value & !15,
            0x2c => self.bulk_current = value & !15,
            0x34 => self.interval = value,
            0x40 => self.period_start = value & 0x3fff,
            0x44 => self.threshold = value & 0xfff,
            0x48 | 0x4c | 0x50 => (), // fixed powered root hub
            off @ 0x54..=0x60 if off % 4 == 0 => {
                let port = &mut self.ports[((off - 0x54) / 4) as usize];
                port.command(value);
                if port.status & 0x1f_0000 != 0 {
                    self.status |= RHSC;
                }
            }
            _ => return Err(Fault::Mmio(va)),
        }
        Ok(())
    }
    pub fn advance(&mut self, now: u64, memory: &mut XboxMemory, reports: &[[u8; 20]; 4]) {
        while self.next_frame <= now {
            self.next_frame += FRAME;
            if !self.running() {
                continue;
            }
            self.frame = self.frame.wrapping_add(1);
            self.status |= SOF;
            if self.frame & 0x7fff == 0 {
                self.status |= FNO;
            }
            for port in &mut self.ports {
                if port.resetting > 0 {
                    port.resetting -= 1;
                    if port.resetting == 0 {
                        port.status = (port.status & !16) | 0x10_0002;
                        self.status |= RHSC;
                    }
                }
            }
            if self.hcca != 0 && self.service(memory, reports).is_err() {
                // A malformed guest schedule suspends the controller, not the CPU.
                self.status |= UE;
                self.control |= 0xc0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vektor_common::RamSize;

    fn controller() -> Ohci {
        let mut usb = Ohci::default();
        usb.write(BASE + 0x18, 0x1000).unwrap();
        usb.write(BASE + 0x04, 0x94).unwrap();
        usb.write(BASE + 0x10, 0x8000_0012).unwrap();
        usb
    }
    fn put(mem: &mut XboxMemory, pa: u32, words: &[u32]) {
        for (i, v) in words.iter().enumerate() {
            mem.write_phys(pa + 4 * i as u32, &v.to_le_bytes()).unwrap();
        }
    }
    #[test]
    fn bad_dma_addresses_and_cycles_suspend_controller() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        for (hcca, head, link, buffer) in [
            (0xffff_ff00, 0, 0, 0),
            (0x1000, 0xffff_fff0, 0, 0),
            (0x1000, 0x2000, 0x2000, 0),
            (0x1000, 0x2000, 0, 0xffff_fff0),
        ] {
            let mut usb = controller();
            usb.write(BASE + 0x18, hcca).unwrap();
            put(&mut mem, 0x1004, &[head]);
            put(
                &mut mem,
                0x2000,
                &[
                    0x0040_0000,
                    0x3020,
                    if buffer == 0 { 0x3020 } else { 0x3010 },
                    link,
                ],
            );
            put(&mut mem, 0x3010, &[0xf000_0000, buffer, 0x3020, buffer + 7]);
            usb.advance(FRAME, &mut mem, &[[0; 20]; 4]);
            assert!(usb.irq());
            assert_eq!(usb.status & UE, UE);
            assert!(!usb.running());
            usb.write(BASE + 0x0c, UE).unwrap();
            assert!(!usb.irq());
            usb.write(BASE + 0x08, 1).unwrap();
            assert_eq!(usb.hcca, 0);
        }
    }
    #[test]
    fn stalled_control_td_delays_done_irq_and_preserves_buffer() {
        let mut mem = XboxMemory::new(RamSize::Retail);
        let mut usb = controller();
        usb.write(BASE + 0x54, 2).unwrap();
        usb.write(BASE + 0x20, 0x2000).unwrap();
        usb.write(BASE + 8, 2).unwrap();
        put(&mut mem, 0x2000, &[0x0040_0000, 0x3020, 0x3010, 0]);
        put(&mut mem, 0x3010, &[0xf040_0000, 0x3400, 0x3020, 0x3407]);
        put(&mut mem, 0x3400, &[0xffff, 0]);
        usb.advance(FRAME * 2, &mut mem, &[[0; 20]; 4]);
        assert_eq!(mem.ram()[0x3013] >> 4, 4);
        assert_eq!(mem.ram()[0x2008] & 1, 1);
        assert_eq!(mem.ram()[0x3400..0x3402], [255, 255]);
        assert!(!usb.irq());
        usb.advance(FRAME * 3, &mut mem, &[[0; 20]; 4]);
        assert!(usb.irq());
        assert_eq!(mem.ram()[0x1084..0x1088], 0x3010u32.to_le_bytes());
        usb.write(BASE + 0x14, WDH).unwrap();
        assert!(!usb.irq());
        assert_ne!(usb.read(BASE + 0x0c).unwrap() & WDH, 0);
        usb.write(BASE + 0x0c, WDH).unwrap();
        assert_eq!(usb.read(BASE + 0x0c).unwrap() & WDH, 0);
    }
    #[test]
    fn port_changes_follow_front_panel_wiring() {
        let mut usb = controller();
        assert_eq!(usb.read(BASE + 0x48), Ok(0x0100_1204));
        for (port, offset) in [0x5c, 0x60, 0x54, 0x58].into_iter().enumerate() {
            usb.connect(port, false);
            assert_eq!(usb.read(BASE + offset), Ok(0x1_0100));
            usb.write(BASE + offset, 1 << 16).unwrap();
            usb.connect(port, true);
            assert_eq!(usb.read(BASE + offset), Ok(0x1_0101));
        }
    }
}
