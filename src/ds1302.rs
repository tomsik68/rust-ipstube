//! Bit-banged driver for the DS1302 RTC (3-wire: CE, SCLK, bidirectional IO).
//!
//! The C++ firmware stores UTC in the RTC and adds the configured time zone
//! offset when it displays the time; this driver only reads and writes the raw
//! calendar registers.

use esp_idf_svc::hal::delay::Ets;
use esp_idf_svc::hal::gpio::{AnyIOPin, Input, Output, PinDriver};

const CMD_CLOCK_BURST_READ: u8 = 0xBF;
const CMD_CLOCK_BURST_WRITE: u8 = 0xBE;
const CMD_WRITE_PROTECT: u8 = 0x8E;
const HALF_BIT_US: u32 = 2; // DS1302 at 3.3 V: max 0.5 MHz SCLK

/// Calendar time as stored in the DS1302 (24-hour mode, years 2000..2099).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    /// Seconds since 1970-01-01 00:00:00.
    pub fn to_unix(self) -> i64 {
        let days = days_from_civil(
            i64::from(self.year),
            u32::from(self.month),
            u32::from(self.day),
        );
        days * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }

    pub fn from_unix(t: i64) -> Self {
        let days = t.div_euclid(86_400);
        let secs = t.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Self {
            year: year as u16,
            month: month as u8,
            day: day as u8,
            hour: (secs / 3600) as u8,
            minute: (secs / 60 % 60) as u8,
            second: (secs % 60) as u8,
        }
    }
}

// Howard Hinnant's civil calendar algorithms.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn bcd_to_bin(v: u8) -> u8 {
    (v >> 4) * 10 + (v & 0x0F)
}

fn bin_to_bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

enum Io {
    Out(PinDriver<'static, AnyIOPin, Output>),
    In(PinDriver<'static, AnyIOPin, Input>),
}

pub struct Ds1302 {
    ce: PinDriver<'static, AnyIOPin, Output>,
    sclk: PinDriver<'static, AnyIOPin, Output>,
    io: Option<Io>,
}

impl Ds1302 {
    pub fn new(ce: AnyIOPin, sclk: AnyIOPin, io: AnyIOPin) -> anyhow::Result<Self> {
        let mut ce = PinDriver::output(ce)?;
        let mut sclk = PinDriver::output(sclk)?;
        ce.set_low()?;
        sclk.set_low()?;
        Ok(Self {
            ce,
            sclk,
            io: Some(Io::Out(PinDriver::output(io)?)),
        })
    }

    fn output(&mut self) -> anyhow::Result<&mut PinDriver<'static, AnyIOPin, Output>> {
        let io = match self.io.take() {
            Some(Io::Out(p)) => p,
            Some(Io::In(p)) => p.into_output()?,
            None => anyhow::bail!("DS1302 IO pin lost"),
        };
        self.io = Some(Io::Out(io));
        match self.io.as_mut() {
            Some(Io::Out(p)) => Ok(p),
            _ => unreachable!(),
        }
    }

    fn input(&mut self) -> anyhow::Result<&mut PinDriver<'static, AnyIOPin, Input>> {
        let io = match self.io.take() {
            Some(Io::In(p)) => p,
            Some(Io::Out(p)) => p.into_input()?,
            None => anyhow::bail!("DS1302 IO pin lost"),
        };
        self.io = Some(Io::In(io));
        match self.io.as_mut() {
            Some(Io::In(p)) => Ok(p),
            _ => unreachable!(),
        }
    }

    fn clock_pulse(&mut self) -> anyhow::Result<()> {
        self.sclk.set_high()?;
        Ets::delay_us(HALF_BIT_US);
        self.sclk.set_low()?;
        Ets::delay_us(HALF_BIT_US);
        Ok(())
    }

    fn write_byte(&mut self, byte: u8) -> anyhow::Result<()> {
        for bit in 0..8 {
            let io = self.output()?;
            io.set_level((byte >> bit & 1 == 1).into())?;
            Ets::delay_us(HALF_BIT_US);
            self.clock_pulse()?;
        }
        Ok(())
    }

    fn read_byte(&mut self) -> anyhow::Result<u8> {
        let mut byte = 0;
        for bit in 0..8 {
            // Data is shifted out on the falling edge of SCLK, LSB first.
            if self.input()?.is_high() {
                byte |= 1 << bit;
            }
            self.clock_pulse()?;
        }
        Ok(byte)
    }

    fn transaction<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> anyhow::Result<R>,
    ) -> anyhow::Result<R> {
        self.sclk.set_low()?;
        self.ce.set_high()?;
        Ets::delay_us(4);
        let result = f(self);
        self.ce.set_low()?;
        Ets::delay_us(4);
        result
    }

    /// Reads the calendar; `None` when the clock is halted or holds no valid date.
    pub fn read(&mut self) -> anyhow::Result<Option<DateTime>> {
        let mut regs = [0u8; 7];
        self.transaction(|rtc| {
            rtc.write_byte(CMD_CLOCK_BURST_READ)?;
            for r in regs.iter_mut() {
                *r = rtc.read_byte()?;
            }
            Ok(())
        })?;
        if regs[0] & 0x80 != 0 {
            return Ok(None); // clock halt flag set
        }
        let hour = if regs[2] & 0x80 != 0 {
            // 12-hour mode: bit 5 is PM
            let h = bcd_to_bin(regs[2] & 0x1F) % 12;
            if regs[2] & 0x20 != 0 {
                h + 12
            } else {
                h
            }
        } else {
            bcd_to_bin(regs[2] & 0x3F)
        };
        let dt = DateTime {
            second: bcd_to_bin(regs[0] & 0x7F),
            minute: bcd_to_bin(regs[1] & 0x7F),
            hour,
            day: bcd_to_bin(regs[3] & 0x3F),
            month: bcd_to_bin(regs[4] & 0x1F),
            year: 2000 + u16::from(bcd_to_bin(regs[6])),
        };
        let valid = (1..=12).contains(&dt.month)
            && (1..=31).contains(&dt.day)
            && dt.hour < 24
            && dt.minute < 60
            && dt.second < 60;
        Ok(valid.then_some(dt))
    }

    /// Writes the calendar and starts the oscillator.
    pub fn write(&mut self, dt: DateTime) -> anyhow::Result<()> {
        self.transaction(|rtc| {
            rtc.write_byte(CMD_WRITE_PROTECT)?;
            rtc.write_byte(0x00)
        })?;
        let weekday = ((dt.to_unix().div_euclid(86_400) + 4).rem_euclid(7) + 1) as u8; // 1 = Sunday
        let regs = [
            bin_to_bcd(dt.second), // CH bit cleared -> oscillator runs
            bin_to_bcd(dt.minute),
            bin_to_bcd(dt.hour), // 24-hour mode
            bin_to_bcd(dt.day),
            bin_to_bcd(dt.month),
            weekday,
            bin_to_bcd((dt.year % 100) as u8),
            0x00, // write protect off
        ];
        self.transaction(|rtc| {
            rtc.write_byte(CMD_CLOCK_BURST_WRITE)?;
            regs.iter().try_for_each(|&r| rtc.write_byte(r))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_round_trip() {
        let dt = DateTime {
            year: 2026,
            month: 12,
            day: 12,
            hour: 13,
            minute: 45,
            second: 7,
        };
        assert_eq!(DateTime::from_unix(dt.to_unix()), dt);
        assert_eq!(
            DateTime {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0
            }
            .to_unix(),
            0
        );
    }
}
