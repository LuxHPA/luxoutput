// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! WASAPI configuration, the stream open with its format fallback, and the device query.
use super::{Error, sys};
use crate::{
    format::{Access, Capabilities, DeviceQuery, DsdFormat, PcmFormat, Representation},
    stream::VolumeMode,
};
use std::time::Duration;

/// Render endpoint to open.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum Target {
    #[default]
    Default,
    /// Endpoint ID string.
    Id(String),
}
/// WASAPI output settings, from the configuration of the library.
#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub(crate) target: Target,
    pub(crate) access: Access,
    pub(crate) volume: VolumeMode,
    /// PCM sample format; `None` tries S32, S24 packed and S16 in this order.
    pub(crate) pcm: Option<PcmFormat>,
    /// Container for DoP, exclusive mode only: the one of `-D`, by default DoP in 32 bits.
    pub(crate) dop: DsdFormat,
    /// The latency asked on top of one device period, as R2's `-a`; zero asks one
    /// more default device period.
    pub(crate) latency: Duration,
}
impl Config {
    /// The WASAPI settings of `config`, validated.
    pub(crate) fn new(config: &crate::stream::Config) -> Result<Self, Error> {
        let result = Self {
            target: config.device.clone().map_or(Target::Default, Target::Id),
            access: config.access,
            volume: config.volume,
            pcm: config.pcm,
            dop: config.dsd.unwrap_or(DsdFormat::DopS32LeftLe),
            latency: config.latency.unwrap_or(Duration::ZERO),
        };
        if matches!(&result.target, Target::Id(id) if id.is_empty() || id.contains('\0'))
            || result.pcm.is_some_and(|p| {
                !matches!(
                    p,
                    PcmFormat::S16Le | PcmFormat::S24PackedLe | PcmFormat::S32Le
                )
            })
            || !matches!(
                result.dop,
                DsdFormat::DopS32LeftLe | DsdFormat::DopPacked24Le
            )
            || result.latency.as_nanos() / 100 > i64::MAX as u128
        {
            return Err(Error::InvalidInput);
        }
        Ok(result)
    }
}
/// Hardware volume range of the endpoint as declared, in real dB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VolumeOffer {
    pub(crate) minimum_db: f32,
    pub(crate) maximum_db: f32,
    pub(crate) step_db: f32,
    /// Real dB per endpoint unit: 1, or 256 for a driver that publishes its
    /// levels 256 times too small.
    pub(crate) endpoint_scale: f32,
    pub(crate) channels: u32,
    pub(crate) hardware_mute: bool,
}
/// A stream configuration as WASAPI initialized it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OpenedOutput {
    pub(crate) access: Access,
    pub(crate) rate: u32,
    pub(crate) representation: Representation,
    pub(crate) buffer_frames: u32,
    /// Frames of one default device period, at most the buffer.
    pub(crate) period_frames: u32,
}
/// The PCM formats an open tries, in this order.
const PCM_ORDER: [PcmFormat; 3] = [PcmFormat::S32Le, PcmFormat::S24PackedLe, PcmFormat::S16Le];

/// Opens a session at `rate` for `representation`: DoP in 32 bits or packed 24 bits in
/// exclusive mode only, or PCM, where `None` tries the formats in order.
pub(crate) fn open(
    apartment: &sys::Apartment,
    config: &Config,
    rate: u32,
    representation: Option<Representation>,
) -> Result<sys::Session, Error> {
    // Resolve the default endpoint once, so that the format fallback below
    // stays on one endpoint even if the default changes meanwhile.
    let mut resolved = config.clone();
    resolved.target = Target::Id(sys::resolve(apartment, &config.target)?);
    let config = &resolved;
    match representation {
        Some(Representation::Dsd(format))
            if config.access == Access::Exclusive
                && matches!(format, DsdFormat::DopS32LeftLe | DsdFormat::DopPacked24Le) =>
        {
            sys::Session::open(apartment, config, rate, Representation::Dsd(format))
        }
        Some(Representation::Dsd(_)) => Err(Error::InvalidInput),
        Some(Representation::Pcm(format)) if PCM_ORDER.contains(&format) => {
            sys::Session::open(apartment, config, rate, Representation::Pcm(format))
        }
        Some(Representation::Pcm(_)) => Err(Error::InvalidInput),
        None => {
            let mut last = Error::InvalidInput;
            for format in PCM_ORDER {
                if config.pcm.is_some_and(|f| f != format) {
                    continue;
                }
                match sys::Session::open(apartment, config, rate, Representation::Pcm(format)) {
                    Ok(s) => return Ok(s),
                    Err(e) if sys::unsupported_format(e) => last = e,
                    Err(e) => return Err(e),
                }
            }
            Err(last)
        }
    }
}

/// What the endpoint of `config` takes in stereo, found as R2 does: a stream
/// of the configured access opened at each standard rate in a COM apartment of
/// this call and released without starting, with the DoP the exclusive samples
/// can carry. With `-D` the DoP container is opened at each rate. WASAPI has no
/// native DSD. The hardware volume is the endpoint volume `-g hardware` drives.
pub(crate) fn query_device(config: &crate::stream::Config) -> Result<DeviceQuery, Error> {
    let dop = config.dsd.is_some();
    let config = Config::new(config)?;
    let apartment = sys::Apartment::new()?;
    // Every open goes to the endpoint the default names now.
    let id = sys::resolve(&apartment, &config.target)?;
    let mut resolved = config.clone();
    resolved.target = Target::Id(id.clone());
    let taken = |rate, representation| match open(&apartment, &resolved, rate, representation)?
        .opened
        .representation
    {
        Representation::Pcm(format) => Ok(format),
        Representation::Dsd(DsdFormat::DopS32LeftLe) => Ok(PcmFormat::S32Le),
        Representation::Dsd(DsdFormat::DopPacked24Le) => Ok(PcmFormat::S24PackedLe),
        Representation::Dsd(_) => Err(Error::InvalidInput),
    };
    let pcm = super::super::opened_rates(Some(config.access), |rate| taken(rate, None))?;
    // The DoP container may not open where the PCM sample did: with -D it is opened at
    // each rate.
    let dop = match (config.access, dop) {
        (Access::Shared, _) => Vec::new(),
        (Access::Exclusive, true) => super::super::opened_dop(&pcm, |rate| {
            taken(rate, Some(Representation::Dsd(config.dop)))
        }),
        (Access::Exclusive, false) => super::super::dop_over(&pcm),
    };
    Ok(DeviceQuery {
        name: sys::name(&apartment, &resolved.target),
        hardware_volume: sys::EndpointVolume::open(&resolved.target).is_ok(),
        id: Some(id),
        capabilities: Capabilities {
            pcm,
            native_dsd: Vec::new(),
            dop,
        },
        hardware_volume_min_db: None,
        hardware_volume_max_db: None,
    })
}
