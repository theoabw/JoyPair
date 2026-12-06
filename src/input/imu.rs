//! Shared 6-axis IMU calibration and coordinate conversion for Nintendo Switch
//! controllers (Joy-Con L, Joy-Con R, and Pro Controller).
//!
//! Converts raw LSM6DS3 16-bit sensor values into:
//! - Calibrated physical units (`g` and `deg/s`) for Cemuhook DSU (UDP 26760)
//! - Sony DualShock 4 `DS4_REPORT_EX` 16-bit sensor values for ViGEmBus / Steam Input

use std::time::{Duration, Instant};

use super::protocol::{ControllerKind, ImuCalibration, ImuSample};

/// Default Nintendo Switch accelerometer scale (`±8g`, 4096 LSB/g).
pub const SWITCH_ACCEL_LSB_PER_G: f32 = 4096.0;

/// Default Nintendo Switch gyroscope scale (`±2000 deg/s`, `936 / 13371 ≈ 0.070 deg/s/LSB`).
pub const SWITCH_GYRO_DPS_PER_LSB: f32 = 936.0 / 13371.0;

/// DualShock 4 accelerometer scale (8192 LSB/g).
pub const DS4_ACCEL_LSB_PER_G: f32 = 8192.0;

/// DualShock 4 gyroscope scale (16 LSB per deg/s).
pub const DS4_GYRO_LSB_PER_DPS: f32 = 16.0;

const STILL_WINDOW: Duration = Duration::from_millis(800);
const MIN_STILL_SAMPLES: u32 = 20;
const MAX_SAMPLE_AGE: Duration = Duration::from_millis(100);
const INITIAL_BIAS_LIMIT_DPS: f32 = 5.0;
const STILL_GYRO_SPREAD_DPS: f32 = 2.0;
const MAX_BIAS_CHANGE_DPS: f32 = 0.35;
const STILL_ACCEL_SPREAD_G: f32 = 0.05;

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BiasSource {
    #[default]
    None,
    Factory,
    Stationary,
}

/// Automatic stationary gyro zero-bias estimator.
///
/// Switch controllers often have a static resting gyro offset of 5-40 LSB
/// (~0.3-2.8 deg/s). When Direct HCI reads SPI IMU calibration, the factory or
/// user zero offset is applied immediately from the first frame. Whenever the
/// controller sits still for long enough, this also tracks and subtracts
/// residual or thermal DC bias so aiming cursors do not drift.
#[derive(Clone, Debug, Default)]
pub struct GyroCalibrator {
    bias: [f32; 3],
    bias_source: BiasSource,
    last_sample_at: Option<Instant>,
    still: Option<StillWindow>,
}

#[derive(Clone, Debug)]
struct StillWindow {
    start: Instant,
    gyro: [f32; 3],
    gravity: [f32; 3],
    sum: [f32; 3],
    count: u32,
}

fn magnitude_squared(vector: [f32; 3]) -> f32 {
    vector.iter().map(|axis| axis * axis).sum()
}

fn difference(left: [f32; 3], right: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|axis| left[axis] - right[axis])
}

impl GyroCalibrator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process a raw Switch `ImuSample` and return a calibrated `ImuReading`.
    pub fn process(
        &mut self,
        kind: ControllerKind,
        sample: ImuSample,
        now: Instant,
    ) -> Option<ImuReading> {
        if now.duration_since(sample.received_at) >= MAX_SAMPLE_AGE {
            self.still = None;
            return None;
        }
        if self.bias_source == BiasSource::None
            && let Some(cal) = sample.calibration
        {
            self.bias = cal.gyro_origin.map(f32::from);
            self.bias_source = BiasSource::Factory;
        }
        let raw_gyro = sample.gyro.map(f32::from);
        let accel_origin = sample
            .calibration
            .map_or([0.0; 3], |cal| cal.accel_origin.map(f32::from));
        let accel_scale = sample
            .calibration
            .map_or([1.0 / SWITCH_ACCEL_LSB_PER_G; 3], ImuCalibration::accel_g_per_lsb);
        let gyro_scale = sample
            .calibration
            .map_or([SWITCH_GYRO_DPS_PER_LSB; 3], ImuCalibration::gyro_dps_per_lsb);
        let raw_accel = difference(sample.accel.map(f32::from), accel_origin);
        self.update_bias(sample.received_at, raw_gyro, raw_accel, accel_scale, gyro_scale);
        let mut reading = convert_switch_imu_scaled(
            kind,
            raw_accel,
            difference(raw_gyro, self.bias),
            accel_scale,
            gyro_scale,
        );
        let speed = magnitude_squared(reading.gyro_dps).sqrt();
        // A radial dead zone preserves the direction of deliberate rotation.
        let scale = if speed <= GYRO_DEADZONE_DPS {
            0.0
        } else {
            (speed - GYRO_DEADZONE_DPS) / speed
        };
        reading.gyro_dps = reading.gyro_dps.map(|axis| axis * scale);
        Some(reading)
    }

    /// Current estimated raw gyro bias in LSB.
    #[cfg(test)]
    pub fn bias(&self) -> [f32; 3] {
        self.bias
    }

    fn update_bias(
        &mut self,
        at: Instant,
        gyro: [f32; 3],
        accel: [f32; 3],
        accel_scale: [f32; 3],
        gyro_scale: [f32; 3],
    ) {
        if let Some(previous) = self.last_sample_at {
            if at <= previous {
                return;
            }
            if at.duration_since(previous) >= MAX_SAMPLE_AGE {
                self.still = None;
            }
        }
        self.last_sample_at = Some(at);

        let gravity = std::array::from_fn(|axis| accel[axis] * accel_scale[axis]);
        let residual =
            std::array::from_fn(|axis| (gyro[axis] - self.bias[axis]) * gyro_scale[axis]);
        let limit = if self.bias_source == BiasSource::Stationary {
            STILL_GYRO_SPREAD_DPS
        } else {
            INITIAL_BIAS_LIMIT_DPS
        };
        if !(0.8_f32.powi(2)..=1.2_f32.powi(2)).contains(&magnitude_squared(gravity))
            || magnitude_squared(residual) > limit * limit
        {
            self.still = None;
            return;
        }

        let gyro_spread = STILL_GYRO_SPREAD_DPS / SWITCH_GYRO_DPS_PER_LSB;
        if self.still.as_ref().is_some_and(|window| {
            magnitude_squared(difference(gyro, window.gyro)) > gyro_spread * gyro_spread
                || magnitude_squared(difference(gravity, window.gravity))
                    > STILL_ACCEL_SPREAD_G.powi(2)
        }) {
            self.still = None;
        }
        let window = self.still.get_or_insert(StillWindow {
            start: at,
            gyro,
            gravity,
            sum: [0.0; 3],
            count: 0,
        });
        window.count += 1;
        for (sum, value) in window.sum.iter_mut().zip(gyro) {
            *sum += value;
        }
        if at.duration_since(window.start) < STILL_WINDOW || window.count < MIN_STILL_SAMPLES {
            return;
        }
        let mean = window.sum.map(|sum| sum / window.count as f32);
        self.still = None;

        if self.bias_source != BiasSource::Stationary {
            self.bias = mean;
            self.bias_source = BiasSource::Stationary;
        } else {
            // After calibration, follow gradual drift without absorbing slow aim.
            let change = difference(mean, self.bias);
            let limit = MAX_BIAS_CHANGE_DPS / SWITCH_GYRO_DPS_PER_LSB;
            if magnitude_squared(change) <= limit * limit {
                for (bias, change) in self.bias.iter_mut().zip(change) {
                    *bias += 0.25 * change;
                }
            }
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
    convert_switch_imu_scaled(
        kind,
        raw_accel,
        raw_gyro,
        [1.0 / SWITCH_ACCEL_LSB_PER_G; 3],
        [SWITCH_GYRO_DPS_PER_LSB; 3],
    )
}

fn convert_switch_imu_scaled(
    kind: ControllerKind,
    raw_accel: [f32; 3],
    raw_gyro: [f32; 3],
    accel_scale: [f32; 3],
    gyro_scale: [f32; 3],
) -> ImuReading {
    let a: [f32; 3] = std::array::from_fn(|axis| raw_accel[axis] * accel_scale[axis]);
    let g: [f32; 3] = std::array::from_fn(|axis| raw_gyro[axis] * gyro_scale[axis]);
    let (sx, sy, sz) = match kind {
        ControllerKind::JoyConRight => (a[0], -a[1], -a[2]),
        ControllerKind::JoyConLeft | ControllerKind::ProController => (a[0], a[1], a[2]),
    };
    let (gx, gy, gz) = match kind {
        ControllerKind::JoyConRight => (g[0], -g[1], -g[2]),
        ControllerKind::JoyConLeft | ControllerKind::ProController => (g[0], g[1], g[2]),
    };

    // Map the Switch sensor axes to JoyPair's aligned controller axes.
    let accel_g = [sy, sz, -sx];
    let gyro_dps = [gy, gz, -gx];
    ImuReading { accel_g, gyro_dps }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn learn_rest_bias(calibrator: &mut GyroCalibrator, sample: &mut ImuSample) {
        for _ in 0..51 {
            sample.received_at += Duration::from_millis(16);
            calibrator.process(ControllerKind::JoyConLeft, *sample, sample.received_at);
        }
    }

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
        let mut sample = ImuSample {
            accel: [0, 0, 4096],
            gyro: [20, -15, 30],
            ..ImuSample::default()
        };
        learn_rest_bias(&mut cal, &mut sample);
        assert!((cal.bias()[0] - 20.0).abs() < 0.01);
        assert!((cal.bias()[1] - (-15.0)).abs() < 0.01);
        assert!((cal.bias()[2] - 30.0).abs() < 0.01);

        let reading = cal
            .process(ControllerKind::JoyConLeft, sample, sample.received_at)
            .unwrap();
        assert!(reading.gyro_dps.iter().all(|v| v.abs() < 1e-3));
    }

    #[test]
    fn calibrator_ignores_moving_samples() {
        let mut cal = GyroCalibrator::new();
        let mut sample = ImuSample {
            accel: [0, 0, 4096],
            gyro: [1000, 0, 0],
            ..ImuSample::default()
        };
        learn_rest_bias(&mut cal, &mut sample);
        assert_eq!(cal.bias(), [0.0; 3]);
    }

    #[test]
    fn calibrated_gyro_does_not_learn_a_slow_steady_turn() {
        let mut cal = GyroCalibrator::new();
        let mut sample = ImuSample {
            accel: [0, 0, 4096],
            gyro: [20, 0, 0],
            ..ImuSample::default()
        };
        learn_rest_bias(&mut cal, &mut sample);
        let baseline = cal.bias();

        sample.gyro[0] += 11; // about 0.77 degrees per second, with no change in gravity
        learn_rest_bias(&mut cal, &mut sample);
        assert_eq!(cal.bias(), baseline);
        let reading = cal
            .process(ControllerKind::JoyConLeft, sample, sample.received_at)
            .unwrap();
        assert!(reading.gyro_dps[2] < -0.5);
    }

    #[test]
    fn repeated_sample_cannot_calibrate_and_stale_rotation_is_cleared() {
        let mut cal = GyroCalibrator::new();
        let sample = ImuSample {
            accel: [0, 0, 4096],
            gyro: [20, 0, 0],
            ..ImuSample::default()
        };
        for _ in 0..100 {
            cal.process(ControllerKind::JoyConLeft, sample, sample.received_at);
        }
        assert_eq!(cal.bias_source, BiasSource::None);
        let now = sample.received_at + MAX_SAMPLE_AGE;
        assert!(
            cal.process(ControllerKind::JoyConLeft, sample, now)
                .is_none()
        );
    }

    #[test]
    fn factory_imu_calibration_removes_bias_from_first_frame_and_allows_stationary_refinement() {
        let mut cal = GyroCalibrator::new();
        let factory = ImuCalibration {
            accel_origin: [10, -10, 20],
            accel_coeff: [16394, 16374, 16404],
            gyro_origin: [120, -80, 50],
            gyro_coeff: [13491, 13291, 13421],
        };
        let mut sample = ImuSample {
            accel: [10, -10, 4116],
            gyro: [120, -80, 50],
            calibration: Some(factory),
            ..ImuSample::default()
        };
        // Even on the very first frame (before any still window), factory bias is removed!
        let first = cal
            .process(ControllerKind::JoyConLeft, sample, sample.received_at)
            .unwrap();
        assert_eq!(first.gyro_dps, [0.0; 3]);
        assert!((first.accel_g[1] - 1.0).abs() < 1e-3);

        // If thermal drift shifts resting offset by ~1 deg/s (15 LSB), stationary window
        // refines it cleanly.
        sample.received_at += MAX_SAMPLE_AGE;
        sample.gyro = [135, -80, 50];
        learn_rest_bias(&mut cal, &mut sample);
        assert!((cal.bias()[0] - 135.0).abs() < 0.01);
        assert_eq!(cal.bias_source, BiasSource::Stationary);
    }

    #[test]
    fn gyro_deadzone_clears_small_residuals_and_preserves_motion_direction() {
        let mut cal = GyroCalibrator::new();
        let kind = ControllerKind::JoyConLeft;
        let mut sample = ImuSample {
            accel: [0, 0, 4096],
            gyro: [20, -15, 30],
            ..ImuSample::default()
        };
        learn_rest_bias(&mut cal, &mut sample);

        sample.gyro = [20, -13, 31];
        sample.received_at += Duration::from_millis(16);
        let resting = cal.process(kind, sample, sample.received_at).unwrap();
        assert_eq!(resting.gyro_dps, [0.0; 3]);
        assert_eq!(resting.accel_g, [0.0, 1.0, 0.0]);

        sample.gyro = [20, 85, 80];
        sample.received_at += Duration::from_millis(16);
        let moving = cal.process(kind, sample, sample.received_at).unwrap();
        assert!(moving.gyro_dps[0] > 6.5);
        assert!((moving.gyro_dps[0] - 2.0 * moving.gyro_dps[1]).abs() < 1e-5);
    }
}
