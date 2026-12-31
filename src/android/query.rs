// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a driver of an output plays, and the opens of `lux_open`: every
//! open asks for one exact representation, which the driver takes or
//! refuses. The audio goes through the ring of the output, which the player
//! writes and the driver reads.

use luxoutput_pack::{DsdWord, WireFormat};
use luxoutput_uac::Format;

use crate::android::format::SampleFormat;
use crate::android::output::Driver;
use crate::android::output::builtin_dac::{Formats, Sample};
use crate::android::output::usb::Probe;
use crate::android::platform::SystemInfo;
use crate::android::sink::{AndroidSink, RING};
use crate::android::{self as engine, Device, LiveFormat, LiveTarget};
use crate::format::{
    Capabilities, DeviceQuery, DopSupport, DsdFormat, NativeDsdSupport, PcmFormat, PcmSupport,
    Representation,
};
use crate::stream::{Config, Failure, Output, Request, Sink, status};

/// The PCM container of `wire` in a USB stream, as the player writes it:
/// the subslot holds the bits the DAC resolves, aligned to its top.
fn usb_sample(wire: WireFormat) -> Option<PcmFormat> {
    match wire {
        WireFormat::Pcm { subslot: 2, .. } => Some(PcmFormat::S16Le),
        WireFormat::Pcm { subslot: 3, .. } => Some(PcmFormat::S24PackedLe),
        WireFormat::Pcm {
            subslot: 4,
            bits: ..=24,
            ..
        } => Some(PcmFormat::S24In32Le),
        WireFormat::Pcm { subslot: 4, .. } => Some(PcmFormat::S32Le),
        _ => None,
    }
}

/// The formats and wire formats of a USB DAC of `capabilities` that carry
/// `representation` unchanged at `rate` frames per second, in order of
/// preference.
fn usb_formats(
    capabilities: &luxoutput_uac::Capabilities,
    rate: u32,
    representation: Representation,
) -> Vec<LiveFormat> {
    let dsd = |quantum: u32, wire: WireFormat| {
        rate.checked_mul(quantum).map(|bit_rate| LiveFormat::Usb {
            format: match wire {
                WireFormat::Dop { .. } => Format::Dop { rate: bit_rate },
                _ => Format::Dsd { rate: bit_rate },
            },
            wire,
        })
    };
    let native = |word: DsdWord, quantum: u32| {
        dsd(
            quantum,
            WireFormat::Dsd {
                word,
                bit_reversed: false,
            },
        )
    };
    let bitstream = match representation {
        Representation::Pcm(sample) => {
            let mut formats: Vec<LiveFormat> = capabilities
                .streams
                .iter()
                .filter(|stream| usb_sample(stream.wire) == Some(sample))
                .filter_map(|stream| match stream.wire {
                    WireFormat::Pcm { bits, .. } => Some(LiveFormat::Usb {
                        format: Format::Pcm { rate, bits },
                        wire: stream.wire,
                    }),
                    _ => None,
                })
                .collect();
            formats.dedup();
            return formats;
        }
        Representation::Dsd(storage) => match storage {
            DsdFormat::DopS32LeftLe => dsd(16, WireFormat::Dop { subslot: 4 }),
            DsdFormat::DopPacked24Le => dsd(16, WireFormat::Dop { subslot: 3 }),
            DsdFormat::U8 => native(DsdWord::U8, 8),
            DsdFormat::U16Le => native(DsdWord::U16Le, 16),
            DsdFormat::U16Be => native(DsdWord::U16Be, 16),
            DsdFormat::U32Le => native(DsdWord::U32Le, 32),
            DsdFormat::U32Be => native(DsdWord::U32Be, 32),
            _ => None,
        },
    };
    bitstream.into_iter().collect()
}

/// The driver of `config` on the output it names, which the player can
/// play on.
fn target(config: &Config) -> Result<LiveTarget, Failure> {
    let driver = Driver::of_backend(config.backend)
        .ok_or_else(|| Failure::new(status::INVALID, 0, "not a driver of Android"))?;
    let output_id = config
        .device
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Failure::new(status::INVALID, 0, "Android names every output"))?;
    engine::live_target(output_id, driver.key())
        .map_err(|error| Failure::new(status::INVALID, 0, error))
}

/// What the driver of `config` plays on its output.
pub(crate) fn query(config: &Config) -> Result<DeviceQuery, Failure> {
    let target = target(config)?;
    // The hardware volume of a USB DAC that has a volume control.
    let (capabilities, hardware_volume) = match &target.device {
        Device::Android(_) if target.output.driver == Driver::BuiltInDac => (
            engine::built_in_dac_formats()
                .and_then(built_in_dac_capabilities)
                .map_err(|error| {
                    log::warn!("built-in DAC: {error}");
                    Failure::new(status::NATIVE, 0, error)
                })?,
            None,
        ),
        Device::Android(device) => {
            let system = engine::platform().and_then(|platform| platform.system().ok());
            (
                android_capabilities(device, target.output.driver, system.as_ref()),
                None,
            )
        }
        Device::Usb(device) => match engine::usb_probe(&device.name) {
            Some(Probe::Read(snapshot)) => (
                usb_capabilities(&snapshot.capabilities),
                snapshot.volume.filter(|volume| volume.has_volume),
            ),
            _ => {
                log::warn!("USB device {} not read yet", device.name);
                return Err(Failure::new(
                    status::NATIVE,
                    0,
                    format!("USB device {} not read yet", device.name),
                ));
            }
        },
    };
    Ok(DeviceQuery {
        id: Some(target.output.endpoint.id()),
        name: Some(target.output.device.to_string()),
        capabilities,
        hardware_volume: hardware_volume.is_some(),
        hardware_volume_min_db: hardware_volume.as_ref().and_then(|volume| volume.min_db),
        hardware_volume_max_db: hardware_volume.as_ref().and_then(|volume| volume.max_db),
    })
}

/// Opens the driver of `config` for `request` on a new owner thread.
pub(crate) fn open(config: Config, request: Request) -> Result<Output, Failure> {
    Output::open(request, move || {
        let target = target(&config)?;
        let representation = request.representation.ok_or_else(|| {
            Failure::new(
                status::REFUSED,
                0,
                "the drivers of Android take one exact representation",
            )
        })?;
        // A USB DAC opens at the first write: opening it takes it from
        // Android, too slow for the opens that only ask whether a format
        // plays. Its capabilities answer those.
        let (format, hardware_volume) = match &target.device {
            Device::Android(_) if target.output.driver == Driver::BuiltInDac => (
                match representation {
                    Representation::Pcm(PcmFormat::S16Le) => Some(Sample::Pcm(SampleFormat::I16)),
                    Representation::Pcm(PcmFormat::S24PackedLe) => {
                        Some(Sample::Pcm(SampleFormat::I24Packed))
                    }
                    Representation::Pcm(PcmFormat::S32Le) => Some(Sample::Pcm(SampleFormat::I32)),
                    Representation::Pcm(PcmFormat::F32Le) => Some(Sample::Pcm(SampleFormat::F32)),
                    Representation::Pcm(PcmFormat::S24In32Le) => Some(Sample::Pcm824),
                    Representation::Dsd(DsdFormat::U8) => Some(Sample::Dsd),
                    Representation::Dsd(
                        storage @ (DsdFormat::DopPacked24Le | DsdFormat::DopS32LeftLe),
                    ) => {
                        let (carrier, sample) = match storage {
                            DsdFormat::DopPacked24Le => {
                                (PcmFormat::S24PackedLe, SampleFormat::I24Packed)
                            }
                            _ => (PcmFormat::S32Le, SampleFormat::I32),
                        };
                        // DoP plays only where the model carries it, at its rates.
                        let carried = engine::built_in_dac_formats()
                            .and_then(built_in_dac_capabilities)
                            .is_ok_and(|capabilities| {
                                capabilities.dop.iter().any(|support| {
                                    support.carrier == carrier
                                        && support
                                            .bit_rates_hz
                                            .contains(&request.rate.saturating_mul(16))
                                })
                            });
                        carried.then_some(Sample::Pcm(sample))
                    }
                    _ => None,
                }
                .map(LiveFormat::BuiltInDac),
                None,
            ),
            Device::Android(_) => (
                match representation {
                    Representation::Pcm(PcmFormat::S16Le) => Some(SampleFormat::I16),
                    Representation::Pcm(PcmFormat::S24PackedLe) => Some(SampleFormat::I24Packed),
                    Representation::Pcm(PcmFormat::S32Le) => Some(SampleFormat::I32),
                    Representation::Pcm(PcmFormat::F32Le) => Some(SampleFormat::F32),
                    _ => None,
                }
                .map(LiveFormat::Android),
                None,
            ),
            Device::Usb(device) => {
                let Some(Probe::Read(snapshot)) = engine::usb_probe(&device.name) else {
                    return Err(Failure::new(
                        status::NATIVE,
                        0,
                        format!("USB device {} not read yet", device.name),
                    ));
                };
                let formats = usb_formats(&snapshot.capabilities, request.rate, representation);
                let format = formats.into_iter().find(|format| {
                    let LiveFormat::Usb { format, wire } = *format else {
                        return false;
                    };
                    snapshot
                        .capabilities
                        .select(format, 2)
                        .map(|(stream, _)| stream.wire)
                        == Some(wire)
                });
                (format, snapshot.volume.filter(|volume| volume.has_volume))
            }
        };
        let format = format.ok_or_else(|| {
            Failure::new(
                status::REFUSED,
                0,
                format!(
                    "{} does not play {representation:?} at {} Hz",
                    target.output.driver.name(),
                    request.rate
                ),
            )
        })?;
        // A frame of a native DSD track holds four frames of the ring, which
        // the track takes whole.
        if format == LiveFormat::BuiltInDac(Sample::Dsd) && !request.ring_frames.is_multiple_of(4) {
            return Err(Failure::new(
                status::INVALID,
                0,
                "native DSD on the built-in DAC needs a ring of a multiple of 4 frames",
            ));
        }
        let ring_frames = (RING.as_secs_f64() * f64::from(request.rate)) as u64 / 4 * 4;
        let android = matches!(target.device, Device::Android(_));
        let mut sink = AndroidSink::new(
            &config,
            target,
            request.rate,
            format,
            representation,
            ring_frames,
            hardware_volume,
        );
        if android {
            sink.open_driver()?;
        }
        Ok(Box::new(sink) as Box<dyn Sink>)
    })
}

/// The rates a driver through the mixer of Android declares for a device that
/// takes arbitrary rates: the rates of music, within what each of them opens.
/// OpenSL ES takes 8 to 192 kHz, `AudioTrack` up to
/// `AudioFormat.SAMPLE_RATE_HZ_MAX`, at least 192 kHz, and AAudio any rate.
const ARBITRARY_RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

/// What `driver` opens on the device of `system`: the formats Android reports
/// the device takes, or any when it reports none, that the driver opens, at the
/// rates Android reports. The open still refuses what Android refuses.
fn android_capabilities(
    device: &crate::android::platform::AndroidDevice,
    driver: Driver,
    system: Option<&SystemInfo>,
) -> Capabilities {
    // `AudioDeviceInfo.getSampleRates` is empty for a device that takes
    // arbitrary rates. The mixer of Android resamples the streams of AAudio
    // shared, `AudioTrack` and OpenSL ES, which then take the rates of music.
    // An exclusive AAudio stream runs at the native rate of the low latency
    // output, which `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE` gives "in
    // decimal Hz". A direct stream takes only a rate the device reports, so
    // its drivers declare none.
    let mut rates = match driver {
        _ if !device.sample_rates.is_empty() => device.sample_rates.clone(),
        Driver::AAudioShared | Driver::AudioTrack | Driver::OpenSlEs => ARBITRARY_RATES.to_vec(),
        Driver::AAudioExclusive => system
            .and_then(|system| system.output_sample_rate.as_deref())
            .and_then(|rate| rate.trim().parse().ok())
            .into_iter()
            .collect(),
        _ => Vec::new(),
    };
    rates.sort_unstable();
    rates.dedup();
    let reported: Vec<SampleFormat> = device
        .encodings
        .iter()
        .filter_map(|encoding| crate::android::names::format_of_encoding(*encoding))
        .collect();
    let sdk_int = system.map_or(0, |system| system.sdk_int);
    let pcm = driver
        .sample_formats(sdk_int)
        .into_iter()
        .filter(|format| reported.is_empty() || reported.contains(format))
        .map(|format| match format {
            SampleFormat::I16 => PcmFormat::S16Le,
            SampleFormat::I24Packed => PcmFormat::S24PackedLe,
            SampleFormat::I32 => PcmFormat::S32Le,
            SampleFormat::F32 => PcmFormat::F32Le,
        })
        .map(|sample| PcmSupport {
            sample,
            access: None,
            rates_hz: rates.clone(),
            range: None,
        })
        .collect();
    Capabilities {
        pcm,
        native_dsd: Vec::new(),
        dop: Vec::new(),
    }
}

/// What the built-in DAC of `formats` plays: the one PCM format its track
/// opens with at the rates of the model, native DSD where the model has it,
/// and DoP in that PCM format where the model carries it.
pub(crate) fn built_in_dac_capabilities(formats: Formats) -> Result<Capabilities, String> {
    let sample = match formats.pcm {
        Sample::Pcm(SampleFormat::I16) => PcmFormat::S16Le,
        Sample::Pcm(SampleFormat::I24Packed) => PcmFormat::S24PackedLe,
        Sample::Pcm(SampleFormat::I32) => PcmFormat::S32Le,
        Sample::Pcm(SampleFormat::F32) => PcmFormat::F32Le,
        Sample::Pcm824 => PcmFormat::S24In32Le,
        Sample::Dsd => return Err("the PCM format of the built-in DAC is DSD".to_owned()),
    };
    let native_dsd = if !formats.dsd_bit_rates.is_empty() {
        vec![NativeDsdSupport {
            word: crate::format::DsdWord::U8,
            access: None,
            bit_rates_hz: formats.dsd_bit_rates,
        }]
    } else {
        Vec::new()
    };
    let dop = if !formats.dop_bit_rates.is_empty() {
        vec![DopSupport {
            carrier: sample,
            access: None,
            bit_rates_hz: formats.dop_bit_rates,
        }]
    } else {
        Vec::new()
    };
    Ok(Capabilities {
        pcm: vec![PcmSupport {
            sample,
            access: None,
            rates_hz: formats.rates,
            range: None,
        }],
        native_dsd,
        dop,
    })
}

/// What a USB DAC plays in the wire formats the player writes.
pub(crate) fn usb_capabilities(capabilities: &luxoutput_uac::Capabilities) -> Capabilities {
    let mut result = Capabilities::default();
    for format in capabilities.formats() {
        let Some((stream, _)) = capabilities.select(format, 2) else {
            continue;
        };
        match (format, stream.wire) {
            (Format::Pcm { rate, .. }, wire @ WireFormat::Pcm { .. }) => {
                let Some(sample) = usb_sample(wire) else {
                    continue;
                };
                match result
                    .pcm
                    .iter_mut()
                    .find(|support| support.sample == sample)
                {
                    Some(support) => support.rates_hz.push(rate),
                    None => result.pcm.push(PcmSupport {
                        sample,
                        access: None,
                        rates_hz: vec![rate],
                        range: None,
                    }),
                }
            }
            (Format::Dop { rate }, WireFormat::Dop { subslot }) => {
                let carrier = match subslot {
                    3 => PcmFormat::S24PackedLe,
                    _ => PcmFormat::S32Le,
                };
                match result
                    .dop
                    .iter_mut()
                    .find(|support| support.carrier == carrier)
                {
                    Some(support) => support.bit_rates_hz.push(rate),
                    None => result.dop.push(DopSupport {
                        carrier,
                        access: None,
                        bit_rates_hz: vec![rate],
                    }),
                }
            }
            (
                Format::Dsd { rate },
                WireFormat::Dsd {
                    word,
                    bit_reversed: false,
                },
            ) => {
                let word = match word {
                    DsdWord::U8 => crate::format::DsdWord::U8,
                    DsdWord::U16Le => crate::format::DsdWord::U16Le,
                    DsdWord::U16Be => crate::format::DsdWord::U16Be,
                    DsdWord::U32Le => crate::format::DsdWord::U32Le,
                    DsdWord::U32Be => crate::format::DsdWord::U32Be,
                };
                match result
                    .native_dsd
                    .iter_mut()
                    .find(|support| support.word == word)
                {
                    Some(support) => support.bit_rates_hz.push(rate),
                    None => result.native_dsd.push(NativeDsdSupport {
                        word,
                        access: None,
                        bit_rates_hz: vec![rate],
                    }),
                }
            }
            _ => {}
        }
    }
    for support in &mut result.pcm {
        support.rates_hz.sort_unstable();
        support.rates_hz.dedup();
    }
    for support in &mut result.dop {
        support.bit_rates_hz.sort_unstable();
        support.bit_rates_hz.dedup();
    }
    for support in &mut result.native_dsd {
        support.bit_rates_hz.sort_unstable();
        support.bit_rates_hz.dedup();
    }
    result
}

/// The `lux_dsd_format` codes of the DSD a device of `capabilities` plays,
/// DoP before native DSD.
pub(crate) fn dsd_formats(capabilities: &Capabilities) -> Vec<u32> {
    let dop = capabilities
        .dop
        .iter()
        .map(|support| match support.carrier {
            PcmFormat::S24PackedLe => DsdFormat::DopPacked24Le,
            _ => DsdFormat::DopS32LeftLe,
        });
    let native = capabilities
        .native_dsd
        .iter()
        .map(|support| match support.word {
            crate::format::DsdWord::U8 => DsdFormat::U8,
            crate::format::DsdWord::U16Le => DsdFormat::U16Le,
            crate::format::DsdWord::U16Be => DsdFormat::U16Be,
            crate::format::DsdWord::U32Le => DsdFormat::U32Le,
            crate::format::DsdWord::U32Be => DsdFormat::U32Be,
        });
    dop.chain(native).map(DsdFormat::code).collect()
}

#[cfg(test)]
mod tests {
    use super::{ARBITRARY_RATES, android_capabilities, built_in_dac_capabilities, dsd_formats};
    use crate::android::format::SampleFormat;
    use crate::android::output::Driver;
    use crate::android::output::builtin_dac::{Formats, Sample};
    use crate::android::platform::{AndroidDevice, SystemInfo};
    use crate::format::{DsdFormat, PcmFormat};

    #[test]
    fn the_built_in_dac_names_its_dop_by_the_pcm_that_carries_it() {
        let formats = |pcm: SampleFormat, dop_bit_rates: Vec<u32>| Formats {
            pcm: Sample::Pcm(pcm),
            rates: vec![176_400, 352_800],
            dsd_bit_rates: Vec::new(),
            dop_bit_rates,
        };
        let packed =
            built_in_dac_capabilities(formats(SampleFormat::I24Packed, vec![2_822_400])).unwrap();
        assert_eq!(packed.dop[0].carrier, PcmFormat::S24PackedLe);
        assert_eq!(packed.dop[0].bit_rates_hz, [2_822_400]);
        assert_eq!(dsd_formats(&packed), [DsdFormat::DopPacked24Le.code()]);
        let wide = built_in_dac_capabilities(formats(SampleFormat::I32, vec![2_822_400])).unwrap();
        assert_eq!(dsd_formats(&wide), [DsdFormat::DopS32LeftLe.code()]);
        let none = built_in_dac_capabilities(formats(SampleFormat::I24Packed, Vec::new())).unwrap();
        assert!(none.dop.is_empty());
        assert!(dsd_formats(&none).is_empty());
        let native = built_in_dac_capabilities(Formats {
            dsd_bit_rates: vec![2_822_400],
            ..formats(SampleFormat::I32, Vec::new())
        })
        .unwrap();
        assert_eq!(dsd_formats(&native), [DsdFormat::U8.code()]);
    }

    #[test]
    fn a_device_without_rates_takes_the_rates_its_drivers_play() {
        // The speaker of the emulator, as `AudioDeviceInfo` describes it.
        let speaker: AndroidDevice = serde_json::from_value(serde_json::json!({
            "id": 2,
            "type": 2,
            "productName": "speaker",
            "address": "",
            "sampleRates": [],
            "channelCounts": [],
            "channelMasks": [],
            "channelIndexMasks": [],
            "encodings": [],
            "profiles": null,
            "mixerAttributes": null,
        }))
        .unwrap();
        // The emulator, with the native output rate of `AudioManager` when it
        // reports one.
        let system = |output_sample_rate: Option<&str>| -> SystemInfo {
            serde_json::from_value(serde_json::json!({
                "sdkInt": 34,
                "release": "14",
                "manufacturer": "Google",
                "brand": "google",
                "model": "sdk_gphone64_arm64",
                "device": "emu64a",
                "fingerprint": "google/sdk_gphone64_arm64/emu64a:14",
                "outputSampleRate": output_sample_rate,
                "outputFramesPerBuffer": "256",
                "nativeOutputSampleRate": 48_000,
                "musicVolume": 5,
                "musicVolumeMax": 15,
                "directProfiles": null,
            }))
            .unwrap()
        };
        let reported = system(Some("48000"));
        let missing = system(None);
        let garbled = system(Some("unknown"));
        for driver in [Driver::AAudioShared, Driver::AudioTrack, Driver::OpenSlEs] {
            let capabilities = android_capabilities(&speaker, driver, Some(&reported));
            assert!(!capabilities.pcm.is_empty());
            for support in &capabilities.pcm {
                assert_eq!(support.rates_hz, ARBITRARY_RATES, "{driver:?}");
            }
        }
        let exclusive = android_capabilities(&speaker, Driver::AAudioExclusive, Some(&reported));
        assert!(!exclusive.pcm.is_empty());
        for support in &exclusive.pcm {
            assert_eq!(support.rates_hz, [48_000]);
        }
        for system in [&missing, &garbled] {
            for support in
                &android_capabilities(&speaker, Driver::AAudioExclusive, Some(system)).pcm
            {
                assert!(support.rates_hz.is_empty());
            }
        }
        for driver in [
            Driver::AndroidBitPerfect,
            Driver::DirectTrackOffload,
            Driver::DirectHwAvSync,
            Driver::DirectOpenSlEs,
        ] {
            for support in &android_capabilities(&speaker, driver, Some(&reported)).pcm {
                assert!(support.rates_hz.is_empty(), "{driver:?}");
            }
        }
    }
}
