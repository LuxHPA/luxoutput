// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The hardware volume rules the outputs share: the decibel controls of CoreAudio with the
//! levels they take for a gain, and the rules that choose an operating system endpoint and
//! qualify its volume control.
use crate::format::FixedGain;
#[cfg(any(target_os = "macos", windows, target_os = "android", test))]
use crate::format::VolumeError;

/// A hardware volume control with a decibel scale, as the device reports it: `element` is
/// the channel element it belongs to, `minimum` and `maximum` its range in dB.
#[cfg(any(
    target_os = "macos",
    target_os = "android",
    all(test, target_os = "linux")
))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DbControl {
    /// Core Audio property element of the control: a channel, or 0 for the master.
    pub element: u32,
    /// Lowest level, in dB.
    pub minimum: f64,
    /// Highest level, in dB.
    pub maximum: f64,
    /// The control has a mute, which the player reads and never sets.
    pub mute: bool,
}

/// Hardware volume the opened device exposes to the player: one decibel control per
/// channel, a single master control, or none.
#[cfg(any(
    target_os = "macos",
    target_os = "android",
    all(test, target_os = "linux")
))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HardwareVolumeOffer {
    /// No usable decibel control.
    #[cfg(target_os = "macos")]
    Unavailable,
    /// One control for each channel of the device's preferred stereo pair.
    #[cfg(target_os = "macos")]
    DbStereo {
        /// Control of the left channel.
        left: DbControl,
        /// Control of the right channel.
        right: DbControl,
    },
    /// A single master control for both channels.
    DbMaster {
        /// The master control.
        control: DbControl,
    },
}

/// Values to write to one decibel control, computed by `HardwareVolumeOffer::preflight`.
#[cfg(any(
    target_os = "macos",
    target_os = "android",
    all(test, target_os = "linux")
))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DbSetting {
    /// Element of the control to write.
    pub(crate) element: u32,
    /// Gain the level stands for.
    pub(crate) gain: FixedGain,
    /// Level to write, in dB, clamped to the control's range.
    pub decibels: f64,
    pub(crate) mute: bool,
}

#[cfg(any(
    target_os = "macos",
    target_os = "android",
    all(test, target_os = "linux")
))]
impl DbControl {
    /// The level to write for `gain`, clamped to the range: zero takes the minimum. The steps
    /// of the control are unknown, so among the levels the gain stands for it is one on the
    /// coarsest grid from the minimum, where a step most likely lies: the driver then takes
    /// that step whichever way it rounds. The mute stays as the user set it.
    fn setting(self, gain: FixedGain) -> Result<DbSetting, VolumeError> {
        const GRIDS: [f64; 6] = [1.0, 0.5, 0.25, 0.125, 0.1, 0.01];
        if gain.raw() < 0 {
            return Err(VolumeError::Negative);
        }
        if !self.maximum.is_finite() || self.minimum.is_nan() || self.minimum > self.maximum {
            return Err(VolumeError::Range);
        }
        let origin = if self.minimum.is_finite() {
            self.minimum
        } else {
            0.0
        };
        let levels = gain.levels();
        let level = if levels.end > self.maximum {
            self.maximum
        } else {
            GRIDS
                .iter()
                .map(|grid| origin + ((levels.start - origin) / grid).ceil() * grid)
                .find(|level| *level < levels.end)
                .unwrap_or(gain.decibels())
        };
        Ok(DbSetting {
            element: self.element,
            gain,
            decibels: level.max(self.minimum),
            mute: self.mute,
        })
    }
    /// Checks a level read back from the device after a write: it must be a number within
    /// the control's range, otherwise `VolumeError::Readback`.
    pub fn validate_readback(self, db: f64) -> Result<(), VolumeError> {
        if db.is_nan() || db < self.minimum || db > self.maximum {
            Err(VolumeError::Readback)
        } else {
            Ok(())
        }
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "android",
    all(test, target_os = "linux")
))]
impl HardwareVolumeOffer {
    /// Computes the settings for both channels before any hardware write. `DbMaster`
    /// takes the louder of the two gains.
    pub fn preflight(
        self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<[Option<DbSetting>; 2], VolumeError> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Unavailable => Err(VolumeError::Unavailable),
            #[cfg(target_os = "macos")]
            Self::DbStereo { left: l, right: r } => {
                Ok([Some(l.setting(left)?), Some(r.setting(right)?)])
            }
            Self::DbMaster { control } => Ok([
                Some(control.setting(if left.raw() >= right.raw() {
                    left
                } else {
                    right
                })?),
                None,
            ]),
        }
    }
}

/// Why a selector does not identify exactly one endpoint.
#[cfg(any(all(windows, feature = "asio"), test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EndpointChoiceError {
    /// No endpoint has that ID or that name.
    NotFound,
    /// No endpoint has that ID, and more than one has that name.
    Ambiguous,
}

/// Chooses among `(id, name)` endpoints by exact ID (ignoring ASCII
/// case), otherwise by an exact name held by a single endpoint.
#[cfg(any(all(windows, feature = "asio"), test))]
pub(crate) fn choose_endpoint<'a>(
    endpoints: &'a [(String, String)],
    wanted: &str,
) -> Result<&'a str, EndpointChoiceError> {
    if let Some((id, _)) = endpoints
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(wanted))
    {
        return Ok(id);
    }
    let mut named = endpoints.iter().filter(|(_, name)| name == wanted);
    match (named.next(), named.next()) {
        (Some((id, _)), None) => Ok(id),
        (None, _) => Err(EndpointChoiceError::NotFound),
        (Some(_), Some(_)) => Err(EndpointChoiceError::Ambiguous),
    }
}

/// Some USB audio drivers publish the UAC2 volume, in 1/256 dB, as if it were
/// 1/65536 dB, the endpoint unit: range and levels come out 256 times too
/// small. Returns the real dB per endpoint unit: 256 when the declared range
/// has that signature, a range under 1 dB wide whose bounds and step are whole
/// UAC2 units and whose span, maximum and step times 256 are a plausible
/// volume control; otherwise 1.
#[cfg(windows)]
pub(crate) fn endpoint_db_scale(minimum_db: f32, maximum_db: f32, step_db: f32) -> f32 {
    const UAC2: f32 = 256.0;
    let whole = |db: f32| {
        let units = f64::from(db) * 65536.0;
        units.is_finite() && units.fract() == 0.0
    };
    let span = maximum_db - minimum_db;
    let scaled = span > 0.0
        && span < 1.0
        && whole(minimum_db)
        && whole(maximum_db)
        && whole(step_db)
        && (6.0..=192.0).contains(&(span * UAC2))
        && (-6.0..=24.0).contains(&(maximum_db * UAC2))
        && (0.01..=6.0).contains(&(step_db * UAC2));
    if scaled { UAC2 } else { 1.0 }
}

/// The step that takes `gain` on a control with the steps `lowest..=highest`, whose level in dB
/// `level` gives, never lower on a higher step: the lowest step on a level the gain stands for,
/// the one asked for or read; otherwise the highest step below them, or the lowest of all.
#[cfg(any(
    windows,
    target_os = "linux",
    target_os = "freebsd",
    target_os = "android",
    test
))]
pub(crate) fn step(gain: FixedGain, lowest: i64, highest: i64, level: impl Fn(i64) -> f64) -> i64 {
    let levels = gain.levels();
    let (mut first, mut end) = (lowest, highest + 1);
    while first < end {
        let middle = first + (end - first) / 2;
        if level(middle) < levels.start {
            first = middle + 1;
        } else {
            end = middle;
        }
    }
    if first > lowest && (first > highest || level(first) >= levels.end) {
        first - 1
    } else {
        first
    }
}

/// The level in dB that takes `gain` on an endpoint whose steps of `step_db` start at `minimum`
/// and end at `maximum`, itself a step.
#[cfg(any(windows, test))]
pub(crate) fn endpoint_level(gain: FixedGain, minimum: f64, maximum: f64, step_db: f64) -> f64 {
    let level = |step: i64| (minimum + step as f64 * step_db).min(maximum);
    let highest = ((maximum - minimum) / step_db).ceil() as i64;
    level(step(gain, 0, highest, level))
}

/// The raw Feature Unit value uaudio.c writes for OSS level `level`, 0 to 100, over
/// `minimum..=maximum`.
#[cfg(any(target_os = "freebsd", test))]
pub(crate) fn oss_raw_level(level: i32, minimum: i32, maximum: i32) -> i32 {
    (level * (maximum - minimum) / 100 + minimum).clamp(minimum, maximum)
}

/// The OSS level that takes `gain`, over the raw values `minimum..=maximum` in 1/256 dB.
#[cfg(any(target_os = "freebsd", test))]
pub(crate) fn oss_level(gain: FixedGain, minimum: i32, maximum: i32) -> i32 {
    let level = |level: i64| f64::from(oss_raw_level(level as i32, minimum, maximum)) / 256.0;
    step(gain, 0, 100, level) as i32
}

/// Qualifies an endpoint's volume control as the system reports it:
/// hardware support and a finite, ordered dB range with a positive step.
#[cfg(any(windows, test))]
pub(crate) fn qualify_endpoint_range(
    hardware: bool,
    channels: u32,
    minimum_db: f32,
    maximum_db: f32,
    step_db: f32,
) -> Result<(), VolumeError> {
    if !hardware {
        return Err(VolumeError::Unavailable);
    }
    if channels == 0
        || !minimum_db.is_finite()
        || !maximum_db.is_finite()
        || !step_db.is_finite()
        || minimum_db > maximum_db
        || step_db <= 0.
    {
        return Err(VolumeError::Range);
    }
    Ok(())
}

/// The current levels, read without changing them, must lie within the range.
#[cfg(any(windows, test))]
pub(crate) fn qualify_endpoint_readback(
    current: &[f32],
    minimum_db: f32,
    maximum_db: f32,
) -> Result<(), VolumeError> {
    if current
        .iter()
        .any(|v| !v.is_finite() || *v < minimum_db || *v > maximum_db)
    {
        return Err(VolumeError::Readback);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Volume endpoint choice: by ID first, then by a unique exact name, qualification
    //! of hardware volume, and the step a control takes for a gain.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use super::DbControl;
    use super::{
        EndpointChoiceError, FixedGain, VolumeError, choose_endpoint, endpoint_level, oss_level,
        oss_raw_level, qualify_endpoint_range, qualify_endpoint_readback,
    };

    /// The gain of `db` as the player sends it.
    fn gain(db: f64) -> FixedGain {
        FixedGain::from_raw((10f64.powf(db / 20.0) * 65536.0).floor() as i32)
    }

    /// Checks how `place` sets a control with the steps `0..=highest` on the levels in dB `level`
    /// gives, up to 0 dB.
    fn check_steps(
        name: &str,
        highest: i64,
        level: impl Fn(i64) -> f64,
        place: impl Fn(FixedGain) -> f64,
    ) {
        for step in 0..highest {
            let (held, above) = (level(step), level(step + 1));
            let asked = gain(held);
            let levels = asked.levels();
            let alone = above >= levels.end && (step == 0 || level(step - 1) < levels.start);
            if alone && asked.raw() > 0 {
                assert_eq!(place(asked), held, "{name}: {held} dB asked");
            }
            // What the control holds, adopted and written back, stays.
            let first = place(asked);
            assert_eq!(place(gain(first)), first, "{name}: {held} dB adopted");
            for part in [0.02, 0.5, 0.98] {
                let between = held + part * (above - held);
                let levels = gain(between).levels();
                let width = levels.end - levels.start;
                let placed = place(gain(between));
                assert!(
                    placed <= (between + width).max(level(0)) && placed <= above,
                    "{name}: {between} dB asked, {placed} dB held"
                );
            }
        }
        assert_eq!(place(FixedGain::UNITY), level(highest), "{name}: unity");
        assert_eq!(place(FixedGain::ZERO), level(0), "{name}: zero");
    }

    #[test]
    fn an_endpoint_takes_the_step_asked_for() {
        for (minimum, maximum, step) in [
            (-96.0, 0.0, 0.5),
            (-95.25, 0.0, 0.75),
            (-60.0, 0.0, 1.0),
            (-95.3, 0.0, 0.5),
            (-60.0, -30.0, 1.0),
        ] {
            // As the system reports them, in 32 bits.
            let [minimum, maximum, step] =
                [minimum, maximum, step].map(|db: f64| f64::from(db as f32));
            let highest = ((maximum - minimum) / step).ceil() as i64;
            check_steps(
                &format!("{minimum} dB by {step} dB"),
                highest,
                |n| (minimum + n as f64 * step).min(maximum),
                |gain| endpoint_level(gain, minimum, maximum, step),
            );
        }
    }

    #[test]
    fn an_oss_mixer_takes_the_step_asked_for() {
        // The 100 steps of OSS over these ranges are 0.5, 0.75, 1 and 1.27 dB.
        for minimum in [-50, -75, -100, -127] {
            let level = |n: i64| f64::from(oss_raw_level(n as i32, minimum * 256, 0)) / 256.0;
            check_steps(&format!("{minimum} dB"), 100, level, |gain| {
                level(i64::from(oss_level(gain, minimum * 256, 0)))
            });
        }
    }

    /// A driver that rounds down, to the nearest step or up takes the step asked for, down to
    /// where the gain stands for more than an eighth of a dB.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_decibel_control_takes_the_step_asked_for_whichever_way_it_rounds() {
        for (minimum, step) in [(-96.0, 0.5), (-95.25, 0.75), (-60.0, 1.0), (-63.3, 0.5)] {
            let control = DbControl {
                element: 0,
                minimum,
                maximum: 0.0,
                mute: false,
            };
            let place = |gain: FixedGain| control.setting(gain).unwrap().decibels;
            for n in 0.. {
                let held = minimum + f64::from(n) * step;
                if held > 0.0 {
                    break;
                }
                let levels = gain(held).levels();
                if levels.end - levels.start < 0.125 {
                    let steps = (place(gain(held)) - minimum) / step;
                    assert!(
                        (steps - f64::from(n)).abs() < 1e-9,
                        "{held} dB by {step} dB: step {steps}"
                    );
                }
            }
            assert_eq!(place(FixedGain::UNITY), 0.0);
            assert_eq!(place(FixedGain::ZERO), minimum);
        }
    }

    fn endpoints() -> Vec<(String, String)> {
        [
            ("{0.0.0.00000000}.{aaaa}", "Speakers (USB DAC)"),
            ("{0.0.0.00000000}.{bbbb}", "Headphones"),
            ("{0.0.0.00000000}.{cccc}", "Headphones"),
            ("{0.0.0.00000000}.{dddd}", "{0.0.0.00000000}.{aaaa}"),
        ]
        .into_iter()
        .map(|(id, name)| (id.to_owned(), name.to_owned()))
        .collect()
    }

    #[test]
    fn endpoint_is_chosen_by_id_first_then_by_a_unique_exact_name() {
        let endpoints = endpoints();
        // The ID wins over an equal name, and IDs ignore ASCII case.
        assert_eq!(
            choose_endpoint(&endpoints, "{0.0.0.00000000}.{aaaa}"),
            Ok("{0.0.0.00000000}.{aaaa}")
        );
        assert_eq!(
            choose_endpoint(&endpoints, "{0.0.0.00000000}.{AAAA}"),
            Ok("{0.0.0.00000000}.{aaaa}")
        );
        assert_eq!(
            choose_endpoint(&endpoints, "Speakers (USB DAC)"),
            Ok("{0.0.0.00000000}.{aaaa}")
        );
        assert_eq!(
            choose_endpoint(&endpoints, "Headphones"),
            Err(EndpointChoiceError::Ambiguous)
        );
        assert_eq!(
            choose_endpoint(&endpoints, "{0.0.0.00000000}.{bbbb}"),
            Ok("{0.0.0.00000000}.{bbbb}")
        );
        for missing in [
            "speakers (usb dac)",
            "Speakers",
            "USB DAC",
            "",
            "{0.0.0.00000000}",
        ] {
            assert_eq!(
                choose_endpoint(&endpoints, missing),
                Err(EndpointChoiceError::NotFound),
                "{missing:?}"
            );
        }
        assert_eq!(
            choose_endpoint(&[], "Speakers (USB DAC)"),
            Err(EndpointChoiceError::NotFound)
        );
    }

    #[test]
    fn endpoint_volume_qualifies_only_hardware_with_a_valid_range_and_readback() {
        assert_eq!(qualify_endpoint_range(true, 2, -96., 0., 0.5), Ok(()));
        assert_eq!(qualify_endpoint_range(true, 1, -10., -10., 1.), Ok(()));
        assert_eq!(
            qualify_endpoint_range(false, 2, -96., 0., 0.5),
            Err(VolumeError::Unavailable)
        );
        for (channels, minimum, maximum, step) in [
            (0, -96., 0., 0.5),
            (2, 0., -96., 0.5),
            (2, -96., 0., 0.),
            (2, -96., 0., -1.),
            (2, f32::NEG_INFINITY, 0., 0.5),
            (2, -96., f32::NAN, 0.5),
            (2, -96., 0., f32::INFINITY),
        ] {
            assert_eq!(
                qualify_endpoint_range(true, channels, minimum, maximum, step),
                Err(VolumeError::Range),
                "{channels} {minimum} {maximum} {step}"
            );
        }
        assert_eq!(qualify_endpoint_readback(&[-20., 0.], -96., 0.), Ok(()));
        for current in [[-97., -20.], [-20., 0.5], [f32::NAN, -20.]] {
            assert_eq!(
                qualify_endpoint_readback(&current, -96., 0.),
                Err(VolumeError::Readback),
                "{current:?}"
            );
        }
    }
}
