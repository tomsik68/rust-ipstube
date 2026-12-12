//! WS2812 (NeoPixel, GRB, 800 kHz) backlight LEDs driven by the RMT peripheral.

use core::time::Duration;
use esp_idf_svc::hal::gpio::OutputPin;
use esp_idf_svc::hal::peripheral::Peripheral;
use esp_idf_svc::hal::rmt::config::TransmitConfig;
use esp_idf_svc::hal::rmt::{FixedLengthSignal, PinState, Pulse, RmtChannel, TxRmtDriver};

/// One LED behind each display. The optional 28-LED stripe is not supported yet.
pub const NUM_LEDS: usize = 6;

pub struct Backlights<'d> {
    tx: TxRmtDriver<'d>,
    bit0: (Pulse, Pulse),
    bit1: (Pulse, Pulse),
}

impl<'d> Backlights<'d> {
    pub fn new<C: RmtChannel>(
        channel: impl Peripheral<P = C> + 'd,
        pin: impl Peripheral<P = impl OutputPin> + 'd,
    ) -> anyhow::Result<Self> {
        let tx = TxRmtDriver::new(channel, pin, &TransmitConfig::new().clock_divider(1))?;
        let hz = tx.counter_clock()?;
        let pulse = |state, ns| Pulse::new_with_duration(hz, state, &Duration::from_nanos(ns));
        let bit0 = (pulse(PinState::High, 350)?, pulse(PinState::Low, 800)?);
        let bit1 = (pulse(PinState::High, 700)?, pulse(PinState::Low, 600)?);
        Ok(Self { tx, bit0, bit1 })
    }

    /// Sets every LED to the same colour.
    pub fn fill(&mut self, r: u8, g: u8, b: u8) -> anyhow::Result<()> {
        let grb = (u32::from(g) << 16) | (u32::from(r) << 8) | u32::from(b);
        let mut signal = FixedLengthSignal::<{ NUM_LEDS * 24 }>::new();
        for led in 0..NUM_LEDS {
            for bit in 0..24 {
                let one = grb >> (23 - bit) & 1 == 1;
                signal.set(led * 24 + bit, if one { &self.bit1 } else { &self.bit0 })?;
            }
        }
        self.tx.start_blocking(&signal)?;
        Ok(())
    }
}
