// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Opens and configures the PCM through the shim, sets the card's mixer controls, lists the
//! PCMs and controls and reads what a PCM takes.
use super::{Error, control::CONTROL, sys};
use crate::{
    events::{log_debug, log_error, log_info},
    format::{
        Access, BitstreamMode, DeviceQuery, DsdFormat, FixedGain, Followed, HardwareLevel,
        PcmFormat, Representation, VolumeWrite,
    },
    output::volume::step,
    stream::{AlsaBuffer, AlsaIo, AlsaPeriod, Config, VolumeMode},
};

/// A PCM configuration as ALSA applied it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OpenedOutput {
    /// The frame rate the PCM plays.
    pub(super) rate: u32,
    /// The sample format the PCM was configured in, the first of the candidates it took.
    pub(super) representation: Representation,
    /// A `hw` PCM, with no plugin in between.
    pub(super) hardware: bool,
    /// Memory-mapped transfer, rather than read/write.
    pub(super) mmap: bool,
    /// The buffer size ALSA applied, in frames.
    pub(super) buffer_frames: u64,
    /// The period size ALSA applied, in frames.
    pub(super) period_frames: u64,
    /// Card reported by `snd_pcm_info`.
    pub(super) card: i32,
}

/// Format code of the shim for `f`, if the shim can open it.
pub(super) fn format_code(f: Representation) -> Option<u32> {
    Some(match f {
        Representation::Pcm(f) => match f {
            PcmFormat::S32Le => 1,
            PcmFormat::S24In32Le => 2,
            PcmFormat::S24PackedLe => 3,
            PcmFormat::S16Le => 4,
            _ => return None,
        },
        Representation::Dsd(f) => match f {
            DsdFormat::U8 => 5,
            DsdFormat::U16Le => 6,
            DsdFormat::U16Be => 7,
            DsdFormat::U32Le => 8,
            DsdFormat::U32Be => 9,
            DsdFormat::DopS32LeftLe => 10,
            DsdFormat::Dop24In32Le => 11,
            DsdFormat::DopPacked24Le => 12,
            _ => return None,
        },
    })
}
/// The snd_pcm_format_name of the ALSA format the shim opens for `f`.
pub(super) fn format_name(f: Representation) -> &'static str {
    match format_code(f) {
        Some(1 | 10) => "S32_LE",
        Some(2 | 11) => "S24_LE",
        Some(3 | 12) => "S24_3LE",
        Some(4) => "S16_LE",
        Some(5) => "DSD_U8",
        Some(6) => "DSD_U16_LE",
        Some(7) => "DSD_U16_BE",
        Some(8) => "DSD_U32_LE",
        Some(9) => "DSD_U32_BE",
        _ => "UNKNOWN",
    }
}
/// The PCM name of `config`: its device, or `default`.
pub(super) fn device_name(config: &Config) -> &str {
    config.device.as_deref().unwrap_or("default")
}

/// What a stream plays, as the PCM/DSD bridge compares the streams before and after a
/// format change: its frame rate and its bitstream mode, PCM counting as DoP.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Played {
    pub(super) rate: u32,
    pub(super) mode: BitstreamMode,
}
impl Played {
    pub(super) fn of(rate: u32, representation: Representation) -> Self {
        Self {
            rate,
            mode: match representation {
                // PCM and DoP are compatible in R2's reopen predicate; distinct native
                // formats are not compatible with each other.
                Representation::Pcm(_) => BitstreamMode::Dop,
                Representation::Dsd(d) => d.mode(),
            },
        }
    }
}

pub(super) struct Device {
    pub(super) pcm: sys::Pcm,
    pub(super) opened: OpenedOutput,
}
impl Device {
    fn pcm(config: &Config, rate: u32, format: Representation) -> Result<sys::Pcm, Error> {
        let (time, buffer) = match config.alsa_buffer {
            AlsaBuffer::Milliseconds(n) => (true, u64::from(n)),
            AlsaBuffer::Frames(n) => (false, n),
        };
        let (count, period) = match config.alsa_period {
            AlsaPeriod::Count(n) => (true, u64::from(n)),
            AlsaPeriod::Frames(n) => (false, n),
        };
        sys::Pcm::open(
            device_name(config),
            rate,
            format_code(format).ok_or(Error::InvalidInput)?,
            match config.alsa_io {
                AlsaIo::Auto => 0,
                AlsaIo::Rw => 1,
                AlsaIo::Mmap => 2,
            },
            config.access == Access::Exclusive,
            time,
            buffer,
            count,
            period,
        )
        .map_err(Error::Native)
    }
    /// The PCM in `wanted`, or without it in the PCM format of `config`, or else the first of
    /// S32, S24, S24_3 and S16 that opens.
    fn configured(
        config: &Config,
        rate: u32,
        wanted: Option<Representation>,
    ) -> Result<(sys::Pcm, Representation), Error> {
        if let Some(format) = wanted.or(config.pcm.map(Representation::Pcm)) {
            return Self::pcm(config, rate, format).map(|p| (p, format));
        }
        let mut last = Error::InvalidInput;
        for f in [
            PcmFormat::S32Le,
            PcmFormat::S24In32Le,
            PcmFormat::S24PackedLe,
            PcmFormat::S16Le,
        ] {
            let format = Representation::Pcm(f);
            match Self::pcm(config, rate, format) {
                Ok(p) => return Ok((p, format)),
                // Contended device: a lower format is not an offer.
                Err(e) if e == Error::Native(-libc::EBUSY) => return Err(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
    /// Opens the PCM of `config` at `rate` in `wanted`, or in the first PCM format that
    /// opens. `previous` is what the stream closed for a format change played.
    pub(super) fn open(
        config: &Config,
        rate: u32,
        wanted: Option<Representation>,
        previous: Option<Played>,
    ) -> Result<Self, Error> {
        let played = Played::of(
            rate,
            wanted.unwrap_or(Representation::Pcm(PcmFormat::S32Le)),
        );
        if config.alsa_pcm_bridge
            && previous.is_some_and(|old| old.rate == played.rate && old.mode != played.mode)
        {
            // The preliminary opens of the workarounds are best effort: their handle is
            // dropped and only the final open decides the outcome.
            drop(Self::configured(config, 44100, None));
        }
        if config.alsa_double_open {
            drop(Self::configured(config, rate, wanted));
        }
        let (pcm, representation) = Self::configured(config, rate, wanted)?;
        let o = pcm.observed;
        // The open sets no mixer: `open_mixers` does it for playback.
        let opened = OpenedOutput {
            rate: o.rate,
            representation,
            hardware: o.hardware != 0,
            mmap: o.mmap != 0,
            buffer_frames: o.buffer,
            period_frames: o.period,
            card: o.card,
        };
        let device = Self { pcm, opened };
        // The open tells the card of the -V control, which then stays open.
        if config.volume == VolumeMode::Hardware
            && let Some(mixer) = &config.mixer
        {
            CONTROL.attach(&device.mixer_device(config), mixer);
        }
        Ok(device)
    }
    /// The mixer device of the card of the opened PCM.
    fn mixer_device(&self, config: &Config) -> String {
        if self.opened.card >= 0 {
            format!("hw:{}", self.opened.card)
        } else {
            device_name(config).to_owned()
        }
    }
    /// At every open the DAC goes to full gain: every playback control of the
    /// card, except the -V one, goes to 0 dB (its maximum without 0 dB in range)
    /// with its switch on. Failures are logged and playback proceeds.
    pub(super) fn open_mixers(&self, config: &Config) {
        let device = self.mixer_device(config);
        let volume = config.mixer.as_ref();
        match sys::list(Some(&device)) {
            Ok(controls) => {
                for (name, _, index) in controls {
                    if volume.is_some_and(|m| m.name == name && m.index == index) {
                        continue;
                    }
                    if let Some(mut mixer) = Mixer::open(&device, &name, index) {
                        let i = mixer.native.info;
                        let value = if i.db == 0 {
                            i.raw_max
                        } else if i.db_min <= 0 && i.db_max >= 0 {
                            0
                        } else {
                            i.db_max
                        };
                        let db = if i.db == 0 { 0.0 } else { value as f64 / 100.0 };
                        let level = sys::Levels {
                            lowest: value,
                            highest: value,
                        };
                        let _ = mixer.write([level; 2], [db; 2]);
                    }
                }
            }
            Err(e) => log_error!("mixer error {}: {}", device, sys::strerror(e)),
        }
    }
}
pub(super) struct Mixer {
    native: sys::Mixer,
    /// The mixer device the control belongs to.
    device: String,
    name: String,
    index: u32,
    /// What the control held at the last read, the baseline that tells a change
    /// made outside the player from the player's own writes.
    held: Option<sys::Readback>,
    /// Cleared when the events of the control can no longer be read.
    following: bool,
}
impl Mixer {
    pub(super) fn open(device: &str, name: &str, index: u32) -> Option<Self> {
        match sys::Mixer::open(device, name, index) {
            Ok(native) => Some(Self {
                native,
                device: device.to_owned(),
                name: name.to_owned(),
                index,
                held: None,
                following: true,
            }),
            Err(e) if e == -libc::ENOENT => {
                log_error!("error find selem {}", name);
                None
            }
            Err(e) => {
                log_error!("mixer error {}: {}", device, sys::strerror(e));
                None
            }
        }
    }
    /// As R2's set_volume with a mixer control: the control takes the level of
    /// each gain and the switch stays on; a mono control takes the louder
    /// channel. Returns what the write left on the control.
    pub(super) fn set_volume(&mut self, left: FixedGain, right: FixedGain) -> VolumeWrite {
        let (values, dbs) = levels(self.native.info, [left, right]);
        let (readback, refused) = self.write(values, dbs);
        self.held = readback.or(self.held);
        VolumeWrite {
            level: readback.and_then(|readback| self.level(readback)),
            refused,
        }
    }
    /// The level the control holds, read without writing.
    pub(super) fn read_volume(&mut self) -> Option<HardwareLevel> {
        match self.native.get() {
            Ok(readback) => self.level(readback),
            Err(e) => {
                log_error!("error reading {} volume: {}", self.name, sys::strerror(e));
                None
            }
        }
    }
    /// Whether this is the control `mixer` of `device`, with its events still read.
    pub(super) fn follows(&self, device: &str, mixer: &crate::stream::Mixer) -> bool {
        self.following
            && self.device == device
            && self.name == mixer.name
            && self.index == mixer.index
    }
    /// Handles the events of the control and returns what the player adopts
    /// when the control holds a level other than the last one read: a change
    /// made outside the player. The first call after the open only takes the
    /// level as the baseline.
    pub(super) fn follow(&mut self) -> Option<Followed> {
        if !self.following {
            return None;
        }
        let events = self
            .native
            .events()
            .and_then(|events| {
                if events || self.held.is_none() {
                    self.native.get().map(Some)
                } else {
                    Ok(None)
                }
            })
            .inspect_err(|&e| {
                self.following = false;
                log_error!(
                    "{} volume changes no longer followed: {}",
                    self.name,
                    sys::strerror(e)
                );
            });
        let readback = events.ok()??;
        let previous = self.held.replace(readback)?;
        if (readback.raw, readback.muted) == (previous.raw, previous.muted) {
            return None;
        }
        let i = self.native.info;
        let followed = self.followed(readback)?;
        let gains = [followed.left, followed.right];
        if i.db != 0 {
            log_info!(
                "{} changed outside the player: left {:.2} dB right {:.2} dB{} -> volume {:.2}/{:.2} dB",
                self.name,
                readback.level[0] as f64 / 100.0,
                readback.level[1] as f64 / 100.0,
                if readback.muted { " muted" } else { "" },
                gains[0].decibels(),
                gains[1].decibels()
            );
        } else {
            log_info!(
                "{} changed outside the player: left {} right {} of [{}..{}]{} -> volume {:.2}/{:.2} dB",
                self.name,
                readback.level[0],
                readback.level[1],
                i.raw_min,
                i.raw_max,
                if readback.muted { " muted" } else { "" },
                gains[0].decibels(),
                gains[1].decibels()
            );
        }
        Some(followed)
    }
    /// What the player adopts for the level the control holds now, which becomes
    /// the baseline of the changes followed.
    pub(super) fn current(&mut self) -> Option<Followed> {
        let readback = self
            .native
            .get()
            .inspect_err(|&e| {
                log_error!("error reading {} volume: {}", self.name, sys::strerror(e))
            })
            .ok()?;
        self.held = Some(readback);
        self.followed(readback)
    }
    /// The gains the player adopts for `readback`, never above it.
    fn followed(&self, readback: sys::Readback) -> Option<Followed> {
        let gains = gains(self.native.info, readback);
        let (minimum_centi_db, maximum_centi_db) = range(self.native.info);
        Some(Followed {
            left: gains[0],
            right: gains[1],
            level: self.level(readback)?,
            minimum_centi_db,
            maximum_centi_db,
        })
    }
    fn level(&self, readback: sys::Readback) -> Option<HardwareLevel> {
        let i = self.native.info;
        let [left, right] = readback.level.map(|value| i32::try_from(value).ok());
        let (left, right, muted) = (left?, right?, readback.muted);
        Some(if i.db != 0 {
            HardwareLevel::Decibels {
                left: Some(left),
                right: Some(right),
                muted,
            }
        } else {
            HardwareLevel::Steps {
                left,
                right,
                minimum: i32::try_from(i.raw_min).ok()?,
                maximum: i32::try_from(i.raw_max).ok()?,
                muted,
            }
        })
    }
    /// The readback, or `None` when it failed, and whether the write was rejected,
    /// which is logged.
    fn write(&mut self, values: [sys::Levels; 2], dbs: [f64; 2]) -> (Option<sys::Readback>, bool) {
        let (read, written) = self.native.set(values);
        if let Err(e) = written {
            log_error!("error setting {} volume: {}", self.name, sys::strerror(e));
        }
        let refused = written.is_err();
        let readback = read
            .inspect_err(|&e| {
                log_error!("error reading {} volume: {}", self.name, sys::strerror(e))
            })
            .ok();
        if let Some(readback) = readback {
            log_debug!(
                "{} left: {:3.1}dB -> {} right: {:3.1}dB -> {}",
                self.name,
                dbs[0],
                readback.level[0],
                dbs[1],
                readback.level[1]
            );
        }
        (readback, refused)
    }
}
/// What [`Mixer::set_volume`] asks the control for `gains`, and their dB: on a control with a dB
/// scale the hundredths of a dB each gain stands for, or the next one above when there are none;
/// otherwise the step that takes it.
fn levels(i: sys::MixerInfo, gains: [FixedGain; 2]) -> ([sys::Levels; 2], [f64; 2]) {
    let mut gains = gains.map(FixedGain::raw);
    if i.stereo == 0 {
        gains = [gains[0].max(gains[1]); 2];
    }
    let gains = gains.map(FixedGain::from_raw);
    let values = gains.map(|gain| {
        if i.db != 0 {
            let levels = gain.levels();
            let (minimum, maximum) = (i.db_min as f64, i.db_max as f64);
            let lowest = (levels.start * 100.0).ceil().clamp(minimum, maximum);
            sys::Levels {
                lowest: lowest as i64,
                highest: ((levels.end * 100.0).ceil() - 1.0).max(lowest) as i64,
            }
        } else {
            let step = step(gain, i.raw_min, i.raw_max, |step| step_db(i, step));
            sys::Levels {
                lowest: step,
                highest: step,
            }
        }
    });
    (values, gains.map(FixedGain::decibels))
}
/// The dB of a step of a control without a dB scale, whose steps spread over the 72 dB below
/// 0 dB.
fn step_db(i: sys::MixerInfo, step: i64) -> f64 {
    if i.raw_max > i.raw_min {
        72.0 * (step - i.raw_min) as f64 / (i.raw_max - i.raw_min) as f64 - 72.0
    } else {
        0.0
    }
}
/// The gains a control holding `readback` stands for, the inverse of
/// [`levels`]: writing them sets a step on the same level, never a higher one. At
/// most unity: 0 when muted or below the lowest gain Q16.16 holds.
fn gains(i: sys::MixerInfo, readback: sys::Readback) -> [FixedGain; 2] {
    readback.level.map(|value| {
        if readback.muted {
            return FixedGain::ZERO;
        }
        let db = if i.db != 0 {
            value as f64 / 100.0
        } else {
            step_db(i, value)
        };
        FixedGain::from_raw(
            (f64::from(FixedGain::UNITY.raw()) * 10f64.powf(db / 20.0))
                .floor()
                .clamp(0.0, f64::from(FixedGain::UNITY.raw())) as i32,
        )
    })
}

/// The range in hundredths of a dB a player maps its neutral volume onto: the dB range of a
/// control with a dB scale, or the 72 dB below 0 dB that [`gains`] spreads the steps of a
/// control without one over. It runs from at least -96 dB, the lowest level a 16.16 gain tells
/// apart from mute, to at most 0 dB.
fn range(i: sys::MixerInfo) -> (i32, i32) {
    let (bottom, top) = if i.db != 0 {
        (i.db_min, i.db_max)
    } else {
        (-7_200, 0)
    };
    let top = top.clamp(-9_600, 0);
    (bottom.clamp(-9_600, top) as i32, top as i32)
}

/// PCM names with their description.
pub(crate) fn list_devices() -> Result<Vec<(String, String)>, Error> {
    sys::list(None)
        .map(|v| v.into_iter().map(|(n, d, _)| (n, d)).collect())
        .map_err(Error::Native)
}
/// Playback mixer controls of `device`, with their index.
pub(crate) fn list_mixers(device: &str) -> Result<Vec<(String, u32)>, Error> {
    sys::list(Some(device))
        .map(|v| v.into_iter().map(|(n, _, i)| (n, i)).collect())
        .map_err(Error::Native)
}

/// What PCM `device` takes in stereo, read in one open that installs no
/// configuration: its PCM samples, native DSD words and the DoP its PCM can
/// carry. Only a `hw` PCM opens for exclusive access, so a plugin PCM holds its
/// supports for shared access. The hardware volume is the `mixer` control of `-V` on
/// the card of the PCM.
pub(crate) fn query_device(
    device: &str,
    mixer: Option<&crate::stream::Mixer>,
) -> Result<DeviceQuery, Error> {
    use crate::format::{
        Capabilities, DsdWord as W, NativeDsdSupport, PcmFormat as S, PcmSupport, RateRange,
    };
    const SAMPLES: [S; 8] = [
        S::S16Le,
        S::S16Be,
        S::S24PackedLe,
        S::S24PackedBe,
        S::S24In32Le,
        S::S32Le,
        S::S32Be,
        S::F32Le,
    ];
    const WORDS: [W; 5] = [W::U8, W::U16Le, W::U16Be, W::U32Le, W::U32Be];
    let pcm_rates: Vec<u32> = super::super::query_rates().collect();
    let dsd_rates = super::super::DSD_BIT_RATES;
    let query = sys::query(device, &pcm_rates, &dsd_rates).map_err(Error::Native)?;
    let access = (query.hardware == 0).then_some(Access::Shared);
    let pick = |mask: u32, rates: &[u32]| -> Vec<u32> {
        rates
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, rate)| *rate)
            .collect()
    };
    let pcm: Vec<PcmSupport> = SAMPLES
        .iter()
        .enumerate()
        .filter(|(index, _)| query.rate_max[*index] > 0)
        .map(|(index, sample)| PcmSupport {
            sample: *sample,
            access,
            rates_hz: pick(query.rates[index], &pcm_rates),
            range: Some(RateRange {
                min_hz: query.rate_min[index].max(1),
                max_hz: query.rate_max[index],
            }),
        })
        .collect();
    let native_dsd = WORDS
        .iter()
        .enumerate()
        .map(|(index, word)| (*word, pick(query.rates[SAMPLES.len() + index], &dsd_rates)))
        .filter(|(_, bit_rates_hz)| !bit_rates_hz.is_empty())
        .map(|(word, bit_rates_hz)| NativeDsdSupport {
            word,
            access,
            bit_rates_hz,
        })
        .collect();
    let dop = super::super::dop_over(&pcm);
    let card_name = sys::text(&query.card_name);
    let pcm_name = sys::text(&query.pcm_name);
    let control_device = if query.card >= 0 {
        format!("hw:{}", query.card)
    } else {
        device.to_owned()
    };
    let hardware_volume = mixer.is_some_and(|mixer| {
        sys::list(Some(&control_device)).is_ok_and(|controls| {
            controls
                .iter()
                .any(|(name, _, index)| *name == mixer.name && *index == mixer.index)
        })
    });
    Ok(DeviceQuery {
        id: None,
        name: [card_name, pcm_name]
            .into_iter()
            .find(|name| !name.trim().is_empty()),
        capabilities: Capabilities {
            pcm,
            native_dsd,
            dop,
        },
        hardware_volume,
        hardware_volume_min_db: None,
        hardware_volume_max_db: None,
    })
}

#[cfg(test)]
mod tests {
    use super::{gains, levels, range, step_db, sys};

    fn readback(level: i64, muted: bool) -> sys::Readback {
        sys::Readback {
            level: [level; 2],
            raw: [level; 2],
            muted,
        }
    }

    /// Writing the gains adopted from a level asks for that level, never for a higher one.
    #[test]
    fn adopted_gains_never_raise_the_control() {
        let decibels = |db_min, db_max| sys::MixerInfo {
            raw_min: 0,
            raw_max: 255,
            db_min,
            db_max,
            db: 1,
            stereo: 1,
        };
        for info in [decibels(-12_750, 0), decibels(-6_000, 600)] {
            for level in info.db_min..=info.db_max {
                let adopted = gains(info, readback(level, false));
                assert!(adopted.iter().all(|g| (0..=65_536).contains(&g.raw())));
                let (values, _) = levels(info, adopted);
                assert!(
                    values.iter().all(|v| v.lowest <= level),
                    "{level} -> {values:?}"
                );
                if adopted[0].raw() > 0 && level <= 0 {
                    assert!(
                        values.iter().all(|v| v.highest >= level),
                        "{level} -> {values:?}"
                    );
                }
            }
        }
        for (raw_min, raw_max) in [(0, 100), (0, 255), (-50, 37)] {
            let info = sys::MixerInfo {
                raw_min,
                raw_max,
                ..Default::default()
            };
            for level in raw_min..=raw_max {
                let adopted = gains(info, readback(level, false));
                let (values, _) = levels(info, adopted);
                assert!(values.iter().all(|v| v.lowest <= level));
                // Several steps on the level of one gain go to the lowest of them.
                if level == raw_min || step_db(info, level - 1) < adopted[0].levels().start {
                    assert!(
                        values.iter().all(|v| v.lowest == level),
                        "{level} -> {values:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_muted_control_is_adopted_as_volume_zero() {
        let info = sys::MixerInfo {
            raw_max: 100,
            ..Default::default()
        };
        let adopted = gains(info, readback(80, true));
        assert!(adopted.iter().all(|g| g.raw() == 0));
    }

    /// A dB control reports its dB range, from -96 dB to 0 dB at most.
    #[test]
    fn a_db_control_reports_its_range() {
        let decibels = |db_min, db_max| sys::MixerInfo {
            raw_max: 255,
            db_min,
            db_max,
            db: 1,
            stereo: 1,
            ..Default::default()
        };
        assert_eq!(range(decibels(-6_000, 0)), (-6_000, 0));
        assert_eq!(range(decibels(-12_750, 0)), (-9_600, 0));
        assert_eq!(range(decibels(-6_000, 600)), (-6_000, 0));
    }

    /// A control without a dB scale reports the 72 dB its steps are spread over.
    #[test]
    fn a_steps_control_reports_72_db() {
        let info = sys::MixerInfo {
            raw_min: -50,
            raw_max: 37,
            ..Default::default()
        };
        assert_eq!(range(info), (-7_200, 0));
    }
}
