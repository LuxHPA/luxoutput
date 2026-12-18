// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native outputs: one module per API (ALSA, CoreAudio, OSS, WASAPI, ASIO), the hardware
//! volume rules they share, and the listing, query and open that dispatch to the backend of a
//! configuration, Android's drivers included.
#[cfg(target_os = "linux")]
pub(crate) mod alsa;
#[cfg(target_os = "linux")]
mod alsa_sys;
#[cfg(all(windows, feature = "asio"))]
pub(crate) mod asio;
#[cfg(target_os = "macos")]
pub(crate) mod coreaudio;
#[cfg(target_os = "macos")]
mod coreaudio_sys;
#[cfg(target_os = "freebsd")]
pub(crate) mod oss;
#[cfg(target_os = "freebsd")]
mod oss_sys;
pub(crate) mod volume;
#[cfg(windows)]
pub(crate) mod wasapi;

#[cfg(any(target_os = "macos", windows))]
use crate::format::Access;
#[cfg(not(target_os = "android"))]
use crate::format::{DopSupport, PcmFormat, PcmSupport};
use crate::{
    format::DeviceQuery,
    stream::{Backend, Config, Failure, Output, Request, status},
};

/// One output device as `-l` prints it and `-o` resolves it.
#[derive(Clone, Debug)]
pub struct Device {
    pub backend: Backend,
    /// What `-o` takes as the full ID: UID, PCM name, endpoint ID, CLSID or /dev/dspN.
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// One volume control `-L` lists: an ALSA control with its index, or a WASAPI endpoint
/// with its ID.
#[derive(Clone, Debug)]
pub struct MixerControl {
    pub name: String,
    pub id: Option<String>,
    pub index: u32,
}

/// The backends of this build, in the order `-l` lists their devices.
pub fn backends() -> &'static [Backend] {
    &[
        #[cfg(target_os = "macos")]
        Backend::CoreAudio,
        #[cfg(target_os = "linux")]
        Backend::Alsa,
        #[cfg(target_os = "freebsd")]
        Backend::Oss,
        #[cfg(windows)]
        Backend::Wasapi,
        #[cfg(all(windows, feature = "asio"))]
        Backend::Asio,
    ]
}

fn unsupported(backend: Backend) -> Failure {
    Failure::new(
        status::UNSUPPORTED,
        0,
        format!("{} output is not available in this build", backend.name()),
    )
}

/// Every output device of this build, in the order `-l` numbers them.
pub fn devices() -> Result<Vec<Device>, Failure> {
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "freebsd",
            target_os = "android",
            windows
        )),
        allow(unused_mut)
    )]
    let mut devices = Vec::new();
    #[cfg(target_os = "macos")]
    for (uid, name) in coreaudio::list_devices().map_err(Failure::from)? {
        devices.push(Device {
            backend: Backend::CoreAudio,
            id: uid,
            name,
            description: None,
        });
    }
    #[cfg(target_os = "linux")]
    for (name, description) in alsa::list_devices().map_err(Failure::from)? {
        devices.push(Device {
            backend: Backend::Alsa,
            id: name.clone(),
            name,
            description: Some(description),
        });
    }
    #[cfg(target_os = "freebsd")]
    for (id, name) in oss::list_devices()? {
        devices.push(Device {
            backend: Backend::Oss,
            id,
            name,
            description: None,
        });
    }
    #[cfg(windows)]
    for (id, name) in in_apartment(wasapi::list_devices).map_err(Failure::from)? {
        devices.push(Device {
            backend: Backend::Wasapi,
            id,
            name,
            description: None,
        });
    }
    #[cfg(all(windows, feature = "asio"))]
    for (clsid, name) in asio::list_devices().map_err(Failure::from)? {
        devices.push(Device {
            backend: Backend::Asio,
            id: clsid,
            name,
            description: None,
        });
    }
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    devices.extend(crate::android::devices()?);
    Ok(devices)
}

/// The volume controls of the device of `config`: the playback controls of an ALSA control
/// device, or the WASAPI endpoints with a hardware volume, usable by `-V` with ASIO.
pub fn mixers(config: &Config) -> Result<Vec<MixerControl>, Failure> {
    match config.backend {
        #[cfg(target_os = "linux")]
        Backend::Alsa => Ok(
            alsa::list_mixers(config.device.as_deref().unwrap_or("default"))
                .map_err(Failure::from)?
                .into_iter()
                .map(|(name, index)| MixerControl {
                    name,
                    id: None,
                    index,
                })
                .collect(),
        ),
        #[cfg(all(windows, feature = "asio"))]
        Backend::Asio => Ok(in_apartment(wasapi::list_volume_endpoints)
            .map_err(|e| Failure::from(asio::Error::from(e)))?
            .into_iter()
            .map(|(id, name)| MixerControl {
                name,
                id: Some(id),
                index: 0,
            })
            .collect()),
        backend => Err(Failure::new(
            status::INVALID,
            0,
            format!("{} has no volume controls to list", backend.name()),
        )),
    }
}

/// One read of the device of `config`, which keeps nothing open.
pub fn query(config: &Config) -> Result<DeviceQuery, Failure> {
    match config.backend {
        #[cfg(target_os = "macos")]
        Backend::CoreAudio => coreaudio::query_device(config).map_err(Failure::from),
        #[cfg(target_os = "linux")]
        Backend::Alsa => alsa::query_device(
            config.device.as_deref().unwrap_or("default"),
            config.mixer.as_ref(),
        )
        .map_err(Failure::from),
        #[cfg(target_os = "freebsd")]
        Backend::Oss => oss::query_device(config).map_err(Failure::from),
        #[cfg(windows)]
        Backend::Wasapi => in_apartment(|| wasapi::query_device(config)).map_err(Failure::from),
        #[cfg(all(windows, feature = "asio"))]
        Backend::Asio => in_apartment(|| asio::query_device(config)).map_err(Failure::from),
        #[cfg(any(
            target_os = "android",
            all(test, any(target_os = "linux", target_os = "macos"))
        ))]
        Backend::AndroidUsb
        | Backend::AndroidBuiltInDac
        | Backend::AndroidBitPerfect
        | Backend::AndroidDirectOffload
        | Backend::AndroidDirectHwAvSync
        | Backend::AndroidDirectOpenSl
        | Backend::AndroidAAudioExclusive
        | Backend::AndroidAAudioShared
        | Backend::AndroidAudioTrack
        | Backend::AndroidOpenSl => crate::android::query(config),
        backend => Err(unsupported(backend)),
    }
}

/// Runs `f` on a thread of the library, which enters the COM apartment WASAPI and ASIO
/// need whatever apartment the calling thread is in.
#[cfg(windows)]
fn in_apartment<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| scope.spawn(f).join())
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Opens the device of `config` as `request` asks, on a new owner thread.
pub fn open(config: Config, request: Request) -> Result<Output, Failure> {
    match config.backend {
        #[cfg(target_os = "macos")]
        Backend::CoreAudio => Output::open(request, move || coreaudio::open(&config, request)),
        #[cfg(target_os = "linux")]
        Backend::Alsa => Output::open(request, move || alsa::open(&config, request)),
        #[cfg(target_os = "freebsd")]
        Backend::Oss => Output::open(request, move || oss::open(&config, request)),
        #[cfg(windows)]
        Backend::Wasapi => Output::open(request, move || wasapi::open(&config, request)),
        #[cfg(all(windows, feature = "asio"))]
        Backend::Asio => Output::open(request, move || asio::open(&config, request)),
        #[cfg(any(
            target_os = "android",
            all(test, any(target_os = "linux", target_os = "macos"))
        ))]
        Backend::AndroidUsb
        | Backend::AndroidBuiltInDac
        | Backend::AndroidBitPerfect
        | Backend::AndroidDirectOffload
        | Backend::AndroidDirectHwAvSync
        | Backend::AndroidDirectOpenSl
        | Backend::AndroidAAudioExclusive
        | Backend::AndroidAAudioShared
        | Backend::AndroidAudioTrack
        | Backend::AndroidOpenSl => crate::android::open(config, request),
        backend => Err(unsupported(backend)),
    }
}

/// The standard PCM rates a device query tests, descending.
#[cfg(not(target_os = "android"))]
pub(crate) const CANDIDATE_RATES: &[u32] = &[
    1536000, 1411200, 768000, 705600, 384000, 352800, 192000, 176400, 96000, 88200, 48000, 44100,
    32000, 24000, 22500, 16000, 12000, 11025, 8000,
];

/// DSD64 to DSD1024 of the 44.1 and 48 kHz families: the DSD bit rates per channel a device
/// query tests, ascending.
#[cfg(any(target_os = "linux", all(windows, feature = "asio")))]
pub(crate) const DSD_BIT_RATES: [u32; 10] = [
    2_822_400, 3_072_000, 5_644_800, 6_144_000, 11_289_600, 12_288_000, 22_579_200, 24_576_000,
    45_158_400, 49_152_000,
];

/// The standard PCM rates a device query tests, ascending.
#[cfg(not(target_os = "android"))]
pub(crate) fn query_rates() -> impl Iterator<Item = u32> {
    CANDIDATE_RATES.iter().rev().copied()
}

/// R2's PortAudio `test_open`: opens the output at each standard rate as the stream it plays,
/// and closes it without starting it. Each support names the sample the open took, for
/// `access` when set; when no rate opens, the last error.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn opened_rates<E>(
    access: Option<Access>,
    mut open: impl FnMut(u32) -> Result<PcmFormat, E>,
) -> Result<Vec<PcmSupport>, E> {
    let mut pcm: Vec<PcmSupport> = Vec::new();
    let mut last = None;
    for rate in query_rates() {
        match open(rate) {
            Ok(sample) => match pcm.iter_mut().find(|support| support.sample == sample) {
                Some(support) => support.rates_hz.push(rate),
                None => pcm.push(PcmSupport {
                    sample,
                    access,
                    rates_hz: vec![rate],
                    range: None,
                }),
            },
            Err(error) => last = Some(error),
        }
    }
    match last {
        Some(error) if pcm.is_empty() => Err(error),
        _ => Ok(pcm),
    }
}

/// The DoP the open takes at each rate of `pcm` that can carry DSD64 or higher: a DoP stream
/// opened at the carrier rate as `open` does it and closed without starting it, with the
/// carrier the open took.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn opened_dop<E>(
    pcm: &[PcmSupport],
    mut open: impl FnMut(u32) -> Result<PcmFormat, E>,
) -> Vec<DopSupport> {
    let mut candidates: Vec<(u32, Option<Access>)> = Vec::new();
    for support in dop_over(pcm) {
        for bit_rate in support.bit_rates_hz {
            if !candidates.iter().any(|(taken, _)| *taken == bit_rate) {
                candidates.push((bit_rate, support.access));
            }
        }
    }
    let mut dop: Vec<DopSupport> = Vec::new();
    for (bit_rate, access) in candidates {
        let Ok(carrier) = open(bit_rate / 16) else {
            continue;
        };
        match dop.iter_mut().find(|support| support.carrier == carrier) {
            Some(support) => support.bit_rates_hz.push(bit_rate),
            None => dop.push(DopSupport {
                carrier,
                access,
                bit_rates_hz: vec![bit_rate],
            }),
        }
    }
    dop
}

/// DoP a device can carry: 24 or 32-bit integer PCM at a sixteenth of a DSD64 or higher bit
/// rate.
#[cfg(not(target_os = "android"))]
pub(crate) fn dop_over(pcm: &[PcmSupport]) -> Vec<DopSupport> {
    use PcmFormat as S;
    pcm.iter()
        .filter(|support| {
            matches!(
                support.sample,
                S::S24PackedLe | S::S24PackedBe | S::S24In32Le | S::S32Le | S::S32Be
            )
        })
        .filter_map(|support| {
            let bit_rates_hz: Vec<u32> = support
                .rates_hz
                .iter()
                .filter(|rate| [44_100, 48_000].iter().any(|base| *rate % (base * 4) == 0))
                .filter_map(|rate| rate.checked_mul(16))
                .collect();
            (!bit_rates_hz.is_empty()).then_some(DopSupport {
                carrier: support.sample,
                access: support.access,
                bit_rates_hz,
            })
        })
        .collect()
}
