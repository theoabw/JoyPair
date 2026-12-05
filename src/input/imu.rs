//! Shared 6-axis IMU calibration and coordinate conversion for Nintendo Switch
//! controllers (Joy-Con L, Joy-Con R, and Pro Controller).
//!
//! Converts raw LSM6DS3 16-bit sensor values into:
//! - Calibrated physical units (`g` and `deg/s`) for Cemuhook DSU (UDP 26760)
//! - Sony DualShock 4 `DS4_REPORT_EX` 16-bit sensor values for ViGEmBus / Steam Input

use super::protocol::{ControllerKind, ImuSample};

/// Default Nintendo Switch accelerometer scale (`±8g`, 4096 LSB/g).
pub const SWITCH_ACCEL_LSB_PER_G: f32 = 4096.0;

/// Default Nintendo Switch gyroscope scale (`±2000 deg/s`, `936 / 13371 ≈ 0.070 deg/s/LSB`).
pub const SWITCH_GYRO_DPS_PER_LSB: f32 = 936.0 / 13371.0;

/// DualShock 4 accelerometer scale (8192 LSB/g).
pub const DS4_ACCEL_LSB_PER_G: f32 = 8192.0;

/// DualShock 4 gyroscope scale (16 LSB per deg/s).
pub const DS4_GYRO_LSB_PER_DPS: f32 = 16.0;

/// Maximum per-axis delta (in raw LSB) between consecutive samples to treat
/// the controller as stationary during automatic gyro zero-bias estimation.
const STILL_DELTA_LSB: i32 = 35;

/// Number of consecutive stationary samples required before updating the gyro bias.
const STILL_WINDOW_SAMPLES: u32 = 30;

/// Suppress small residual rates after estimating the stationary gyro bias.
const GYRO_DEADZONE_DPS: f32 = 0.25;

/// Calibrated 6-axis IMU reading in aligned controller coordinates.
///
/// Aligned controller frame (holding upright, buttons facing up, shoulders away):
/// - `accel_g`: `[left, up, back]` in g-force (resting flat ≈ `[0.0, +1.0, 0.0]`)
/// - `gyro_dps`: `[pitch, yaw, roll]` in degrees per second
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImuReading {
    pub accel_g: [f32; 3],
    pub gyro_dps: [f32; 3],
}

impl ImuReading {
    /// Encode as DualShock 4 `DS4_REPORT_EX` signed 16-bit `(gyro_xyz, accel_xyz)`.
    ///
    /// DS4 right-handed coordinates: `+X = right`, `+Y = up`, `+Z = back (toward user)`.
    pub fn to_ds4_raw(self) -> ([i16; 3], [i16; 3]) {
        let clamp_i16 = |v: f32| v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let gyro = [
            clamp_i16(-self.gyro_dps[0] * DS4_GYRO_LSB_PER_DPS),
            clamp_i16(self.gyro_dps[1] * DS4_GYRO_LSB_PER_DPS),
            clamp_i16(self.gyro_dps[2] * DS4_GYRO_LSB_PER_DPS),
        ];
        let accel = [
            clamp_i16(-self.accel_g[0] * DS4_ACCEL_LSB_PER_G),
            clamp_i16(self.accel_g[1] * DS4_ACCEL_LSB_PER_G),
            clamp_i16(self.accel_g[2] * DS4_ACCEL_LSB_PER_G),
        ];
        (gyro, accel)
    }

    /// Encode as Cemuhook DSU `(accel_xyz_g, gyro_pitch_yaw_roll_dps)`.
    pub fn to_dsu(self) -> ([f32; 3], [f32; 3]) {
        // DSU accel: X = right (-left), Y = up, Z = forward (-back)
        let accel = [-self.accel_g[0], self.accel_g[1], -self.accel_g[2]];
        // DSU gyro: [pitch, yaw, roll] in deg/s
        let gyro = [self.gyro_dps[0], self.gyro_dps[1], self.gyro_dps[2]];
        (accel, gyro)
    }
}

/// Automatic stationary gyro zero-bias estimator.
///
/// Switch controllers often have a static resting gyro offset of 5-40 LSB
/// (~0.3-2.8 deg/s). Whenever the controller sits still for ~0.5 s, this
/// tracks and subtracts the DC bias so aiming cursors do not drift.
#[derive(Clone, Debug, Default)]
pub struct GyroCalibrator {
    bias: [f32; 3],
    has_bias: bool,
    last_raw: Option<[i16; 3]>,
    still_count: u32,
    still_sum: [f64; 3],
}

impl GyroCalibrator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process a raw Switch `ImuSample` and return a calibrated `ImuReading`.
    pub fn process(&mut self, kind: ControllerKind, sample: ImuSample) -> ImuReading {
        self.update_bias(sample.gyro);
        let raw_gyro = [
            f32::from(sample.gyro[0]) - self.bias[0],
            f32::from(sample.gyro[1]) - self.bias[1],
            f32::from(sample.gyro[2]) - self.bias[2],
        ];
        let raw_accel = [
            f32::from(sample.accel[0]),
            f32::from(sample.accel[1]),
            f32::from(sample.accel[2]),
        ];
        let mut reading = convert_switch_imu(kind, raw_accel, raw_gyro);
        let speed = reading
            .gyro_dps
            .iter()
            .map(|axis| axis * axis)
            .sum::<f32>()
            .sqrt();
        // A radial dead zone preserves the direction of deliberate rotation.
        let scale = if speed <= GYRO_DEADZONE_DPS {
            0.0
        } else {
            (speed - GYRO_DEADZONE_DPS) / speed
        };
        reading.gyro_dps = reading.gyro_dps.map(|axis| axis * scale);
        reading
    }

    /// Current estimated raw gyro bias in LSB.
    #[cfg(test)]
    pub fn bias(&self) -> [f32; 3] {
        self.bias
    }

    fn update_bias(&mut self, raw: [i16; 3]) {
        let is_still = match self.last_raw {
            Some(prev) => (0..3).all(|i| (i32::from(raw[i]) - i32::from(prev[i])).abs() <= STILL_DELTA_LSB),
            None => true,
        };
        self.last_raw = Some(raw);

        if !is_still {
            self.still_count = 0;
            self.still_sum = [0.0; 3];
            return;
        }

        self.still_count = self.still_count.saturating_add(1);
        for i in 0..3 {
            self.still_sum[i] += f64::from(raw[i]);
        }

        if self.still_count >= STILL_WINDOW_SAMPLES {
            let n = f64::from(self.still_count);
            let mean = [
                (self.still_sum[0] / n) as f32,
                (self.still_sum[1] / n) as f32,
                (self.still_sum[2] / n) as f32,
            ];
            if self.has_bias {
                // Gently blend new stationary window to track thermal drift without jumps.
                for i in 0..3 {
                    self.bias[i] = self.bias[i] * 0.75 + mean[i] * 0.25;
                }
            } else {
                self.bias = mean;
                self.has_bias = true;
            }
            self.still_count = 0;
            self.still_sum = [0.0; 3];
        }
    }
}

/// Convert raw Switch IMU `(accel_lsb, gyro_lsb)` to aligned `ImuReading`.
///
/// Hardware orientation (holding upright, buttons facing up, top pointing away):
/// - Joy-Con (L) and Pro Controller: `+X = forward`, `+Y = left`, `+Z = up`
/// - Joy-Con (R): chip is rotated 180 deg around X (`+X = forward`, `+Y = right`, `+Z = down`)
pub fn convert_switch_imu(
    kind: ControllerKind,
    raw_accel: [f32; 3],
    raw_gyro: [f32; 3],
) -> ImuReading {
    let (sx, sy, sz) = match kind {
        ControllerKind::JoyConRight => (raw_accel[0], -raw_accel[1], -raw_accel[2]),
        ControllerKind::JoyConLeft | ControllerKind::ProController => {
            (raw_accel[0], raw_accel[1], raw_accel[2])
        }
    };
    let (gx, gy, gz) = match kind {
        ControllerKind::JoyConRight => (raw_gyro[0], -raw_gyro[1], -raw_gyro[2]),
        ControllerKind::JoyConLeft | ControllerKind::ProController => {
            (raw_gyro[0], raw_gyro[1], raw_gyro[2])
        }
    };

    // Map the Switch sensor axes to JoyPair's aligned controller axes.
    let accel_g = [
        sy / SWITCH_ACCEL_LSB_PER_G,
        sz / SWITCH_ACCEL_LSB_PER_G,
        -sx / SWITCH_ACCEL_LSB_PER_G,
    ];
    let gyro_dps = [
        gy * SWITCH_GYRO_DPS_PER_LSB,
        gz * SWITCH_GYRO_DPS_PER_LSB,
        -gx * SWITCH_GYRO_DPS_PER_LSB,
    ];
    ImuReading { accel_g, gyro_dps }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_controllers_report_one_g_upward_on_y() {
        // Joy-Con (L) flat on table: +Z reads +4096
        let left = convert_switch_imu(ControllerKind::JoyConLeft, [0.0, 0.0, 4096.0], [0.0; 3]);
        assert!((left.accel_g[1] - 1.0).abs() < 1e-4);

        // Joy-Con (R) flat on table: chip is upside-down, so +Z reads -4096
        let right = convert_switch_imu(ControllerKind::JoyConRight, [0.0, 0.0, -4096.0], [0.0; 3]);
        assert!((right.accel_g[1] - 1.0).abs() < 1e-4);

        // DS4 encoding should report +8192 on Y
        let (_gyro, accel) = right.to_ds4_raw();
        assert_eq!(accel, [0, 8192, 0]);
    }

    #[test]
    fn ds4_uses_the_same_pitch_sign_as_native_sdl_switch_input() {
        for (kind, sensor_y) in [
            (ControllerKind::JoyConLeft, 1000.0),
            (ControllerKind::JoyConRight, -1000.0),
            (ControllerKind::ProController, 1000.0),
        ] {
            let motion = convert_switch_imu(kind, [0.0, sensor_y, 0.0], [0.0, sensor_y, 0.0]);
            let (gyro, accel) = motion.to_ds4_raw();
            assert_eq!(gyro, [-1120, 0, 0]);
            assert_eq!(accel, [-2000, 0, 0]);
        }
    }

    #[test]
    fn calibrator_removes_static_gyro_bias() {
        let mut cal = GyroCalibrator::new();
        let sample = ImuSample {
            accel: [0, 0, 4096],
            gyro: [20, -15, 30],
        };
        for _ in 0..STILL_WINDOW_SAMPLES {
            cal.process(ControllerKind::JoyConLeft, sample);
        }
        assert!((cal.bias()[0] - 20.0).abs() < 0.01);
        assert!((cal.bias()[1] - (-15.0)).abs() < 0.01);
        assert!((cal.bias()[2] - 30.0).abs() < 0.01);

        let reading = cal.process(ControllerKind::JoyConLeft, sample);
        assert!(reading.gyro_dps.iter().all(|v| v.abs() < 1e-3));
    }

    #[test]
    fn calibrator_ignores_moving_samples() {
        let mut cal = GyroCalibrator::new();
        for i in 0..40 {
            let sample = ImuSample {
                accel: [0, 0, 4096],
                gyro: [(i * 200) as i16, 0, 0],
            };
            cal.process(ControllerKind::ProController, sample);
        }
        assert_eq!(cal.bias(), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn gyro_deadzone_clears_small_residuals_and_preserves_motion_direction() {
        let mut cal = GyroCalibrator::new();
        let kind = ControllerKind::JoyConLeft;
        let mut sample = ImuSample {
            accel: [0, 0, 4096],
            gyro: [20, -15, 30],
        };
        for _ in 0..STILL_WINDOW_SAMPLES {
            cal.process(kind, sample);
        }

        sample.gyro = [20, -13, 31];
        let resting = cal.process(kind, sample);
        assert_eq!(resting.gyro_dps, [0.0; 3]);
        assert_eq!(resting.accel_g, [0.0, 1.0, 0.0]);

        sample.gyro = [20, 85, 80];
        let moving = cal.process(kind, sample);
        assert!(moving.gyro_dps[0] > 6.5);
        assert!((moving.gyro_dps[0] - 2.0 * moving.gyro_dps[1]).abs() < 1e-5);
    }
}
