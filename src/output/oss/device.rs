// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Opens and configures a sound(4) channel, reading back every value the driver applied, and
//! qualifies the hardware volume of a uaudio(4) unit.
use super::{Error, sys};
use crate::{
    events::log_error,
    format::{
        Access, Capabilities, DeviceQuery, DsdFormat, FixedGain, HardwareLevel, PcmFormat,
        PcmSupport, Representation, VolumeError,
    },
    stream::{Config, Latency, Opened, Request, VolumeMode},
};

/// An open channel and what the driver applied.
pub(super) struct Device {
    pub(super) dsp: sys::Dsp,
    /// `/dev/dsp` or `/dev/dspN`.
    pub(super) path: String,
    pub(super) opened: Opened,
}
impl Device {
    pub(super) fn open(config: &Config, request: Request) -> Result<Self, Error> {
        let path = device_path(config)?;
        let (unit, vchans, direct) = endpoint(path)?;
        // With vchans or feeders active the bytes do not reach the DAC unchanged.
        if !direct && (config.access == Access::Exclusive || !request.pcm) {
            return Err(Error::NotBitPerfect { unit });
        }
        // Virtual channels are mixed at play.vchanrate: a shared channel plays at that rate
        // only, read before the open so that the refusal names it.
        if vchans > 0 {
            let mixed = sys::sysctl_int(&format!("dev.pcm.{unit}.play.vchanrate"))
                .map_err(Error::Native)
                .and_then(|n| u32::try_from(n).map_err(|_| Error::InvalidInput))?;
            if mixed != request.rate {
                return Err(Error::VchanRate(mixed));
            }
        }
        let formats = match request.representation {
            Some(Representation::Pcm(format)) => Some(format),
            _ => config.pcm,
        }
        .map_or(
            vec![PcmFormat::S32Le, PcmFormat::S24PackedLe, PcmFormat::S16Le],
            |format| vec![format],
        );
        let rate = i32::try_from(request.rate).map_err(|_| Error::InvalidInput)?;
        for format in formats {
            // AFMT_S24_LE on FreeBSD has 3 bytes per sample (sound.h, AFMT_BPS).
            let (wanted, dop) = match format {
                PcmFormat::S32Le => (sys::AFMT_S32_LE, Some(DsdFormat::DopS32LeftLe)),
                PcmFormat::S24PackedLe => (sys::AFMT_S24_LE, Some(DsdFormat::DopPacked24Le)),
                PcmFormat::S16Le => (sys::AFMT_S16_LE, None),
                _ => return Err(Error::InvalidInput),
            };
            // DoP travels in the same PCM container, with the marker in the high byte.
            let representation = match (request.pcm, dop) {
                (true, _) => Representation::Pcm(format),
                (false, Some(d)) => Representation::Dsd(d),
                (false, None) => continue,
            };
            let dsp = sys::Dsp::open(path).map_err(Error::Native)?;
            // The result is ignored, as in OSS 4: bit-perfect output depends on the sysctls.
            let _ = dsp.raw_mode();
            // SETFMT and SPEED silently fall back to the nearest value, so each one is read back.
            if dsp.formats().map_err(Error::Native)? & wanted == 0
                || dsp.set_format(wanted).map_err(Error::Native)? != wanted
                || dsp.set_channels(2).map_err(Error::Native)? != 2
                || dsp.set_speed(rate).map_err(Error::Native)? != rate
            {
                continue;
            }
            let stride = u64::from(format.sample_bytes()) * 2;
            let bytes = u64::from(config.oss_buffer_ms) * u64::from(request.rate) / 1000 * stride;
            // Four fragments, each the nearest power of two rounded up; the kernel realigns
            // it to the frame.
            let fragment = (bytes / 4).max(16).next_power_of_two();
            dsp.set_fragment(4, fragment.trailing_zeros())
                .map_err(Error::Native)?;
            let space = dsp.space().map_err(Error::Native)?;
            let fragsize = u64::try_from(space.fragsize).map_err(|_| Error::InvalidInput)?;
            let fragstotal = u64::try_from(space.fragstotal).map_err(|_| Error::InvalidInput)?;
            let total = fragsize
                .checked_mul(fragstotal)
                .ok_or(Error::InvalidInput)?;
            if fragsize < stride || total == 0 {
                return Err(Error::InvalidInput);
            }
            return Ok(Self {
                dsp,
                path: path.to_owned(),
                opened: Opened {
                    representation,
                    // Exclusive with play.vchans=0: the primary channel rejects other opens
                    // (EBUSY).
                    access: if vchans == 0 {
                        Access::Exclusive
                    } else {
                        Access::Shared
                    },
                    direct,
                    // In bit-perfect mode the channel runs at the hardware rate.
                    physical_rate: direct.then_some(request.rate),
                    hardware_volume: config.volume == VolumeMode::Hardware,
                    buffer_frames: total / stride,
                    period_frames: fragsize / stride,
                    latency: Latency::default(),
                },
            });
        }
        Err(Error::Rejected)
    }
}

/// The device of `config`, once checked to be `/dev/dsp` or `/dev/dspN` with a buffer of
/// 1..=1000 ms and a PCM format of 32, 24-packed or 16 bits.
fn device_path(config: &Config) -> Result<&str, Error> {
    let path = config.device.as_deref().unwrap_or("/dev/dsp");
    let unit = path.strip_prefix("/dev/dsp");
    if unit.is_none_or(|n| !n.bytes().all(|b| b.is_ascii_digit()) || n.len() > 3)
        || !(1..=1000).contains(&config.oss_buffer_ms)
        || config.pcm.is_some_and(|f| {
            !matches!(
                f,
                PcmFormat::S32Le | PcmFormat::S24PackedLe | PcmFormat::S16Le
            )
        })
    {
        return Err(Error::InvalidInput);
    }
    Ok(path)
}

/// The pcm(4) unit of `path` (`/dev/dspN`, or hw.snd.default_unit for `/dev/dsp`), its
/// play.vchans, and whether it is direct hardware: only with dev.pcm.N.bitperfect=1 and
/// play.vchans=0.
fn endpoint(path: &str) -> Result<(u32, i32, bool), Error> {
    let unit = match path.strip_prefix("/dev/dsp") {
        Some("") => sys::sysctl_int("hw.snd.default_unit")
            .map_err(Error::Native)
            .and_then(|n| u32::try_from(n).map_err(|_| Error::InvalidInput))?,
        Some(n) => n.parse().map_err(|_| Error::InvalidInput)?,
        None => return Err(Error::InvalidInput),
    };
    let bitperfect =
        sys::sysctl_int(&format!("dev.pcm.{unit}.bitperfect")).map_err(Error::Native)?;
    let vchans = sys::sysctl_int(&format!("dev.pcm.{unit}.play.vchans")).map_err(Error::Native)?;
    Ok((unit, vchans, bitperfect == 1 && vchans == 0))
}

/// What the unit of `config` takes in stereo, read in one open that plays nothing: S16,
/// packed S24 and S32 little-endian, each set in turn at every standard rate and kept where
/// SPEED reads back the requested rate. Only a bit-perfect unit carries DoP; sound(4) has no
/// native DSD.
pub(crate) fn query_device(config: &Config) -> Result<DeviceQuery, Error> {
    let path = device_path(config)?;
    let (unit, _, direct) = endpoint(path)?;
    let dsp = sys::Dsp::open(path).map_err(Error::Native)?;
    // As in an open for playback: the bit-perfect channel when the unit has one.
    let _ = dsp.raw_mode();
    let formats = dsp.formats().map_err(Error::Native)?;
    let mut pcm = Vec::new();
    for (sample, wanted) in [
        (PcmFormat::S16Le, sys::AFMT_S16_LE),
        (PcmFormat::S24PackedLe, sys::AFMT_S24_LE),
        (PcmFormat::S32Le, sys::AFMT_S32_LE),
    ] {
        if formats & wanted == 0
            || dsp.set_format(wanted).map_err(Error::Native)? != wanted
            || dsp.set_channels(2).map_err(Error::Native)? != 2
        {
            continue;
        }
        let mut rates_hz = Vec::new();
        for rate in super::super::query_rates() {
            let requested = i32::try_from(rate).map_err(|_| Error::InvalidInput)?;
            if dsp.set_speed(requested).map_err(Error::Native)? == requested {
                rates_hz.push(rate);
            }
        }
        if !rates_hz.is_empty() {
            pcm.push(PcmSupport {
                sample,
                access: None,
                rates_hz,
                range: None,
            });
        }
    }
    let dop = if direct {
        super::super::dop_over(&pcm)
    } else {
        Vec::new()
    };
    Ok(DeviceQuery {
        id: None,
        name: sys::sysctl_string(&format!("dev.pcm.{unit}.%desc"))
            .ok()
            .filter(|name| !name.trim().is_empty()),
        capabilities: Capabilities {
            pcm,
            native_dsd: Vec::new(),
            dop,
        },
        hardware_volume: HardwareVolume::offered(config),
        hardware_volume_min_db: None,
        hardware_volume_max_db: None,
    })
}

/// Hardware volume of a uaudio(4) unit whose USB Feature Unit sits under the OSS `pcm`
/// channel. In sys/dev/sound/pcm/mixer.c `vol` is the parent of `pcm` and the driver receives
/// `pcm * vol / 100`; uaudio.c turns that OSS level E into the raw control value
/// `E * (max - min) / 100 + min`, in 1/256 dB. With `pcm` at 100 the player drives `vol`,
/// which reaches the control unchanged, so 100 is the control's maximum. The USB mute, read
/// from `dev.pcm.N.mixer.mute_K.val`, is left to the user.
pub(super) struct HardwareVolume {
    mixer: sys::Mixer,
    minimum: i32,
    maximum: i32,
    /// The sysctl node of the Feature Unit mute, when there is exactly one; read only.
    mute: Option<String>,
}
impl HardwareVolume {
    /// Sets `pcm` to 100, with `vol` holding the level heard, and qualifies the unit: its
    /// mixer has `vol` and `pcm`, and exactly one Feature Unit volume holds the raw value of
    /// the current `vol` level. Opened before the playback descriptor, whose software volume
    /// would otherwise take the `pcm` write.
    pub(super) fn open(config: &Config) -> Result<Self, VolumeError> {
        let (unit, mixer) = Self::mixer(config)?;
        let pcm = mixer
            .level(sys::SOUND_MIXER_PCM)
            .map_err(|_| VolumeError::Native)?;
        let vol = mixer
            .level(sys::SOUND_MIXER_VOLUME)
            .map_err(|_| VolumeError::Native)?;
        let heard =
            |shift: i32| ((vol >> shift & 0x7f) * (pcm >> shift & 0x7f) / 100).min(100) << shift;
        mixer
            .set_level(sys::SOUND_MIXER_VOLUME, heard(0) | heard(8))
            .map_err(|_| VolumeError::Native)?;
        mixer
            .set_level(sys::SOUND_MIXER_PCM, 100 | 100 << 8)
            .map_err(|_| VolumeError::Native)?;
        let (minimum, maximum) = Self::range(unit, &mixer)?;
        let read = |node: &str, leaf: &str| sys::sysctl_int(&format!("{node}.{leaf}")).ok();
        let mut mutes = (0..32)
            .map(|k| format!("dev.pcm.{unit}.mixer.mute_{k}"))
            .filter(|node| read(node, "min") == Some(0) && read(node, "max") == Some(1));
        let mute = match (mutes.next(), mutes.next()) {
            (Some(node), None) => Some(node),
            _ => None,
        };
        Ok(Self {
            mixer,
            minimum,
            maximum,
            mute,
        })
    }
    /// Whether the unit of `config` has the volume `open` qualifies, read without changing
    /// a level.
    pub(super) fn offered(config: &Config) -> bool {
        Self::mixer(config).is_ok_and(|(unit, mixer)| Self::range(unit, &mixer).is_ok())
    }
    /// The mixer of the unit of `config`, when it has `vol` and `pcm`.
    fn mixer(config: &Config) -> Result<(u32, sys::Mixer), VolumeError> {
        let (unit, ..) = device_path(config)
            .and_then(endpoint)
            .map_err(|_| VolumeError::Unavailable)?;
        let mixer = sys::Mixer::open(unit).map_err(|_| VolumeError::Unavailable)?;
        let wanted = 1 << sys::SOUND_MIXER_VOLUME | 1 << sys::SOUND_MIXER_PCM;
        if mixer.devices().map_err(|_| VolumeError::Native)? & wanted != wanted {
            return Err(VolumeError::Unavailable);
        }
        Ok((unit, mixer))
    }
    /// The raw range of the one Feature Unit volume that holds the raw value of the left level
    /// heard, `pcm * vol / 100`.
    fn range(unit: u32, mixer: &sys::Mixer) -> Result<(i32, i32), VolumeError> {
        let read_level = |device| {
            mixer
                .level(device)
                .map(|level| level & 0x7f)
                .map_err(|_| VolumeError::Native)
        };
        let level = (read_level(sys::SOUND_MIXER_VOLUME)? * read_level(sys::SOUND_MIXER_PCM)?
            / 100)
            .min(100);
        let read = |node: &str, leaf: &str| sys::sysctl_int(&format!("{node}.{leaf}")).ok();
        let mut volumes = (0..32)
            .flat_map(|k| {
                [
                    format!("dev.pcm.{unit}.mixer.vol_{k}"),
                    format!("dev.pcm.{unit}.mixer.vol_{k}_0"),
                ]
            })
            .filter_map(|node| {
                let (minimum, maximum) = (read(&node, "min")?, read(&node, "max")?);
                (minimum < maximum && read(&node, "val")? == raw_level(level, minimum, maximum))
                    .then_some((minimum, maximum))
            });
        let (Some(range), None) = (volumes.next(), volumes.next()) else {
            return Err(VolumeError::Unavailable);
        };
        Ok(range)
    }
    /// As R2 with a mixer control: gain 0 sets the minimum and any other gain goes to the OSS
    /// level whose raw value is nearest its dB, clamped to the range, each channel on its
    /// own. The USB mute stays as the user set it. Returns the levels read back from the
    /// mixer, and the mute.
    pub(super) fn apply(
        &self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<HardwareLevel, VolumeError> {
        let level = |gain: FixedGain| {
            let gain = gain.raw().max(0);
            if gain == 0 {
                return 0;
            }
            let target = 20.0 * (f64::from(gain) / 65536.0).log10() * 256.0;
            let span = f64::from(self.maximum - self.minimum);
            let estimate = (target - f64::from(self.minimum)) * 100.0 / span;
            let candidates =
                [estimate.floor(), estimate.ceil()].map(|e| e.clamp(0.0, 100.0) as i32);
            let distance =
                |e: i32| (f64::from(raw_level(e, self.minimum, self.maximum)) - target).abs();
            if distance(candidates[0]) <= distance(candidates[1]) {
                candidates[0]
            } else {
                candidates[1]
            }
        };
        let (left, right) = (level(left), level(right));
        if let Err(e) = self
            .mixer
            .set_level(sys::SOUND_MIXER_VOLUME, left | right << 8)
        {
            log_error!(
                "mixer vol {left}/{right}: {}; level read back unchanged",
                std::io::Error::from_raw_os_error(e)
            );
        }
        let muted = self.mute.as_ref().is_some_and(|node| {
            sys::sysctl_int(&format!("{node}.val")).is_ok_and(|held| held == 1)
        });
        let held = self
            .mixer
            .level(sys::SOUND_MIXER_VOLUME)
            .map_err(|_| VolumeError::Readback)?;
        let centi = |level: i32| {
            (f64::from(raw_level(level & 0x7f, self.minimum, self.maximum)) * 100.0 / 256.0).round()
                as i32
        };
        Ok(HardwareLevel::Decibels {
            left: Some(centi(held)),
            right: Some(centi(held >> 8)),
            muted,
        })
    }
}

/// The raw Feature Unit value uaudio.c writes for OSS level `level`.
fn raw_level(level: i32, minimum: i32, maximum: i32) -> i32 {
    (level * (maximum - minimum) / 100 + minimum).clamp(minimum, maximum)
}
