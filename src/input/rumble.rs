//! Nintendo Switch Joy-Con / Pro Controller HD Rumble encoder.
//!
//! Converts standard 2-motor gamepad rumble `(large_motor, small_motor)` from
//! ViGEmBus (Xbox 360 or DualShock 4) into Nintendo's 8-byte HD Rumble payload
//! (`0x10` HID output report).

use super::protocol::NEUTRAL_RUMBLE;

/// Standard 2-motor rumble request from a virtual controller (`0..=255`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RumbleMotors {
    /// Low-frequency / heavy motor (`0..=255`).
    pub large: u8,
    /// High-frequency / light motor (`0..=255`).
    pub small: u8,
}

impl RumbleMotors {
    pub const OFF: Self = Self { large: 0, small: 0 };

    pub fn is_active(self) -> bool {
        self.large > 0 || self.small > 0
    }
}

/// Default Joy-Con resonant frequencies (160 Hz low band, 320 Hz high band).
/// With zero amplitude these encode to exact `NEUTRAL_RUMBLE` (`00 01 40 40`).
const DEFAULT_LOW_FREQ_HZ: f32 = 160.0;
const DEFAULT_HIGH_FREQ_HZ: f32 = 320.0;

/// Cap amplitude slightly below 1.0 so Joy-Con linear resonant actuators feel
/// crisp and never rattle harshly.
const MAX_SAFE_AMPLITUDE: f32 = 0.78;

/// Encode standard `(large_motor, small_motor)` values (`0..=255`) into an
/// 8-byte Nintendo Switch HD Rumble payload (4 bytes left + 4 bytes right).
pub fn encode_hd_rumble(motors: RumbleMotors) -> [u8; 8] {
    if !motors.is_active() {
        return NEUTRAL_RUMBLE;
    }

    let low_amp = (f32::from(motors.large) / 255.0) * MAX_SAFE_AMPLITUDE;
    let high_amp = (f32::from(motors.small) / 255.0) * MAX_SAFE_AMPLITUDE;

    let half = encode_single_motor(DEFAULT_LOW_FREQ_HZ, low_amp, DEFAULT_HIGH_FREQ_HZ, high_amp);
    [
        half[0], half[1], half[2], half[3], half[0], half[1], half[2], half[3],
    ]
}

fn encode_single_motor(low_freq_hz: f32, low_amp: f32, high_freq_hz: f32, high_amp: f32) -> [u8; 4] {
    let hf_clamped = high_freq_hz.clamp(81.751_77, 1_252.572_3);
    let lf_clamped = low_freq_hz.clamp(40.875_885, 626.286_13);

    let hf = (((hf_clamped / 10.0).log2() * 32.0).round() as u16).saturating_sub(0x60) * 4;
    let lf = (((lf_clamped / 10.0).log2() * 32.0).round() as u8).saturating_sub(0x40);

    let hf_enc = encode_amplitude(high_amp);
    let lf_enc = encode_amplitude(low_amp);

    let hf_amp_byte = hf_enc.saturating_mul(2);
    let lf_amp_byte = 0x40u8.saturating_add(lf_enc / 2);
    let lf_parity = if (lf_enc & 1) != 0 { 0x80 } else { 0x00 };

    [
        (hf & 0xFF) as u8,
        ((hf >> 8) as u8).saturating_add(hf_amp_byte),
        (lf & 0x7F) | lf_parity,
        lf_amp_byte,
    ]
}

/// Nintendo Switch logarithmic amplitude curve (`0.0..=1.0` -> `0..=100`).
fn encode_amplitude(amp: f32) -> u8 {
    let a = amp.clamp(0.0, 1.0);
    if a < 0.01 {
        0
    } else if a < 0.117 {
        (((a * 1000.0).log2() * 32.0 - 96.0) / 4.0)
            .round()
            .clamp(1.0, 16.0) as u8
    } else if a < 0.23 {
        ((a * 1000.0).log2() * 16.0 - 92.0)
            .round()
            .clamp(16.0, 32.0) as u8
    } else {
        ((a * 1000.0).log2() * 32.0 - 216.0)
            .round()
            .clamp(32.0, 100.0) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_motors_produce_exact_neutral_rumble() {
        assert_eq!(encode_hd_rumble(RumbleMotors::OFF), NEUTRAL_RUMBLE);
        assert_eq!(
            encode_single_motor(DEFAULT_LOW_FREQ_HZ, 0.0, DEFAULT_HIGH_FREQ_HZ, 0.0),
            [0x00, 0x01, 0x40, 0x40]
        );
    }

    #[test]
    fn active_motors_produce_non_neutral_monotonic_amplitudes() {
        let low = encode_hd_rumble(RumbleMotors { large: 80, small: 0 });
        let high = encode_hd_rumble(RumbleMotors {
            large: 255,
            small: 0,
        });
        assert_ne!(low, NEUTRAL_RUMBLE);
        assert!(high[3] > low[3]);
        assert_eq!(&low[0..4], &low[4..8]);

        let small_low = encode_hd_rumble(RumbleMotors { large: 0, small: 80 });
        let small_high = encode_hd_rumble(RumbleMotors {
            large: 0,
            small: 255,
        });
        assert!(small_high[1] > small_low[1]);
    }
}
