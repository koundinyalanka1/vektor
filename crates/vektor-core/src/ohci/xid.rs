//! A full-speed, first generation gamepad. Wire format follows the controller
//! captures at https://xboxdevwiki.net/Xbox_Input_Devices.
const DEVICE: [u8; 18] = [18, 1, 0x10, 1, 0, 0, 0, 64, 0x5e, 4, 2, 2, 0, 1, 0, 0, 0, 1];
const CONFIG: [u8; 32] = [
    9, 2, 32, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 0x58, 0x42, 0, 0, 7, 5, 0x82, 3, 32, 0, 4, 7, 5,
    0x02, 3, 32, 0, 4,
];
const XID: [u8; 16] = [
    16, 0x42, 0, 1, 1, 1, 20, 6, 255, 255, 255, 255, 255, 255, 255, 255,
];

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reply {
    Ack(usize),
    Nak,
    Stall,
}
use Reply::*;

#[derive(Default)]
enum Control {
    #[default]
    Idle,
    Read {
        bytes: [u8; 32],
        length: usize,
        offset: usize,
    },
    Output,
    Address(u8),
    Configure(bool),
    StatusIn,
    StatusOut,
}

#[derive(Default)]
pub(super) struct Gamepad {
    pub address: u8,
    configured: bool,
    control: Control,
    last: Option<[u8; 20]>,
    pub motors: [u16; 2],
}

vektor_common::state_fields!(
    Gamepad {
        address,
        configured,
        control,
        last,
        motors
    },
    |g| g.address <= 127
);
impl vektor_common::snapshot::Snapshot for Control {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Idle => out.push(0),
            Self::Read {
                bytes,
                length,
                offset,
            } => {
                out.push(1);
                bytes.encode(out);
                length.encode(out);
                offset.encode(out);
            }
            Self::Output => out.push(2),
            Self::Address(v) => out.extend([3, *v]),
            Self::Configure(v) => out.extend([4, u8::from(*v)]),
            Self::StatusIn => out.push(5),
            Self::StatusOut => out.push(6),
        }
    }
    fn decode(
        input: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        use vektor_common::snapshot::StateError;
        Ok(match input.read::<u8>()? {
            0 => Self::Idle,
            1 => {
                let bytes = input.read()?;
                let length = input.read()?;
                let offset = input.read()?;
                if offset > length || length > 32 {
                    return Err(StateError::Corrupt);
                }
                Self::Read {
                    bytes,
                    length,
                    offset,
                }
            }
            2 => Self::Output,
            3 => {
                let address = input.read()?;
                if address > 127 {
                    return Err(StateError::Corrupt);
                }
                Self::Address(address)
            }
            4 => Self::Configure(input.read()?),
            5 => Self::StatusIn,
            6 => Self::StatusOut,
            _ => return Err(StateError::Corrupt),
        })
    }
}

impl Gamepad {
    fn setup(&mut self, data: &[u8], input: &[u8; 20]) -> Reply {
        self.control = Control::Idle;
        let &[kind, req, v0, v1, ix0, ix1, n0, n1] = data else {
            return Stall;
        };
        let value = u16::from_le_bytes([v0, v1]);
        let index = u16::from_le_bytes([ix0, ix1]);
        let count = u16::from_le_bytes([n0, n1]) as usize;
        let mut caps = [255; 20];
        caps[..2].copy_from_slice(&[0, 20]);
        caps[3] = 0;
        let config = [u8::from(self.configured)];
        let payload: &[u8] = match (kind, req, value, index) {
            (0x80, 6, 0x100, 0) => &DEVICE,
            (0x80, 6, 0x200, 0) => &CONFIG,
            (0x80, 8, 0, 0) => &config,
            (0x80..=0x82, 0, 0, _) => &[0, 0],
            (0x81, 10, 0, 0) => &[0],
            (0xc1, 6, 0x4200, 0) => &XID,
            (0xc1, 1, 0x0100, 0) => &caps,
            (0xc1, 1, 0x0200, 0) => &[0, 6, 255, 255, 255, 255],
            (0xa1, 1, 0x0100, 0) if count <= 20 => input,
            _ => {
                self.control = match (kind, req, value, index, count) {
                    (0, 5, 0..=127, 0, 0) => Control::Address(v0),
                    (0, 9, 0..=1, 0, 0) => Control::Configure(value == 1),
                    (1, 11, 0, 0, 0) | (2, 1, 0, 2 | 0x82, 0) => Control::StatusIn,
                    (0x21, 9, 0x200, 0, 6) => Control::Output,
                    _ => return Stall,
                };
                return Ack(8);
            }
        };
        let length = payload.len().min(count);
        let mut bytes = [0; 32];
        bytes[..length].copy_from_slice(&payload[..length]);
        self.control = if count == 0 {
            Control::StatusIn
        } else {
            Control::Read {
                bytes,
                length,
                offset: 0,
            }
        };
        Ack(8)
    }
    fn output(&mut self, data: &[u8]) -> Reply {
        let &[0, 6, l0, l1, r0, r1] = data else {
            return Stall;
        };
        self.motors = [u16::from_le_bytes([l0, l1]), u16::from_le_bytes([r0, r1])];
        Ack(6)
    }
    fn control_data(&mut self, pid: u32, data: &mut [u8]) -> Reply {
        let stage = std::mem::take(&mut self.control);
        match (stage, pid, data.len()) {
            (
                Control::Read {
                    bytes,
                    length,
                    offset,
                },
                2,
                _,
            ) => {
                let n = data.len().min(length - offset);
                data[..n].copy_from_slice(&bytes[offset..offset + n]);
                self.control = if offset + n == length {
                    Control::StatusOut
                } else {
                    Control::Read {
                        bytes,
                        length,
                        offset: offset + n,
                    }
                };
                Ack(n)
            }
            (Control::Address(value), 2, 0) => {
                self.address = value;
                Ack(0)
            }
            (Control::Configure(enabled), 2, 0) => {
                self.configured = enabled;
                self.last = None;
                self.motors = [0; 2];
                Ack(0)
            }
            (Control::Output, 1, 6) => {
                let reply = self.output(data);
                if matches!(reply, Ack(_)) {
                    self.control = Control::StatusIn;
                }
                reply
            }
            (Control::StatusIn, 2, 0) | (Control::StatusOut, 1, 0) => Ack(0),
            _ => Stall,
        }
    }
    pub fn transfer(&mut self, ep: u32, pid: u32, data: &mut [u8], input: &[u8; 20]) -> Reply {
        match (ep, pid) {
            (0, 0) => self.setup(data, input),
            (0, _) => self.control_data(pid, data),
            (2, 2) if self.configured => {
                if self.last.as_ref() == Some(input) {
                    return Nak;
                }
                if data.len() < input.len() {
                    return Stall;
                }
                data[..input.len()].copy_from_slice(input);
                self.last = Some(*input);
                Ack(input.len())
            }
            (2, 1) if self.configured => self.output(data),
            _ => Stall,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configuration_status_and_report_lifecycle() {
        let mut pad = Gamepad::default();
        let mut input = [0; 20];
        input[1] = 20;
        let mut data = [0; 32];
        assert_eq!(pad.transfer(2, 2, &mut data, &input), Stall);
        assert_eq!(
            pad.transfer(0, 0, &mut [0, 5, 12, 0, 0, 0, 0, 0], &input),
            Ack(8)
        );
        assert_eq!(pad.address, 0);
        assert_eq!(pad.transfer(0, 2, &mut [], &input), Ack(0));
        assert_eq!(pad.address, 12);
        assert_eq!(
            pad.transfer(0, 0, &mut [0, 9, 1, 0, 0, 0, 0, 0], &input),
            Ack(8)
        );
        assert_eq!(pad.transfer(0, 2, &mut [], &input), Ack(0));
        assert_eq!(pad.transfer(2, 2, &mut data, &input), Ack(20));
        assert_eq!(pad.transfer(2, 2, &mut data, &input), Nak);
        input[5] = 255;
        assert_eq!(pad.transfer(2, 2, &mut data, &input), Ack(20));
        assert_eq!(data[..20], input);
        assert_eq!(pad.transfer(2, 1, &mut [0, 6, 0, 1, 2, 3], &input), Ack(6));
        assert_eq!(pad.motors, [256, 770]);
        assert_eq!(pad.transfer(2, 1, &mut [0, 5, 0, 0, 0, 0], &input), Stall);
        assert_eq!(pad.motors, [256, 770]);
    }
    #[test]
    fn descriptor_fragments_caps_and_control_rumble() {
        let mut pad = Gamepad::default();
        let mut data = [0; 32];
        let mut control = |pid, d: &mut [u8]| pad.transfer(0, pid, d, &[0; 20]);
        assert_eq!(control(0, &mut [0x80, 6, 0, 2, 0, 0, 32, 0]), Ack(8));
        for part in data.chunks_mut(8) {
            assert_eq!(control(2, part), Ack(8));
        }
        assert_eq!(data, CONFIG);
        assert_eq!(control(1, &mut []), Ack(0));
        assert_eq!(control(0, &mut [0xc1, 6, 0, 0x42, 0, 0, 16, 0]), Ack(8));
        assert_eq!(control(2, &mut data), Ack(16));
        assert_eq!(data[..16], XID);
        assert_eq!(control(1, &mut []), Ack(0));
        assert_eq!(control(0, &mut [0xc1, 1, 0, 1, 0, 0, 8, 0]), Ack(8));
        assert_eq!(control(2, &mut data), Ack(8));
        assert_eq!(data[..8], [0, 20, 255, 0, 255, 255, 255, 255]);
        assert_eq!(control(1, &mut []), Ack(0));
        assert_eq!(control(0, &mut [0xa1, 1, 0, 1, 0, 0, 21, 0]), Stall);
        assert_eq!(control(0, &mut [0x21, 9, 0, 2, 0, 0, 6, 0]), Ack(8));
        assert_eq!(control(1, &mut [0, 6, 1, 2, 3, 4]), Ack(6));
        assert_eq!(control(2, &mut []), Ack(0));
        assert_eq!(pad.motors, [513, 1027]);
    }
}
