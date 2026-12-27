//! Proleptic Gregorian calendar for NT 100-ns timestamps. No host time zone.
use vektor_common::GuestResult;
use vektor_mem::XboxMemory;

const DAY: u64 = 86400000;
fn year_start(year: u64) -> u64 {
    let y = year - 1601;
    y * 365 + y / 4 - y / 100 + y / 400
}
fn months(year: u64) -> [u64; 12] {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    [
        31,
        28 + u64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}
fn timestamp([y, m, d, h, min, s, ms, _]: [u16; 8]) -> Option<u64> {
    let y = u64::from(y);
    let month = usize::from(m.checked_sub(1)?);
    if !(1601..=32767).contains(&y)
        || d == 0
        || u64::from(d) > *months(y).get(month)?
        || h >= 24
        || min >= 60
        || s >= 60
        || ms >= 1000
    {
        return None;
    }
    let days = year_start(y) + months(y)[..month].iter().sum::<u64>() + u64::from(d) - 1;
    let time = ((u64::from(h) * 60 + u64::from(min)) * 60 + u64::from(s)) * 1000 + u64::from(ms);
    let ticks = (days * DAY + time).checked_mul(10000)?;
    (ticks <= i64::MAX as u64).then_some(ticks)
}
fn fields(ticks: u64) -> [u16; 8] {
    let ms = ticks / 10000;
    let days = ms / DAY;
    let (mut y, mut end) = (1601, 32768);
    while end - y > 1 {
        let mid = (y + end) / 2;
        if year_start(mid) > days {
            end = mid
        } else {
            y = mid
        }
    }
    let mut day = days - year_start(y);
    let mut month = 1;
    for len in months(y) {
        if day < len {
            break;
        }
        day -= len;
        month += 1;
    }
    [
        y,
        month,
        day + 1,
        ms / 3600000 % 24,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000,
        (days + 1) % 7,
    ]
    .map(|v| v as u16)
}
pub(super) fn call(n: u16, p: u32, q: u32, mem: &mut XboxMemory) -> GuestResult<u32> {
    if n == 304 {
        let mut b = [0; 16];
        mem.copy_from_guest(p, &mut b)?;
        let Some(time) = timestamp(std::array::from_fn(|i| {
            u16::from_le_bytes([b[2 * i], b[2 * i + 1]])
        })) else {
            return Ok(0);
        };
        mem.copy_to_guest(q, &time.to_le_bytes())?;
        Ok(1)
    } else {
        let mut b = [0; 8];
        mem.copy_from_guest(p, &mut b)?;
        let time = i64::from_le_bytes(b);
        if time < 0 {
            return Err(vektor_common::Fault::Unsupported("negative NT timestamp"));
        }
        mem.copy_to_guest(q, fields(time as u64).map(u16::to_le_bytes).as_flattened())?;
        Ok(0)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nt_epoch_centuries_weekdays_and_millis() {
        assert_eq!(fields(0), [1601, 1, 1, 0, 0, 0, 0, 1]);
        assert_eq!(fields(116444736000000000), [1970, 1, 1, 0, 0, 0, 0, 4]);
        assert_eq!(fields(crate::BOOT_TIME), [2001, 11, 15, 0, 0, 0, 0, 4]);
        assert!(timestamp([1900, 2, 29, 0, 0, 0, 0, 0]).is_none());
        assert!(timestamp([2000, 2, 29, 0, 0, 0, 0, 0]).is_some());
        assert!(timestamp([2000, 1, 1, 0, 0, 0, 1000, 0]).is_none());
        assert_eq!(
            timestamp(fields(i64::MAX as u64)),
            Some(9223372036854770000)
        );
        for day in 0..146097 {
            let ticks = ((day + 1) * DAY - 1) * 10000;
            assert_eq!(timestamp(fields(ticks)), Some(ticks));
        }
    }
}
