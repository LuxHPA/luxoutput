// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! ASIO configuration, the sample types the output accepts, and the driver query.
use super::Error;
use crate::{
    format::{
        BitstreamMode, Capabilities, DeviceQuery, DsdFormat, DsdWord, NativeDsdSupport, PcmFormat,
        Representation,
    },
    stream::VolumeMode,
};

/// ASIO output settings, from the configuration of the library.
#[derive(Clone, Debug)]
pub(crate) struct Config {
    /// Driver CLSID as written in the registry, braces included.
    pub(crate) clsid: String,
    /// Name or ID of the WASAPI render endpoint whose IAudioEndpointVolume sets the
    /// hardware volume; audio still goes to the driver. Set exactly when the volume is
    /// hardware.
    pub(crate) volume_endpoint: Option<String>,
    /// DSD of `-D`: DoP, or native DSD in 32-bit words.
    pub(crate) dsd_mode: BitstreamMode,
    /// The buffering latency asked, as R2's `-a`; zero takes the default high latency of
    /// R2's PortAudio, the largest buffer of the driver.
    pub(crate) latency: std::time::Duration,
}
/// Whether `s` has the `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` form.
pub(crate) fn valid_clsid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && (1..37).all(|i| {
            if [9, 14, 19, 24].contains(&i) {
                b[i] == b'-'
            } else {
                b[i].is_ascii_hexdigit()
            }
        })
}
impl Config {
    /// The ASIO settings of `config`, validated. A DSD format of `-D` other than DoP
    /// selects native DSD, which the driver takes as eight bits per byte in 32-bit words.
    pub(crate) fn new(config: &crate::stream::Config) -> Result<Self, Error> {
        let result = Self {
            clsid: config.device.clone().unwrap_or_default(),
            volume_endpoint: config.mixer.as_ref().map(|m| m.name.clone()),
            dsd_mode: match config.dsd {
                Some(format) if format.mode() != BitstreamMode::Dop => BitstreamMode::Native32,
                _ => BitstreamMode::Dop,
            },
            latency: config.latency.unwrap_or_default(),
        };
        if !valid_clsid(&result.clsid)
            || (config.volume == VolumeMode::Hardware) != result.volume_endpoint.is_some()
            || result
                .volume_endpoint
                .as_ref()
                .is_some_and(|e| e.is_empty() || e.contains('\0'))
            || u32::try_from(result.latency.as_micros()).is_err()
        {
            return Err(Error::InvalidInput);
        }
        Ok(result)
    }
}
/// What an open asks of the driver: PCM, or DSD in a mode, at a rate in frames of the ring.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Binding {
    Pcm(u32),
    /// DSD in `mode` at `rate` frames per second: the DoP carrier rate, or the rate of
    /// 32-bit words for native DSD.
    Dsd {
        mode: BitstreamMode,
        rate: u32,
    },
}
impl Binding {
    /// Whether the driver plays native DSD, which it counts in bits and bytes.
    pub(crate) fn native_dsd(self) -> bool {
        matches!(
            self,
            Self::Dsd {
                mode: BitstreamMode::Native32,
                ..
            }
        )
    }
    /// The rate the driver is set to: the frame rate, or the DSD bit rate per channel for
    /// native DSD.
    pub(crate) fn driver_rate(self) -> Option<u32> {
        match self {
            Self::Pcm(rate) => Some(rate),
            Self::Dsd {
                mode: BitstreamMode::Native32,
                rate,
            } => rate.checked_mul(32),
            Self::Dsd { rate, .. } => Some(rate),
        }
    }
}
/// A driver configuration as it opened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OpenedOutput {
    pub(crate) binding: Binding,
    pub(crate) representation: Representation,
    /// Frames of the ring: PCM or DoP samples, or 32-bit words per channel for native DSD.
    pub(crate) buffer_frames: u32,
    /// Output latency the driver reports, in frames of the ring.
    pub(crate) output_latency_frames: u32,
}
/// The `ASIOSampleType` values the player reads.
pub(super) mod sample_type {
    pub(crate) const INT16_MSB: i32 = 0;
    pub(crate) const INT24_MSB: i32 = 1;
    pub(crate) const INT32_MSB: i32 = 2;
    pub(crate) const INT16_LSB: i32 = 16;
    pub(crate) const INT24_LSB: i32 = 17;
    pub(crate) const INT32_LSB: i32 = 18;
    pub(crate) const INT32_LSB24: i32 = 27;
    pub(crate) const DSD_INT8_LSB1: i32 = 32;
    pub(crate) const DSD_INT8_MSB1: i32 = 33;
}
/// Storage for an `ASIOSampleType` under `binding`.
pub(super) fn representation(sample_type: i32, binding: Binding) -> Result<Representation, Error> {
    use DsdFormat as D;
    use PcmFormat as P;
    use Representation as R;
    use sample_type::*;
    match binding {
        Binding::Pcm(_) => Ok(R::Pcm(match sample_type {
            INT16_MSB => P::S16Be,
            INT24_MSB => P::S24PackedBe,
            INT32_MSB => P::S32Be,
            INT16_LSB => P::S16Le,
            INT24_LSB => P::S24PackedLe,
            INT32_LSB => P::S32Le,
            INT32_LSB24 => P::S24In32Le,
            _ => return Err(Error::Unsupported),
        })),
        Binding::Dsd { mode, .. } => match (mode, sample_type) {
            (BitstreamMode::Native32, DSD_INT8_LSB1) => Ok(R::Dsd(D::U32BeLsb)),
            (BitstreamMode::Native32, DSD_INT8_MSB1) => Ok(R::Dsd(D::U32Be)),
            (BitstreamMode::Dop, INT24_MSB) => Ok(R::Dsd(D::DopPacked24Be)),
            (BitstreamMode::Dop, INT32_MSB) => Ok(R::Dsd(D::DopS32LeftBe)),
            (BitstreamMode::Dop, INT24_LSB) => Ok(R::Dsd(D::DopPacked24Le)),
            (BitstreamMode::Dop, INT32_LSB) => Ok(R::Dsd(D::DopS32LeftLe)),
            (BitstreamMode::Dop, INT32_LSB24) => Ok(R::Dsd(D::Dop24In32Le)),
            _ => Err(Error::Unsupported),
        },
    }
}

/// What the driver of `config` opens in stereo, in a COM apartment of this
/// call while no output has the driver open. PCM as R2 finds it: the driver
/// opened at each standard rate, buffers created, and released without
/// starting. DSD in the configured mode: native DSD at each DSD bit rate the
/// driver takes in DSD mode, read from an instance of its own without
/// buffers, or the DoP its PCM can carry. The hardware volume is the WASAPI
/// endpoint of `-V`.
pub(crate) fn query_device(config: &crate::stream::Config) -> Result<DeviceQuery, Error> {
    let config = Config::new(config)?;
    let apartment = std::rc::Rc::new(super::sys::Apartment::new()?);
    let pcm = super::super::opened_rates(None, |rate| {
        match super::sys::open_and_close(&apartment, &config, Binding::Pcm(rate))?.representation {
            Representation::Pcm(format) => Ok(format),
            Representation::Dsd(_) => Err(Error::Unsupported),
        }
    })?;
    let native = config.dsd_mode == BitstreamMode::Native32;
    let dsd_rates: &[u32] = if native {
        &super::super::DSD_BIT_RATES
    } else {
        &[]
    };
    let query = super::sys::query(&apartment, &config.clsid, dsd_rates)?;
    let bit_rates_hz: Vec<u32> = dsd_rates
        .iter()
        .enumerate()
        .filter(|(index, _)| query.dsd_rates & (1 << index) != 0)
        .map(|(_, rate)| *rate)
        .collect();
    // The open stores both bit orders as 32-bit words, bytes in time order.
    let native_dsd = (matches!(
        query.dsd_type,
        sample_type::DSD_INT8_LSB1 | sample_type::DSD_INT8_MSB1
    ) && !bit_rates_hz.is_empty())
    .then_some(NativeDsdSupport {
        word: DsdWord::U32Be,
        access: None,
        bit_rates_hz,
    })
    .into_iter()
    .collect();
    let dop = if native {
        Vec::new()
    } else {
        super::super::dop_over(&pcm)
    };
    let name = query.name();
    Ok(DeviceQuery {
        id: None,
        name: (!name.trim().is_empty()).then_some(name),
        capabilities: Capabilities {
            pcm,
            native_dsd,
            dop,
        },
        hardware_volume: config.volume_endpoint.as_deref().is_some_and(|selector| {
            super::super::wasapi::resolve_volume_endpoint(selector).is_ok()
        }),
        hardware_volume_min_db: None,
        hardware_volume_max_db: None,
    })
}
