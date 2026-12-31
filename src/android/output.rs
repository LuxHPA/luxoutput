// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Outputs and the drivers that reach them.
//!
//! An output is an endpoint: an Android audio device (`AudioDeviceInfo`) or
//! an attached USB audio device (`UsbDevice`), which the user-space USB
//! driver reaches without the Android audio stack. The catalog pairs every
//! endpoint with the drivers that reach it and keeps the availability of
//! each pair; the app lists the outputs with the drivers that play on them.
//! Android devices that carry calls are hidden. Each driver backend lives in
//! its own module:
//!
//! - [`aaudio`]: AAudio through the NDK, shared and exclusive (MMAP);
//! - [`opensles`]: OpenSL ES through the NDK;
//! - [`audio_track`]: `AudioTrack`, driven through JNI, including the
//!   bit-perfect mixer attributes for USB;
//! - [`builtin_dac`]: the built-in DAC of the phone on the native
//!   `AudioTrack` of [`native_track`], with the flags and the formats of
//!   the model;
//! - [`direct`]: the strategies that ask Android for a direct output to the
//!   built-in DAC, on `AudioTrack` and OpenSL ES;
//! - [`usb`]: the user-space USB Audio Class driver.
//!
//! Every backend opens a [`Stream`] that plays a [`Feed`], the audio of the
//! player, and reports what Android granted.

use std::collections::HashMap;
use std::fmt;

use serde::Serialize;

use crate::android::format::SampleFormat;
use crate::android::names;
use crate::android::platform::{
    AndroidDevice, Devices, MIXER_BEHAVIOR_BIT_PERFECT, SystemInfo, UsbDevice,
};
use crate::android::policy::AudioPolicy;
use crate::android::sink::Feed;
use crate::android::verify::{Certainty, Evidence};

#[cfg(target_os = "android")]
pub(crate) mod aaudio;
pub(crate) mod audio_track;
pub(crate) mod builtin_dac;
pub(crate) mod direct;
#[cfg(target_os = "android")]
pub(crate) mod native_track;
#[cfg(target_os = "android")]
pub(crate) mod opensles;
pub(crate) mod usb;

/// The drivers, the most direct first: an output lists its drivers in this
/// order, and the app takes the first one it lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Driver {
    Usb,
    /// The built-in DAC on the native `AudioTrack`.
    BuiltInDac,
    AndroidBitPerfect,
    DirectTrackOffload,
    DirectHwAvSync,
    DirectOpenSlEs,
    AAudioExclusive,
    AAudioShared,
    AudioTrack,
    OpenSlEs,
}

impl Driver {
    const ANDROID: [Self; 9] = [
        Self::BuiltInDac,
        Self::AndroidBitPerfect,
        Self::DirectTrackOffload,
        Self::DirectHwAvSync,
        Self::DirectOpenSlEs,
        Self::AAudioExclusive,
        Self::AAudioShared,
        Self::AudioTrack,
        Self::OpenSlEs,
    ];

    /// The PCM formats an Android driver opens on Android `sdk_int`, among
    /// which a stream takes those that carry its content; the bit-perfect
    /// mixer takes the encoding of the mixer it finds, the built-in DAC the
    /// one of its plan, the USB driver none.
    pub(crate) fn sample_formats(self, sdk_int: i32) -> Vec<SampleFormat> {
        let api31 = sdk_int >= 31;
        let formats: &[(SampleFormat, bool)] = match self {
            Self::AAudioShared | Self::AAudioExclusive | Self::AudioTrack => &[
                (SampleFormat::I16, true),
                (SampleFormat::I24Packed, api31),
                (SampleFormat::I32, api31),
                (SampleFormat::F32, true),
            ],
            Self::OpenSlEs | Self::AndroidBitPerfect => &[
                (SampleFormat::I16, true),
                (SampleFormat::I24Packed, true),
                (SampleFormat::I32, true),
                (SampleFormat::F32, true),
            ],
            // A direct track takes the exact integer format a direct PCM
            // profile can match, then float, which carries 24-bit samples
            // exactly where Java has no 24-bit integer encoding (before
            // Android 12).
            Self::DirectTrackOffload | Self::DirectHwAvSync => &[
                (SampleFormat::I16, true),
                (SampleFormat::I24Packed, api31),
                (SampleFormat::F32, true),
            ],
            // A direct OpenSL ES player: the exact integer format only.
            Self::DirectOpenSlEs => &[(SampleFormat::I16, true), (SampleFormat::I24Packed, true)],
            Self::BuiltInDac | Self::Usb => &[],
        };
        formats
            .iter()
            .filter(|(_, available)| *available)
            .map(|(format, _)| *format)
            .collect()
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::AAudioShared => "aaudio-shared",
            Self::AAudioExclusive => "aaudio-exclusive",
            Self::OpenSlEs => "opensles",
            Self::AudioTrack => "audiotrack",
            Self::AndroidBitPerfect => "audiotrack-bitperfect",
            Self::DirectTrackOffload => "direct-track-offload",
            Self::DirectHwAvSync => "direct-hw-av-sync",
            Self::DirectOpenSlEs => "direct-opensles",
            Self::BuiltInDac => "builtin-dac",
            Self::Usb => "usb",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::AAudioShared => "AAudio shared",
            Self::AAudioExclusive => "AAudio exclusive (MMAP)",
            Self::OpenSlEs => "OpenSL ES",
            Self::AudioTrack => "AudioTrack",
            Self::AndroidBitPerfect => "AudioTrack bit-perfect (Android)",
            Self::DirectTrackOffload => "Direct: track offload",
            Self::DirectHwAvSync => "Direct: HW A/V sync",
            Self::DirectOpenSlEs => "Direct: OpenSL ES track offload",
            Self::BuiltInDac => "Built-in DAC: native AudioTrack (private API)",
            Self::Usb => "LuxDroid USB driver",
        }
    }
}

/// Whether an output can play.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Availability {
    Playable,
    /// Listed for its device and specifications; it cannot play, for the reason given.
    Listed(String),
    /// Not offered, for the reason given.
    Unavailable(String),
}

/// An output: an Android audio device, an attached USB audio device, or both
/// when they are the same DAC. A USB DAC keeps the id of its USB device,
/// which stays while the USB driver detaches Android from it and across
/// connections: the usbfs name of the device changes at every connection,
/// its [`usb_keys`] key does not. So an Android device keeps its
/// [`android_keys`] key, while Android gives it a new id at every
/// connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Endpoint {
    Android {
        id: i32,
        key: String,
    },
    Usb {
        name: String,
        key: String,
    },
    Paired {
        android: i32,
        usb: String,
        key: String,
    },
}

impl Endpoint {
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Android { key, .. } => format!("android:{key}"),
            Self::Usb { key, .. } | Self::Paired { key, .. } => format!("usb:{key}"),
        }
    }

    pub(crate) fn android(&self) -> Option<i32> {
        match self {
            Self::Android { id, .. } | Self::Paired { android: id, .. } => Some(*id),
            Self::Usb { .. } => None,
        }
    }

    pub(crate) fn usb(&self) -> Option<&str> {
        match self {
            Self::Usb { name, .. } | Self::Paired { usb: name, .. } => Some(name),
            Self::Android { .. } => None,
        }
    }
}

/// An Android audio device and the USB device it plays on, with the rule
/// that matched them.
#[derive(Clone, Debug)]
pub(crate) struct Pairing {
    pub(crate) android: i32,
    pub(crate) usb: String,
    pub(crate) rule: &'static str,
}

#[derive(Clone, Debug)]
pub(crate) struct Output {
    pub(crate) id: String,
    pub(crate) endpoint: Endpoint,
    pub(crate) driver: Driver,
    pub(crate) device: DeviceName,
    pub(crate) availability: Availability,
    needs_permission: bool,
}

/// The device of an output as data the app names in its language: its kind,
/// as a code, and what tells it from the other devices of the same kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeviceName {
    /// What the device is: `builtInDac` for the built-in DAC of the phone,
    /// `usbDac` for a USB DAC, the code of its Android type otherwise (see
    /// [`android_kind`]), `other` for an Android type this library does not
    /// name.
    kind: &'static str,
    /// The Android type of a device of kind `other`, `AudioDeviceInfo.TYPE_*`.
    android_type: Option<i32>,
    /// The product name as the device reports it, or the vendor and product
    /// ids, `vvvv:pppp`, of a USB DAC that reports none.
    product: Option<String>,
    /// The address of the device, when another device has the same kind and
    /// product name.
    address: Option<String>,
    /// The Android id of the device, when another device has the same kind
    /// and product name and the device has no address.
    device_id: Option<i32>,
}

impl DeviceName {
    /// The built-in DAC of the phone.
    fn built_in_dac() -> Self {
        Self {
            kind: "builtInDac",
            android_type: None,
            product: None,
            address: None,
            device_id: None,
        }
    }

    /// A USB DAC, by the product it reports or its ids.
    pub(crate) fn usb_dac(product: String) -> Self {
        Self {
            kind: "usbDac",
            android_type: None,
            product: Some(product),
            address: None,
            device_id: None,
        }
    }
}

/// The name in the logs and in the messages of the library.
impl fmt::Display for DeviceName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.kind, self.android_type) {
            ("builtInDac", _) => formatter.write_str(builtin_dac::OUTPUT_NAME)?,
            ("usbDac", _) => formatter.write_str("USB DAC")?,
            (_, Some(kind)) => formatter.write_str(&names::device_type(kind))?,
            (kind, None) => formatter.write_str(
                ANDROID_KINDS
                    .iter()
                    .find(|(_, code, _)| *code == kind)
                    .map_or(kind, |(_, _, name)| *name),
            )?,
        }
        if let Some(product) = &self.product {
            write!(formatter, " · {product}")?;
        }
        match (&self.address, self.device_id) {
            (Some(address), _) => write!(formatter, " ({address})"),
            (None, Some(id)) => write!(formatter, " (id {id})"),
            (None, None) => Ok(()),
        }
    }
}

/// An output as the app lists it, with the drivers that play on it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputSummary {
    pub(crate) id: String,
    /// The device of the output, which the app names in its language.
    pub(crate) device: DeviceName,
    /// The built-in DAC of the phone plays on the output.
    built_in_dac: bool,
    pub(crate) drivers: Vec<DriverSummary>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DriverSummary {
    /// The key of the driver, which the app names in its language.
    pub(crate) id: &'static str,
    /// The name of the driver in the diagnostic dump.
    #[serde(skip)]
    pub(crate) name: &'static str,
    /// The `lux_backend` code of the driver.
    backend: u32,
    /// The Android device the driver plays on, where the music volume of
    /// Android may attenuate; none for the USB driver, which sets the volume
    /// itself.
    android_device: Option<i32>,
    /// The driver plays once the user grants access to the device.
    pub(crate) needs_permission: bool,
    /// The `lux_dsd_format` codes of the DSD the driver plays.
    pub(crate) dsd_formats: Vec<u32>,
}

/// A titled group of specifications.
#[derive(Clone, Debug, Serialize)]
pub struct Section {
    pub(crate) title: String,
    pub(crate) items: Vec<(String, String)>,
}

impl Section {
    pub(crate) fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            items: Vec::new(),
        }
    }

    pub(crate) fn item(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.items.push((key.into(), value.into()));
    }
}

/// Everything Android reported, and the outputs derived from it.
pub(crate) struct Catalog {
    pub(crate) system: SystemInfo,
    pub(crate) devices: Devices,
    pub(crate) policy: AudioPolicy,
    pub(crate) pairings: Vec<Pairing>,
    pub(crate) outputs: Vec<Output>,
}

impl Catalog {
    pub(crate) fn new(system: SystemInfo, devices: Devices, policy: AudioPolicy) -> Self {
        let pairings = pair(&devices.android, &devices.usb);
        let keys = usb_keys(&devices.usb);
        let key = |name: &str| keys[name].clone();
        let android_keys = android_keys(&devices.android);
        // Devices with audio interfaces that are not DACs.
        let attached: Vec<(u16, u16)> = devices
            .usb
            .iter()
            .map(|usb| (usb.vendor_id, usb.product_id))
            .collect();
        let excluded = |usb: &UsbDevice| {
            luxoutput_uac::Quirks::excluded(usb.vendor_id, usb.product_id, &attached)
        };
        let mut outputs = Vec::new();
        for device in &devices.android {
            if hidden(device.kind).is_some() {
                continue;
            }
            let usb = pairings
                .iter()
                .find(|pairing| pairing.android == device.id)
                .and_then(|pairing| devices.usb.iter().find(|usb| usb.name == pairing.usb))
                .filter(|usb| !excluded(usb));
            let endpoint = match usb {
                Some(usb) => Endpoint::Paired {
                    android: device.id,
                    usb: usb.name.clone(),
                    key: key(&usb.name),
                },
                None => Endpoint::Android {
                    id: device.id,
                    key: android_keys[&device.id].clone(),
                },
            };
            let availability: Vec<(Driver, Availability)> = Driver::ANDROID
                .into_iter()
                .map(|driver| {
                    (
                        driver,
                        android_availability(driver, device, &system, &policy),
                    )
                })
                .collect();
            let built_in_dac = availability.iter().any(|(driver, availability)| {
                *driver == Driver::BuiltInDac && *availability == Availability::Playable
            });
            let device_name = match usb {
                Some(usb) if usb.product.is_some() => usb::device_name(usb),
                _ if built_in_dac => DeviceName::built_in_dac(),
                _ => android_device_name(device, &devices.android, &system.model),
            };
            if let Some(usb) = usb {
                outputs.push(usb_output(endpoint.clone(), device_name.clone(), usb));
            }
            for (driver, availability) in availability {
                outputs.push(Output {
                    id: format!("{}:{}", endpoint.id(), driver.key()),
                    endpoint: endpoint.clone(),
                    driver,
                    device: device_name.clone(),
                    availability,
                    needs_permission: false,
                });
            }
        }
        for device in &devices.usb {
            if !excluded(device) && pairings.iter().all(|pairing| pairing.usb != device.name) {
                outputs.push(usb_output(
                    Endpoint::Usb {
                        name: device.name.clone(),
                        key: key(&device.name),
                    },
                    usb::device_name(device),
                    device,
                ));
            }
        }
        Self {
            system,
            devices,
            policy,
            pairings,
            outputs,
        }
    }

    pub(crate) fn output(&self, endpoint_id: &str, driver_id: &str) -> Option<&Output> {
        self.outputs
            .iter()
            .find(|output| output.endpoint.id() == endpoint_id && output.driver.key() == driver_id)
    }

    pub(crate) fn endpoint(&self, endpoint_id: &str) -> Option<&Endpoint> {
        self.outputs
            .iter()
            .map(|output| &output.endpoint)
            .find(|endpoint| endpoint.id() == endpoint_id)
    }

    pub(crate) fn android_device(&self, id: i32) -> Option<&AndroidDevice> {
        self.devices.android.iter().find(|device| device.id == id)
    }

    pub(crate) fn usb_device(&self, name: &str) -> Option<&UsbDevice> {
        self.devices.usb.iter().find(|device| device.name == name)
    }

    /// The endpoints of the outputs, in the order the app lists them.
    pub(crate) fn endpoints(&self) -> Vec<&Endpoint> {
        let mut endpoints: Vec<&Endpoint> = Vec::new();
        for output in &self.outputs {
            if endpoints.last() != Some(&&output.endpoint) {
                endpoints.push(&output.endpoint);
            }
        }
        endpoints
    }

    /// The outputs the app lists, each with the drivers that play on it or
    /// that play once the user grants access to the device.
    pub(crate) fn summaries(&self) -> Vec<OutputSummary> {
        self.endpoints()
            .into_iter()
            .filter_map(|endpoint| {
                let outputs = self
                    .outputs
                    .iter()
                    .filter(|output| &output.endpoint == endpoint);
                Some(OutputSummary {
                    id: endpoint.id(),
                    device: outputs.clone().next()?.device.clone(),
                    built_in_dac: outputs.clone().any(|output| {
                        output.driver == Driver::BuiltInDac
                            && output.availability == Availability::Playable
                    }),
                    drivers: outputs
                        .filter(|output| {
                            output.availability == Availability::Playable || output.needs_permission
                        })
                        .map(|output| DriverSummary {
                            id: output.driver.key(),
                            name: output.driver.name(),
                            backend: output.driver.backend().code(),
                            android_device: (output.driver != Driver::Usb)
                                .then(|| output.endpoint.android())
                                .flatten(),
                            needs_permission: output.needs_permission,
                            dsd_formats: Vec::new(),
                        })
                        .collect(),
                })
            })
            .collect()
    }

    /// Every driver of an endpoint and its availability.
    pub(crate) fn drivers_section(&self, endpoint: &Endpoint) -> Section {
        let mut section = Section::new("Drivers on this device");
        for output in self
            .outputs
            .iter()
            .filter(|output| &output.endpoint == endpoint)
        {
            let value = match &output.availability {
                Availability::Playable => "available".to_owned(),
                Availability::Listed(reason) => format!("listed, does not play: {reason}"),
                Availability::Unavailable(reason) => format!("unavailable: {reason}"),
            };
            section.item(output.driver.name(), value);
        }
        section
    }

    /// System-wide output properties.
    pub(crate) fn system_section(&self) -> Section {
        let system = &self.system;
        let mut section = Section::new("System output");
        section.item(
            "Android",
            format!("{} (API {})", system.release, system.sdk_int),
        );
        #[cfg(target_os = "android")]
        section.item(
            "AAudio",
            match aaudio::availability(system.sdk_int) {
                Ok(()) if system.sdk_int <= 26 => {
                    "available: a test stream on Android 8.0 opened, started and called back"
                        .to_owned()
                }
                Ok(()) => "available".to_owned(),
                Err(reason) => format!("unavailable: {reason}"),
            },
        );
        section.item(
            "Mixer sample rate (PROPERTY_OUTPUT_SAMPLE_RATE)",
            system
                .output_sample_rate
                .clone()
                .unwrap_or_else(|| "not reported".to_owned()),
        );
        section.item(
            "Mixer burst (PROPERTY_OUTPUT_FRAMES_PER_BUFFER)",
            system
                .output_frames_per_buffer
                .clone()
                .unwrap_or_else(|| "not reported".to_owned()),
        );
        section.item(
            "AudioTrack native output rate",
            format!("{} Hz", system.native_output_sample_rate),
        );
        section.item(
            "Music volume",
            format!("{} of {}", system.music_volume, system.music_volume_max),
        );
        match &system.direct_profiles {
            None => {}
            Some(profiles) if profiles.is_empty() => {
                section.item("Direct profiles for media", "none on the current route");
            }
            Some(profiles) => {
                for profile in profiles {
                    section.item("Direct profile for media", profile_text(profile));
                }
            }
        }
        if let Some(outputs) = self.policy.direct_outputs() {
            section.item("Direct outputs of the audio policy", outputs);
        }
        section
    }
}

fn usb_output(endpoint: Endpoint, device_name: DeviceName, device: &UsbDevice) -> Output {
    Output {
        id: format!("{}:{}", endpoint.id(), Driver::Usb.key()),
        endpoint,
        driver: Driver::Usb,
        device: device_name,
        availability: usb::availability(device),
        needs_permission: !device.has_permission,
    }
}

/// The key of each USB device by its usbfs name: the vendor and product ids,
/// `vvvv:pppp`. Identical devices attached together are told apart in the
/// order of their usbfs names, which the permission does not change as it
/// does the serial number, and the second one on takes a `#2`, `#3` suffix.
fn usb_keys(devices: &[UsbDevice]) -> HashMap<String, String> {
    let mut sorted: Vec<&UsbDevice> = devices.iter().collect();
    sorted.sort_by(|a, b| {
        (a.vendor_id, a.product_id, &a.name).cmp(&(b.vendor_id, b.product_id, &b.name))
    });
    let mut keys = HashMap::new();
    let mut previous: Option<(u16, u16)> = None;
    let mut count = 0;
    for device in sorted {
        let ids = (device.vendor_id, device.product_id);
        count = if previous == Some(ids) { count + 1 } else { 1 };
        previous = Some(ids);
        let key = format!("{:04x}:{:04x}", device.vendor_id, device.product_id);
        let key = if count == 1 {
            key
        } else {
            format!("{key}#{count}")
        };
        keys.insert(device.name.clone(), key);
    }
    keys
}

/// The key of each Android device by its id: its type and its address, or
/// its product name where it has no address, which stay across
/// connections. Devices with the same key are told apart in the order of
/// their ids, and the second one on takes a `#2`, `#3` suffix.
fn android_keys(devices: &[AndroidDevice]) -> HashMap<i32, String> {
    let mut sorted: Vec<(String, i32)> = devices
        .iter()
        .map(|device| {
            let name = device
                .address
                .as_deref()
                .filter(|address| !address.is_empty())
                .unwrap_or(&device.product_name);
            (format!("{}:{name}", device.kind), device.id)
        })
        .collect();
    sorted.sort();
    let mut keys = HashMap::new();
    let mut previous: Option<String> = None;
    let mut count = 0;
    for (key, id) in sorted {
        count = if previous.as_ref() == Some(&key) {
            count + 1
        } else {
            1
        };
        let suffixed = if count == 1 {
            key.clone()
        } else {
            format!("{key}#{count}")
        };
        previous = Some(key);
        keys.insert(id, suffixed);
    }
    keys
}

/// Matches the Android USB audio devices to the USB devices, one to one:
/// first by the ALSA card of the Android device, then by product name, and
/// last when a single device is left on each side. A rule pairs a device
/// only when it matches one USB device.
fn pair(android: &[AndroidDevice], usb: &[UsbDevice]) -> Vec<Pairing> {
    let candidates: Vec<&AndroidDevice> = android
        .iter()
        .filter(|device| matches!(device.kind, 11 | 12 | 22))
        .collect();
    let mut pairings: Vec<Pairing> = Vec::new();
    let rules = [
        (
            "the ALSA card of the Android device sits on the USB device",
            same_card as fn(&AndroidDevice, &UsbDevice) -> bool,
        ),
        ("the product names match", same_product),
    ];
    for (rule, matches) in rules {
        for device in &candidates {
            if pairings.iter().any(|pairing| pairing.android == device.id) {
                continue;
            }
            let found: Vec<&UsbDevice> = usb
                .iter()
                .filter(|usb| {
                    pairings.iter().all(|pairing| pairing.usb != usb.name) && matches(device, usb)
                })
                .collect();
            if let [usb] = found[..] {
                pairings.push(Pairing {
                    android: device.id,
                    usb: usb.name.clone(),
                    rule,
                });
            }
        }
    }
    let android_left: Vec<&&AndroidDevice> = candidates
        .iter()
        .filter(|device| pairings.iter().all(|pairing| pairing.android != device.id))
        .collect();
    let usb_left: Vec<&UsbDevice> = usb
        .iter()
        .filter(|usb| pairings.iter().all(|pairing| pairing.usb != usb.name))
        .collect();
    if let ([device], [usb]) = (&android_left[..], &usb_left[..]) {
        pairings.push(Pairing {
            android: device.id,
            usb: usb.name.clone(),
            rule: "a single USB audio device is left on each side",
        });
    }
    pairings
}

/// Whether the ALSA card in the address of the Android device (`card=N;device=M`)
/// is the USB device, by the bus and device numbers ALSA reports in
/// `/proc/asound`, or by the vendor and product ids when the numbers are not
/// readable. Android may deny the app `/proc/asound`: then nothing matches.
fn same_card(device: &AndroidDevice, usb: &UsbDevice) -> bool {
    let Some(card) = device.address.as_deref().and_then(|address| {
        address
            .split([';', ','])
            .find_map(|field| field.trim().strip_prefix("card="))
            .and_then(|card| card.trim().parse::<u32>().ok())
    }) else {
        return false;
    };
    let read = |file: &str| {
        std::fs::read_to_string(format!("/proc/asound/card{card}/{file}"))
            .ok()
            .map(|content| content.trim().to_owned())
    };
    if let Some(bus) = read("usbbus") {
        let mut path = usb.name.rsplit('/');
        let address = path.next().and_then(|number| number.parse::<u32>().ok());
        let bus_number = path.next().and_then(|number| number.parse::<u32>().ok());
        let mut numbers = bus.split('/').map(|number| number.parse::<u32>().ok());
        return matches!(
            (numbers.next(), numbers.next(), bus_number, address),
            (Some(Some(a)), Some(Some(b)), Some(c), Some(d)) if a == c && b == d
        );
    }
    read("usbid").is_some_and(|id| {
        id.eq_ignore_ascii_case(&format!("{:04x}:{:04x}", usb.vendor_id, usb.product_id))
    })
}

/// Whether the product name Android gives the audio device names the USB
/// device. Android derives it from the ALSA card name, which can carry a
/// `USB-Audio - ` prefix and be cut short, so the names match when one holds
/// the other, ignoring case, spaces and punctuation.
fn same_product(device: &AndroidDevice, usb: &UsbDevice) -> bool {
    let normalize = |name: &str| -> String {
        name.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let android = normalize(&device.product_name);
    let android = android.strip_prefix("usbaudio").unwrap_or(&android);
    let Some(product) = usb.product.as_deref().map(normalize) else {
        return false;
    };
    let full = usb
        .manufacturer
        .as_deref()
        .map(|manufacturer| normalize(manufacturer) + &product);
    [Some(product), full].into_iter().flatten().any(|name| {
        name.len() >= 4
            && android.len() >= 4
            && (android.contains(name.as_str()) || name.contains(android))
    })
}

/// Why an Android device is hidden from the outputs: it carries calls.
pub(crate) fn hidden(kind: i32) -> Option<&'static str> {
    match kind {
        1 => Some("the earpiece carries calls"),
        7 => Some("Bluetooth SCO carries calls"),
        18 => Some("the telephony device carries calls"),
        _ => None,
    }
}

/// Specifications of an Android audio device.
pub(crate) fn android_device_section(device: &AndroidDevice) -> Section {
    let mut section = Section::new("Device");
    section.item("Id", device.id.to_string());
    section.item("Type", names::device_type(device.kind));
    section.item("Product name", device.product_name.clone());
    match &device.address {
        Some(address) if address.is_empty() => section.item("Address", "none"),
        Some(address) => section.item("Address", address.clone()),
        None => {}
    }
    section.item("Sample rates", names::list(&device.sample_rates));
    section.item("Channel counts", names::list(&device.channel_counts));
    section.item(
        "Channel masks",
        names::list(
            &device
                .channel_masks
                .iter()
                .map(|mask| names::channel_mask(*mask))
                .collect::<Vec<_>>(),
        ),
    );
    section.item(
        "Channel index masks",
        names::list(
            &device
                .channel_index_masks
                .iter()
                .map(|mask| format!("0x{mask:x}"))
                .collect::<Vec<_>>(),
        ),
    );
    section.item(
        "Encodings",
        names::list(
            &device
                .encodings
                .iter()
                .map(|encoding| names::encoding(*encoding))
                .collect::<Vec<_>>(),
        ),
    );
    match &device.profiles {
        None => {}
        Some(profiles) if profiles.is_empty() => section.item("Audio profiles", "not declared"),
        Some(profiles) => {
            for profile in profiles {
                section.item("Audio profile", profile_text(profile));
            }
        }
    }
    match &device.mixer_attributes {
        None => {}
        Some(mixers) if mixers.is_empty() => section.item("Mixer attributes", "none"),
        Some(mixers) => {
            for mixer in mixers {
                section.item(
                    "Mixer attributes",
                    format!(
                        "{} Hz, {}, {}, {}",
                        mixer.sample_rate,
                        names::encoding(mixer.encoding),
                        names::channel_mask(mixer.channel_mask),
                        names::mixer_behavior(mixer.behavior)
                    ),
                );
            }
        }
    }
    if names::is_bluetooth(device.kind) {
        section.item(
            "Bluetooth codec",
            "not exposed to apps: Android reports it only to system apps",
        );
    }
    section
}

fn profile_text(profile: &crate::android::platform::Profile) -> String {
    let masks: Vec<String> = profile
        .channel_masks
        .iter()
        .map(|mask| names::channel_mask(*mask))
        .chain(
            profile
                .channel_index_masks
                .iter()
                .map(|mask| format!("index 0x{mask:x}")),
        )
        .collect();
    format!(
        "{}; rates {}; channels {}; encapsulation {}",
        names::encoding(profile.format),
        names::list(&profile.sample_rates),
        names::list(&masks),
        names::encapsulation(profile.encapsulation_type)
    )
}

/// The Android types the output list names, by `AudioDeviceInfo.TYPE_*`: the
/// code the app names each by and the name in the logs, as a listener calls
/// the device.
const ANDROID_KINDS: [(i32, &str, &str); 28] = [
    (2, "speaker", "Speaker"),
    (3, "wiredHeadset", "Wired headset"),
    (4, "wiredHeadphones", "Wired headphones"),
    (5, "analogLine", "Analog line out"),
    (6, "digitalLine", "Digital line out"),
    (8, "bluetoothA2dp", "Bluetooth (A2DP)"),
    (9, "hdmi", "HDMI"),
    (10, "hdmiArc", "HDMI ARC"),
    (11, "usbDac", "USB DAC"),
    (12, "usbAccessory", "USB accessory"),
    (13, "dock", "Dock"),
    (14, "fmTransmitter", "FM transmitter"),
    (19, "auxLine", "Aux line out"),
    (20, "networkAudio", "Network audio (IP)"),
    (21, "audioBus", "Audio bus"),
    (22, "usbHeadset", "USB headset"),
    (23, "hearingAid", "Hearing aid"),
    (24, "alertSpeaker", "Speaker for alerts"),
    (25, "remoteSubmix", "Remote submix"),
    (26, "bleAudio", "Bluetooth LE Audio"),
    (27, "bleSpeaker", "Bluetooth LE Audio speaker"),
    (29, "hdmiEarc", "HDMI eARC"),
    (30, "bleBroadcast", "Bluetooth LE Audio broadcast"),
    (31, "analogDock", "Analog dock"),
    (32, "speakerGroup", "Multichannel speaker group"),
    (33, "bleHearingAid", "Bluetooth LE Audio hearing aid"),
    (34, "bleCentral", "Bluetooth LE Audio central"),
    (
        35,
        "bleCentralBroadcast",
        "Bluetooth LE Audio central broadcast",
    ),
];

/// The code of an Android type in the output list; `other` for a type it
/// does not name.
fn android_kind(kind: i32) -> &'static str {
    ANDROID_KINDS
        .iter()
        .find(|(android, _, _)| *android == kind)
        .map_or("other", |(_, code, _)| code)
}

/// Name of a device in the output list: its kind and its product name, with
/// the address when other devices share the same kind and name. Android names
/// the built-in devices after the phone model, which names no device.
fn android_device_name(device: &AndroidDevice, all: &[AndroidDevice], model: &str) -> DeviceName {
    let kind = android_kind(device.kind);
    let ambiguous = all.iter().any(|other| {
        other.id != device.id
            && other.kind == device.kind
            && other.product_name == device.product_name
    });
    let address = device
        .address
        .clone()
        .filter(|address| ambiguous && !address.is_empty());
    DeviceName {
        kind,
        android_type: (kind == "other").then_some(device.kind),
        product: (!device.product_name.is_empty() && device.product_name != model)
            .then(|| device.product_name.clone()),
        device_id: (ambiguous && address.is_none()).then_some(device.id),
        address,
    }
}

fn android_availability(
    driver: Driver,
    device: &AndroidDevice,
    system: &SystemInfo,
    policy: &AudioPolicy,
) -> Availability {
    match driver {
        Driver::BuiltInDac => builtin_dac_availability(device, system.sdk_int),
        Driver::DirectTrackOffload | Driver::DirectHwAvSync | Driver::DirectOpenSlEs => {
            direct::availability(driver, device, policy)
        }
        Driver::AAudioShared | Driver::AAudioExclusive => aaudio_availability(system.sdk_int),
        Driver::OpenSlEs => opensles_availability(),
        Driver::AudioTrack => Availability::Playable,
        Driver::AndroidBitPerfect => {
            if system.sdk_int < 34 {
                Availability::Unavailable("Android 14 or newer offers it".to_owned())
            } else if !names::is_usb(device.kind) {
                Availability::Unavailable("Android offers it only on USB devices".to_owned())
            } else if device.mixer_attributes.as_ref().is_some_and(|mixers| {
                mixers
                    .iter()
                    .any(|mixer| mixer.behavior == MIXER_BEHAVIOR_BIT_PERFECT)
            }) {
                Availability::Playable
            } else {
                Availability::Unavailable(
                    "the device reports no bit-perfect mixer attributes".to_owned(),
                )
            }
        }
        Driver::Usb => Availability::Unavailable("reaches USB devices only".to_owned()),
    }
}

#[cfg(target_os = "android")]
fn aaudio_availability(sdk_int: i32) -> Availability {
    match aaudio::availability(sdk_int) {
        Ok(()) => Availability::Playable,
        Err(reason) => Availability::Unavailable(reason),
    }
}

#[cfg(not(target_os = "android"))]
fn aaudio_availability(_sdk_int: i32) -> Availability {
    Availability::Unavailable("AAudio exists only on Android".to_owned())
}

#[cfg(target_os = "android")]
fn builtin_dac_availability(device: &AndroidDevice, sdk_int: i32) -> Availability {
    if !builtin_dac::plays_on(device) {
        return Availability::Unavailable(
            "offered on the wired headset, headphone and line outputs of the built-in DAC"
                .to_owned(),
        );
    }
    match native_track::availability(sdk_int) {
        Ok(()) => Availability::Playable,
        Err(reason) => Availability::Unavailable(reason),
    }
}

#[cfg(not(target_os = "android"))]
fn builtin_dac_availability(_device: &AndroidDevice, _sdk_int: i32) -> Availability {
    Availability::Unavailable("the native AudioTrack exists only on Android".to_owned())
}

#[cfg(target_os = "android")]
fn opensles_availability() -> Availability {
    match opensles::availability() {
        Ok(()) => Availability::Playable,
        Err(reason) => Availability::Unavailable(reason),
    }
}

#[cfg(not(target_os = "android"))]
fn opensles_availability() -> Availability {
    Availability::Unavailable("OpenSL ES exists only on Android".to_owned())
}

/// A playing stream of a driver. The sink calls every method from the owner
/// thread of its output.
pub(crate) trait Stream: Send {
    /// Starts playing what `feed` hands out.
    fn start(&mut self, feed: Feed) -> Result<(), String>;

    /// Progress and health, polled a few times per second.
    fn poll(&mut self) -> StreamPoll;

    /// Times the device ran dry since the stream opened, as last polled.
    fn underruns(&self) -> u64;

    /// What Android granted, with the evidence about the path; it can
    /// change while playing, for example when the routed device is known.
    fn granted(&self) -> Granted;

    /// The certainty of [`Stream::granted`], without the facts and the
    /// reasons: the sink reads it at every poll and asks for the whole
    /// grant only when it changes.
    fn certainty(&mut self) -> Certainty;

    fn stop(&mut self);

    /// Sets the hardware volume of the DAC, in dB, and its mute, and returns
    /// what the DAC reads back; only drivers that drive the DAC have it.
    fn set_hardware_volume(
        &mut self,
        _db: Option<f64>,
        _muted: Option<bool>,
    ) -> Result<usb::HardwareVolume, String> {
        Err("the driver has no hardware volume".to_owned())
    }
}

/// The certainty of the path of a stream, before its gaps, decided again
/// only when `K`, what decides it, changes.
pub(crate) struct PathCertainty<K> {
    decided: Option<(K, Certainty)>,
}

impl<K> Default for PathCertainty<K> {
    fn default() -> Self {
        Self { decided: None }
    }
}

impl<K: Copy + PartialEq> PathCertainty<K> {
    /// The certainty for `key`: the last one while `key` is the same,
    /// otherwise what `decide` returns.
    pub(crate) fn get(&mut self, key: K, decide: impl FnOnce() -> Certainty) -> Certainty {
        match self.decided {
            Some((decided_key, certainty)) if decided_key == key => certainty,
            _ => {
                let certainty = decide();
                self.decided = Some((key, certainty));
                certainty
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StreamPoll {
    /// Frames of the feed played, silence included.
    pub(crate) frames_played: u64,
    pub(crate) failure: Option<String>,
    /// The failure is the device going away.
    pub(crate) device_lost: bool,
    /// The hardware volume of the DAC, for drivers that drive it.
    pub(crate) hardware_volume: Option<usb::HardwareVolume>,
}

#[derive(Clone, Debug)]
pub(crate) struct Granted {
    pub(crate) facts: Vec<(String, String)>,
    pub(crate) evidence: Evidence,
}

/// What a backend needs to open a stream.
pub(crate) struct PlayRequest<'a> {
    pub(crate) platform: &'a std::sync::Arc<dyn crate::android::platform::Platform>,
    pub(crate) system: &'a SystemInfo,
    pub(crate) device: &'a AndroidDevice,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u32,
    /// Bits of the samples the live format carries.
    #[cfg(target_os = "android")]
    pub(crate) bits: u32,
    /// The format of the audio the player writes while the stream plays.
    pub(crate) format: SampleFormat,
}

impl PlayRequest<'_> {
    fn source_format(&self) -> String {
        format!(
            "{} Hz, {}, {} channels",
            self.sample_rate,
            self.format.name(),
            self.channels
        )
    }

    /// The formats a stream can take the audio in, among those `available`:
    /// its own format only.
    fn carriers(&self, available: impl Fn(SampleFormat) -> bool) -> Vec<SampleFormat> {
        [self.format]
            .into_iter()
            .filter(|f| available(*f))
            .collect()
    }
}

/// An opened stream and what was granted at open.
pub(crate) struct Opened {
    pub(crate) stream: Box<dyn Stream>,
    pub(crate) granted: Granted,
}

#[cfg(test)]
mod tests {
    use super::{PathCertainty, android_device_name, usb_keys};
    use crate::android::platform::{AndroidDevice, UsbDevice};
    use crate::android::verify::{Certainty, Gaps};
    use crate::format::{PcmFormat, Representation};
    use crate::stream::{Reader, Shared};

    fn device(name: &str, product_id: u16, has_permission: bool) -> UsbDevice {
        UsbDevice {
            name: name.to_owned(),
            vendor_id: 0x0c60,
            product_id,
            manufacturer: None,
            product: None,
            version: None,
            audio_interfaces: 1,
            has_permission,
        }
    }

    #[test]
    fn identical_devices_take_their_keys_in_a_fixed_order() {
        let keys = usb_keys(&[
            device("/dev/bus/usb/001/007", 0x0020, false),
            device("/dev/bus/usb/001/003", 0x0020, false),
            device("/dev/bus/usb/001/005", 0x0021, false),
        ]);
        assert_eq!(keys["/dev/bus/usb/001/003"], "0c60:0020");
        assert_eq!(keys["/dev/bus/usb/001/007"], "0c60:0020#2");
        assert_eq!(keys["/dev/bus/usb/001/005"], "0c60:0021");
        let keys = usb_keys(&[
            device("/dev/bus/usb/001/003", 0x0020, true),
            device("/dev/bus/usb/001/007", 0x0020, true),
        ]);
        assert_eq!(keys["/dev/bus/usb/001/003"], "0c60:0020");
        assert_eq!(keys["/dev/bus/usb/001/007"], "0c60:0020#2");
    }

    #[test]
    fn the_path_is_decided_again_only_when_its_key_changes() {
        let mut path = PathCertainty::default();
        let mut decided = 0;
        for (key, certainty) in [
            (false, Certainty::MixedOrResampledPossible),
            (false, Certainty::BitPerfectGuaranteed),
            (true, Certainty::BitPerfectGuaranteed),
            (true, Certainty::DirectToHal),
        ] {
            path.get(key, || {
                decided += 1;
                certainty
            });
        }
        assert_eq!(decided, 2);
        assert_eq!(
            path.get(true, || Certainty::DirectToHal),
            Certainty::BitPerfectGuaranteed
        );
    }

    #[test]
    fn gaps_turn_only_a_bit_perfect_path_into_one_with_gaps() {
        let underrun = Gaps {
            underruns: 1,
            ..Gaps::default()
        };
        assert_eq!(
            underrun.certainty(Certainty::BitPerfectByAndroid),
            Certainty::BitExactWithGaps
        );
        assert_eq!(
            underrun.certainty(Certainty::DirectToHal),
            Certainty::DirectToHal
        );
        assert_eq!(
            Gaps::default().certainty(Certainty::BitPerfectGuaranteed),
            Certainty::BitPerfectGuaranteed
        );
    }

    #[test]
    fn the_silence_of_a_pause_is_no_gap_and_an_underrun_is_one() {
        let shared = Shared::new(Representation::Pcm(PcmFormat::S32Le), 8).unwrap();
        let mut reader = Reader::new(shared.clone());
        let mut out = [0u8; 16];
        shared.write(&[7; 8]);
        reader.read(&mut out[..8]);
        reader.silence(&mut out);
        assert_eq!(Gaps::underruns(Some(&shared)), Gaps::default());
        shared.set_playing(true);
        shared.write(&[7; 8]);
        reader.read(&mut out[..8]);
        reader.silence(&mut out);
        shared.device_ran_dry(2);
        shared.device_ran_dry(0);
        assert_eq!(
            Gaps::underruns(Some(&shared)),
            Gaps {
                underruns: 3,
                ..Gaps::default()
            }
        );
    }

    fn android(id: i32, kind: i32, product_name: &str) -> AndroidDevice {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "type": kind,
            "productName": product_name,
            "address": "",
            "sampleRates": [],
            "channelCounts": [],
            "channelMasks": [],
            "channelIndexMasks": [],
            "encodings": [],
        }))
        .unwrap()
    }

    #[test]
    fn device_names_reach_the_app_as_codes_and_raw_names() {
        let all = [
            android(1, 2, "Pixel 6"),
            android(2, 4, "USB-C"),
            android(3, 4, "USB-C"),
            android(4, 36, ""),
        ];
        let names: Vec<serde_json::Value> = all
            .iter()
            .map(|device| {
                serde_json::to_value(android_device_name(device, &all, "Pixel 6")).unwrap()
            })
            .collect();

        assert_eq!(
            names,
            [
                serde_json::json!({"kind": "speaker", "androidType": null, "product": null, "address": null, "deviceId": null}),
                serde_json::json!({"kind": "wiredHeadphones", "androidType": null, "product": "USB-C", "address": null, "deviceId": 2}),
                serde_json::json!({"kind": "wiredHeadphones", "androidType": null, "product": "USB-C", "address": null, "deviceId": 3}),
                serde_json::json!({"kind": "other", "androidType": 36, "product": null, "address": null, "deviceId": null}),
            ]
        );
        assert_eq!(
            android_device_name(&all[1], &all, "Pixel 6").to_string(),
            "Wired headphones · USB-C (id 2)"
        );
    }
}
