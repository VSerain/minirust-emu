//! Real-time clock on I2C1, address 0x51 (0xA2 with the R/W bit): a PCF8563-style chip, as
//! the stock firmware reads it (9 bytes from register 2). Time registers are BCD: seconds
//! (bit 7: clock integrity lost), minutes, hours, day, weekday (0 = Sunday), month (bit 7:
//! century), year in the century.

/// 8-bit bus address, R/W bit clear.
pub const ADDRESS: u8 = 0xA2;
const REGISTERS: usize = 16;
const FIRST_TIME_REG: usize = 2;
const TIME_REGS: usize = 7;
const SECONDS_PER_DAY: i64 = 86_400;
/// 1 January 2000 was a Saturday.
const FIRST_WEEKDAY: i64 = 6;
/// Seconds from 2000-01-01 to the default start, 2026-01-01 12:00, the firmware's own default.
pub const DEFAULT_SECONDS: i64 = 820_584_000;

pub struct Rtc {
    regs: [u8; REGISTERS],
    /// Time, in seconds since 2000-01-01, at emulated second `at`.
    base: i64,
    at: f64,
    pointer: usize,
}

fn bcd(v: i64) -> u8 {
    (v / 10 * 16 + v % 10) as u8
}

fn from_bcd(v: u8) -> i64 {
    (v >> 4) as i64 * 10 + (v & 0xF) as i64
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn days_in_year(year: i64) -> i64 {
    if is_leap(year) {
        366
    } else {
        365
    }
}

/// (year, month, day, hour, minute, second) to seconds since 2000-01-01.
pub fn to_seconds(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    let days: i64 = (2000..year).map(days_in_year).sum::<i64>() + (1..month).map(|m| days_in_month(year, m)).sum::<i64>() + day - 1;
    days * SECONDS_PER_DAY + hour * 3600 + minute * 60 + second
}

impl Rtc {
    pub fn new() -> Rtc {
        Rtc { regs: [0; REGISTERS], base: DEFAULT_SECONDS, at: 0.0, pointer: 0 }
    }

    /// Set the time, in seconds since 2000-01-01, as of emulated second `now`.
    pub fn set(&mut self, seconds: i64, now: f64) {
        self.base = seconds;
        self.at = now;
    }

    pub fn seconds(&self, now: f64) -> i64 {
        self.base + (now - self.at).max(0.0) as i64
    }

    fn time_regs(&self, now: f64) -> [u8; TIME_REGS] {
        let seconds = self.seconds(now);
        let rest = seconds % SECONDS_PER_DAY;
        let mut days = seconds / SECONDS_PER_DAY;
        let weekday = (days + FIRST_WEEKDAY) % 7;
        let mut year = 2000;
        while days >= days_in_year(year) {
            days -= days_in_year(year);
            year += 1;
        }
        let mut month = 1;
        while days >= days_in_month(year, month) {
            days -= days_in_month(year, month);
            month += 1;
        }
        let century = if year >= 2100 { 0x80 } else { 0 };
        [bcd(rest % 60), bcd(rest / 60 % 60), bcd(rest / 3600), bcd(days + 1), weekday as u8, bcd(month) | century, bcd(year % 100)]
    }

    fn set_time_regs(&mut self, r: [u8; TIME_REGS], now: f64) {
        let year = 2000 + from_bcd(r[6]) + if r[5] & 0x80 != 0 { 100 } else { 0 };
        let month = from_bcd(r[5] & 0x1F).clamp(1, 12);
        let day = from_bcd(r[3] & 0x3F).clamp(1, days_in_month(year, month));
        let seconds = to_seconds(year, month, day, from_bcd(r[2] & 0x3F), from_bcd(r[1] & 0x7F), from_bcd(r[0] & 0x7F));
        self.set(seconds, now);
    }

    /// A write: register address, then data from there on.
    pub fn receive(&mut self, bytes: &[u8], now: f64) {
        let Some((&register, data)) = bytes.split_first() else { return };
        let mut time = self.time_regs(now);
        let mut time_written = false;
        for (i, b) in data.iter().enumerate() {
            let r = (register as usize + i) % REGISTERS;
            if (FIRST_TIME_REG..FIRST_TIME_REG + TIME_REGS).contains(&r) {
                time[r - FIRST_TIME_REG] = *b;
                time_written = true;
            } else {
                self.regs[r] = *b;
            }
        }
        if time_written {
            self.set_time_regs(time, now);
        }
        self.pointer = register as usize + data.len();
    }

    pub fn point(&mut self, register: u8) {
        self.pointer = register as usize;
    }

    /// The next byte of a read.
    pub fn send(&mut self, now: f64) -> u8 {
        let r = self.pointer % REGISTERS;
        self.pointer += 1;
        if (FIRST_TIME_REG..FIRST_TIME_REG + TIME_REGS).contains(&r) {
            self.time_regs(now)[r - FIRST_TIME_REG]
        } else {
            self.regs[r]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut rtc = Rtc::new();
        // 2026-11-11 15:30:45, a Wednesday.
        rtc.receive(&[2, 0x45, 0x30, 0x15, 0x11, 3, 0x11, 0x26], 10.0);
        rtc.point(2);
        let read: Vec<u8> = (0..7).map(|_| rtc.send(12.0)).collect();
        assert_eq!(read, [0x47, 0x30, 0x15, 0x11, 3, 0x11, 0x26]);
        assert_eq!(Rtc::new().time_regs(0.0), [0, 0, 0x12, 1, 4, 1, 0x26]);
    }
}
