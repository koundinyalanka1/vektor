//! Interrupt aggregation and the NV2A counter clocked from the retail PLL.
//! Accumulate fractional ticks instead of rounding on every CPU slice.
use super::Nv2aState;
use vektor_common::{
    CPU_HZ,
    snapshot::{Decoder, Snapshot, StateError, StateResult},
};

const PERIOD: u64 = 1 << 27;
const MASK: u64 = (1 << 56) - 1;
const NV_CLOCK: u64 = 700_000_000; // 14 times a 16 2/3 MHz crystal, times three

pub(super) struct Master {
    pub engines: u32,
    pub irq_mode: u32,
    pub framebuffer: [u32; 2],
    pub video_intr: u32,
    pub video_enable: u32,
    pub graph_intr: u32,
    pub graph_enable: u32,
    pub timer: Timer,
}
impl Default for Master {
    fn default() -> Self {
        Self {
            engines: u32::MAX,
            irq_mode: 1,
            framebuffer: [3, 0],
            video_intr: 0,
            video_enable: 0,
            graph_intr: 0,
            graph_enable: 0,
            timer: Timer {
                num: 111,
                den: 14,
                time: 0,
                fraction: 0,
                cycles: 0,
                alarm: 0,
                armed: false,
                pending: false,
                enabled: false,
            },
        }
    }
}
impl Snapshot for Master {
    fn encode(&self, out: &mut Vec<u8>) {
        self.engines.encode(out);
        self.irq_mode.encode(out);
        self.framebuffer.encode(out);
        self.video_intr.encode(out);
        self.video_enable.encode(out);
        self.graph_intr.encode(out);
        self.graph_enable.encode(out);
        self.timer.encode(out);
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 30 {
            return Ok(Self::default());
        }
        let state = Self {
            engines: d.read()?,
            irq_mode: d.read()?,
            framebuffer: d.read()?,
            video_intr: d.read()?,
            video_enable: d.read()?,
            graph_intr: d.read()?,
            graph_enable: d.read()?,
            timer: d.read()?,
        };
        if state.irq_mode > 3 {
            return Err(StateError::Corrupt);
        }
        Ok(state)
    }
}
pub(super) struct Timer {
    pub num: u16,
    pub den: u16,
    pub time: u64,
    fraction: u64,
    cycles: u64,
    pub alarm: u32,
    pub armed: bool,
    pub pending: bool,
    pub enabled: bool,
}
vektor_common::state_fields!(
    Timer {
        num,
        den,
        time,
        fraction,
        cycles,
        alarm,
        armed,
        pending,
        enabled
    },
    |t| t.time <= MASK && t.fraction < t.divisor() && t.alarm & 31 == 0
);
impl Timer {
    fn divisor(&self) -> u64 {
        3 * CPU_HZ * (u64::from(self.num) + 1)
    }
    fn rate(&self) -> u64 {
        NV_CLOCK * (u64::from(self.den) + 1)
    }
    fn distance(&self) -> u64 {
        let n = (u64::from(self.alarm >> 5).wrapping_sub(self.time)) & (PERIOD - 1);
        if n == 0 { PERIOD } else { n }
    }
    pub fn ratio(&mut self, num: u16, den: u16) {
        self.num = num;
        self.den = den;
        self.fraction = 0;
    }
}
impl Nv2aState {
    pub fn advance_timer(&mut self, now: u64) {
        let timer = &mut self.master.timer;
        let delta = now.saturating_sub(timer.cycles);
        timer.cycles = now;
        let scaled = u128::from(delta) * u128::from(timer.rate()) + u128::from(timer.fraction);
        let ticks = scaled / u128::from(timer.divisor());
        timer.fraction = (scaled % u128::from(timer.divisor())) as u64;
        if timer.armed && ticks >= u128::from(timer.distance()) {
            timer.pending = true;
            timer.armed = false;
        }
        timer.time = timer.time.wrapping_add(ticks as u64) & MASK;
    }
    pub fn timer_deadline(&self) -> Option<u64> {
        let timer = &self.master.timer;
        if !timer.enabled || !timer.armed {
            return None;
        }
        let clocks =
            u128::from(timer.distance()) * u128::from(timer.divisor()) - u128::from(timer.fraction);
        timer
            .cycles
            .checked_add(clocks.div_ceil(u128::from(timer.rate())) as u64)
    }
    pub(super) fn interrupt_sources(&self) -> u32 {
        let m = &self.master;
        u32::from(self.dma.irq()) << 8
            | u32::from(m.graph_intr & m.graph_enable != 0) << 12
            | u32::from(m.video_intr & m.video_enable != 0) << 16
            | u32::from(m.timer.pending && m.timer.enabled) << 20
            | u32::from(self.intr & self.enable != 0) << 24
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LOW: u32 = 0xfd009400;
    const HIGH: u32 = LOW + 16;
    const ALARM: u32 = LOW + 32;
    const STATUS: u32 = 0xfd009100;
    const ENABLE: u32 = 0xfd009140;
    const PMC: u32 = 0xfd000100;
    #[test]
    fn fractional_ticks_survive_slice_splitting_and_restore() {
        let mut g = Nv2aState::default();
        g.advance_timer(23);
        let mut state = vec![];
        g.encode(&mut state);
        let mut other = Nv2aState::decode(&mut Decoder::new(&state)).unwrap();
        for t in (23..CPU_HZ).step_by(18791) {
            g.advance_timer(t);
        }
        g.advance_timer(CPU_HZ);
        other.advance_timer(CPU_HZ);
        assert_eq!(g.read(LOW), Ok(1_000_000_000));
        assert_eq!(other.read(LOW), g.read(LOW));
        g.write(0xfd009200, 13).unwrap();
        g.write(0xfd009210, 2).unwrap();
        g.advance_timer(2 * CPU_HZ);
        assert_eq!(g.read(LOW), Ok(2_600_000_000));
    }
    #[test]
    fn timer_alarm_crosses_low_word_wrap_and_obeys_both_interrupt_masks() {
        let mut g = Nv2aState::default();
        g.write(LOW, 0xffffffe0).unwrap();
        g.write(HIGH, 9).unwrap();
        g.write(ALARM, 63).unwrap();
        g.write(ENABLE, 1).unwrap();
        assert_eq!(g.timer_deadline(), Some(47));
        g.advance_timer(46);
        assert_eq!(g.read(HIGH), Ok(10));
        assert_eq!(g.read(STATUS), Ok(0));
        g.advance_timer(47);
        assert!(g.irq());
        assert_eq!(g.read(PMC), Ok(1 << 20));
        g.write(PMC + 64, 0).unwrap();
        assert!(!g.irq());
        assert_eq!(g.read(PMC), Ok(1 << 20));
        g.write(ENABLE, 0).unwrap();
        assert_eq!(g.read(PMC), Ok(0));
        assert_eq!(g.read(STATUS), Ok(1));
        g.write(crate::ENABLE, 1).unwrap();
        assert!(!g.vblank(1));
        g.write(PMC + 64, 1).unwrap();
        g.write(ENABLE, 1).unwrap();
        assert_eq!(g.read(PMC), Ok((1 << 24) | (1 << 20)));
        g.write(STATUS, 1).unwrap();
        assert!(g.irq());
        g.write(crate::INTR, 1).unwrap();
        assert!(!g.irq());
        assert_eq!(g.timer_deadline(), None);
    }
}
