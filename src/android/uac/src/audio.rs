// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The USB Audio Class model of a device: the AudioControl entities and the
//! alternate settings of the AudioStreaming interfaces, for USB Audio 1.0
//! and 2.0.

use std::fmt;

use crate::descriptor::{Configuration, Endpoint, SyncType, TransferType, UsageType};
use crate::error::{Error, Result};
use crate::quirks::Quirks;

const CLASS_AUDIO: u8 = 1;
const SUBCLASS_CONTROL: u8 = 1;
const SUBCLASS_STREAMING: u8 = 2;
const PROTOCOL_V1: u8 = 0x00;
const PROTOCOL_V2: u8 = 0x20;
const PROTOCOL_V3: u8 = 0x30;
const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;

const AC_HEADER: u8 = 0x01;
const AC_INPUT_TERMINAL: u8 = 0x02;
const AC_OUTPUT_TERMINAL: u8 = 0x03;
const AC_MIXER_UNIT: u8 = 0x04;
const AC_SELECTOR_UNIT: u8 = 0x05;
const AC_FEATURE_UNIT: u8 = 0x06;
const AC2_EFFECT_UNIT: u8 = 0x07;
const AC2_PROCESSING_UNIT: u8 = 0x08;
const AC2_EXTENSION_UNIT: u8 = 0x09;
const AC1_PROCESSING_UNIT: u8 = 0x07;
const AC1_EXTENSION_UNIT: u8 = 0x08;
const AC2_CLOCK_SOURCE: u8 = 0x0A;
const AC2_CLOCK_SELECTOR: u8 = 0x0B;
const AC2_CLOCK_MULTIPLIER: u8 = 0x0C;
const AC2_SAMPLE_RATE_CONVERTER: u8 = 0x0D;

const AS_GENERAL: u8 = 0x01;
const AS_FORMAT_TYPE: u8 = 0x02;
const EP_GENERAL: u8 = 0x01;

/// `bmAttributes` of the class-specific endpoint: packets of
/// `wMaxPacketSize` only.
const EP_MAX_PACKETS_ONLY: u8 = 0x80;
/// `bmAttributes` of a USB Audio 1.0 class-specific endpoint: its Sampling
/// Frequency and Pitch controls.
const EP1_SAMPLING_FREQUENCY: u8 = 0x01;
const EP1_PITCH: u8 = 0x02;

const FORMAT_TYPE_I: u8 = 0x01;
const UAC1_FORMAT_UNDEFINED: u16 = 0x0000;
const UAC1_FORMAT_PCM: u16 = 0x0001;
const UAC2_FORMAT_PCM: u32 = 1 << 0;
const UAC2_FORMAT_RAW_DATA: u32 = 1 << 31;

/// Terminal type of the USB streaming end of an audio function.
pub const TERMINAL_USB_STREAMING: u16 = 0x0101;

/// Version of the USB Audio Class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UacVersion {
    V1,
    V2,
}

/// Access to a class-specific control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    None,
    Read,
    ReadWrite,
}

impl Access {
    fn uac2(bits: u32, control: u32) -> Self {
        match (bits >> (2 * control)) & 0x03 {
            0b01 => Access::Read,
            0b11 => Access::ReadWrite,
            _ => Access::None,
        }
    }

    pub fn readable(self) -> bool {
        self != Access::None
    }

    pub fn writable(self) -> bool {
        self == Access::ReadWrite
    }

    /// A USB Audio 1.0 control, which is present and settable or absent.
    fn uac1(present: bool) -> Self {
        if present {
            Access::ReadWrite
        } else {
            Access::None
        }
    }
}

/// A control of a Feature Unit, in the order of its bit in `bmaControls`
/// (USB Audio 1.0 4.3.2.5, USB Audio 2.0 4.7.2.8); the discriminant is its
/// control selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureControl {
    Mute = 1,
    Volume,
    Bass,
    Mid,
    Treble,
    GraphicEqualizer,
    AutomaticGain,
    Delay,
    BassBoost,
    Loudness,
    /// USB Audio 2.0 only, as are the two below.
    InputGain,
    InputGainPad,
    PhaseInverter,
}

impl FeatureControl {
    pub const ALL: [FeatureControl; 13] = [
        FeatureControl::Mute,
        FeatureControl::Volume,
        FeatureControl::Bass,
        FeatureControl::Mid,
        FeatureControl::Treble,
        FeatureControl::GraphicEqualizer,
        FeatureControl::AutomaticGain,
        FeatureControl::Delay,
        FeatureControl::BassBoost,
        FeatureControl::Loudness,
        FeatureControl::InputGain,
        FeatureControl::InputGainPad,
        FeatureControl::PhaseInverter,
    ];

    pub fn selector(self) -> u8 {
        self as u8
    }

    /// Bytes of the current value of the control; the graphic equalizer
    /// has a size of its own, set by the bands it has.
    pub fn size(self, version: UacVersion) -> usize {
        match self {
            FeatureControl::Volume | FeatureControl::InputGain | FeatureControl::InputGainPad => 2,
            FeatureControl::Delay if version == UacVersion::V2 => 4,
            FeatureControl::Delay => 2,
            _ => 1,
        }
    }
}

/// The controls of one channel of a Feature Unit; channel 0 is the master
/// channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelControls([Access; 13]);

impl ChannelControls {
    pub fn get(&self, control: FeatureControl) -> Access {
        self.0[control as usize - 1]
    }

    pub fn mute(&self) -> Access {
        self.get(FeatureControl::Mute)
    }

    pub fn volume(&self) -> Access {
        self.get(FeatureControl::Volume)
    }

    /// The controls the channel has.
    pub fn present(&self) -> impl Iterator<Item = (FeatureControl, Access)> + '_ {
        FeatureControl::ALL
            .into_iter()
            .map(|control| (control, self.get(control)))
            .filter(|(_, access)| access.readable())
    }
}

/// What kind of unit a [`Entity::ProcessingUnit`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessingKind {
    /// A Processing Unit: up/down-mix, Dolby Prologic, 3D or stereo
    /// extender, reverberation, chorus, dynamic range compressor.
    Processing,
    /// A vendor-specific Extension Unit.
    Extension,
    /// A USB Audio 2.0 Effect Unit: parametric equalizer, reverberation,
    /// modulation delay, dynamic range compressor.
    Effect,
}

/// An entity of the AudioControl interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entity {
    InputTerminal {
        id: u8,
        terminal_type: u16,
        clock: Option<u8>,
        channels: u8,
    },
    OutputTerminal {
        id: u8,
        terminal_type: u16,
        source: u8,
        clock: Option<u8>,
    },
    FeatureUnit {
        id: u8,
        source: u8,
        channels: Vec<ChannelControls>,
    },
    MixerUnit {
        id: u8,
        sources: Vec<u8>,
        /// Logical output channels.
        channels: u8,
        /// `bmMixerControls`: bit (u−1)·channels + (v−1), from the most
        /// significant bit of the first byte, is set when the gain from
        /// input channel u to output channel v is programmable.
        controls: Vec<u8>,
    },
    SelectorUnit {
        id: u8,
        sources: Vec<u8>,
        selector: Access,
    },
    ProcessingUnit {
        id: u8,
        kind: ProcessingKind,
        /// `wProcessType`, `wExtensionCode` or `wEffectType`.
        process: u16,
        sources: Vec<u8>,
        /// Logical output channels; an Effect Unit keeps those it takes.
        channels: Option<u8>,
        /// The Enable control: of the unit, or of each channel of an Effect
        /// Unit from the master channel 0.
        enable: Vec<Access>,
    },
    SampleRateConverter {
        id: u8,
        source: u8,
    },
    ClockSource {
        id: u8,
        attributes: u8,
        frequency: Access,
        validity: Access,
    },
    ClockSelector {
        id: u8,
        sources: Vec<u8>,
        selector: Access,
    },
    ClockMultiplier {
        id: u8,
        source: u8,
        numerator: Access,
        denominator: Access,
    },
}

impl Entity {
    pub fn id(&self) -> u8 {
        match self {
            Entity::InputTerminal { id, .. }
            | Entity::OutputTerminal { id, .. }
            | Entity::FeatureUnit { id, .. }
            | Entity::MixerUnit { id, .. }
            | Entity::SelectorUnit { id, .. }
            | Entity::ProcessingUnit { id, .. }
            | Entity::SampleRateConverter { id, .. }
            | Entity::ClockSource { id, .. }
            | Entity::ClockSelector { id, .. }
            | Entity::ClockMultiplier { id, .. } => *id,
        }
    }

    /// Entities whose signal feeds this one, in the order of its input
    /// pins.
    pub fn signal_sources(&self) -> &[u8] {
        match self {
            Entity::OutputTerminal { source, .. }
            | Entity::FeatureUnit { source, .. }
            | Entity::SampleRateConverter { source, .. } => std::slice::from_ref(source),
            Entity::MixerUnit { sources, .. }
            | Entity::SelectorUnit { sources, .. }
            | Entity::ProcessingUnit { sources, .. } => sources,
            _ => &[],
        }
    }
}

/// Sample rates of a USB Audio 1.0 alternate setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Uac1Rates {
    Discrete(Vec<u32>),
    Continuous { min: u32, max: u32 },
}

/// How long a USB Audio 2.0 endpoint takes to lock its clock recovery
/// after the stream starts (`bLockDelayUnits` and `wLockDelay`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockDelay {
    Milliseconds(u16),
    /// Decoded PCM samples, frames at the clock rate.
    Samples(u16),
}

/// The isochronous endpoint that returns the rate an asynchronous sink
/// consumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedbackEndpoint {
    pub address: u8,
    pub max_packet_size: u16,
    pub interval: u8,
    /// `bRefresh` of USB Audio 1.0: feedback every 2^refresh frames.
    pub refresh: Option<u8>,
}

/// The interrupt endpoint of the AudioControl interface, through which the
/// audio function reports the changes of its controls: 2-byte status words
/// in USB Audio 1.0, 6-byte interrupt data messages in USB Audio 2.0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterruptEndpoint {
    pub address: u8,
    pub max_packet_size: u16,
    pub interval: u8,
}

/// A playback or capture alternate setting of an AudioStreaming interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamingAlt {
    pub interface: u8,
    pub alt_setting: u8,
    pub terminal_link: u8,
    /// `bmControls` of the USB Audio 2.0 class-specific interface.
    pub controls: u8,
    /// Type I linear PCM.
    pub pcm: bool,
    /// Type I raw data, which DSD DACs use for native DSD. USB Audio 2.0
    /// lets an alternate setting declare it with PCM.
    pub raw_data: bool,
    pub channels: u8,
    pub subslot: u8,
    pub bits: u8,
    /// The PCM samples are big-endian.
    pub big_endian: bool,
    pub uac1_rates: Option<Uac1Rates>,
    pub endpoint_address: u8,
    pub sync_type: SyncType,
    pub usage_type: UsageType,
    pub max_payload: usize,
    pub interval: u8,
    /// The USB Audio 1.0 endpoint has a sampling frequency control.
    pub rate_control: bool,
    /// `MaxPacketsOnly` of the class-specific endpoint, which the formats
    /// specification defines for the packets of encoded audio frames.
    pub max_packets_only: bool,
    /// The highest rate of a USB Audio 2.0 format descriptor of 10 bytes,
    /// an extension of Focusrite.
    pub max_rate: Option<u32>,
    pub pitch: Access,
    /// USB Audio 2.0 Data Overrun and Data Underrun controls.
    pub data_overrun: Access,
    pub data_underrun: Access,
    pub lock_delay: Option<LockDelay>,
    pub feedback: Option<FeedbackEndpoint>,
}

impl StreamingAlt {
    pub fn is_playback(&self) -> bool {
        self.endpoint_address & 0x80 == 0
    }

    pub fn frame_bytes(&self) -> usize {
        self.subslot as usize * self.channels as usize
    }

    /// The UAC 2.0 Active Alternate Setting control is readable.
    pub fn active_alt_readable(&self) -> bool {
        Access::uac2(self.controls as u32, 0).readable()
    }

    /// The UAC 2.0 Valid Alternate Settings control is readable.
    pub fn valid_alts_readable(&self) -> bool {
        Access::uac2(self.controls as u32, 1).readable()
    }
}

/// The audio function of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioFunction {
    pub version: UacVersion,
    pub control_interface: u8,
    pub interrupt: Option<InterruptEndpoint>,
    pub entities: Vec<Entity>,
    pub alts: Vec<StreamingAlt>,
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le24(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn short(what: &str) -> Error {
    Error::Descriptor(format!("short {what} descriptor"))
}

/// Sources listed as `count` ids starting at `at`, with the count at `at - 1`.
fn sources_at(descriptor: &[u8], at: usize) -> Result<Vec<u8>> {
    let count = *descriptor.get(at - 1).ok_or_else(|| short("unit"))? as usize;
    descriptor
        .get(at..at + count)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| short("unit"))
}

fn parse_entity(version: UacVersion, d: &[u8]) -> Result<Option<Entity>> {
    let need = |length: usize, what: &str| {
        if d.len() < length {
            Err(short(what))
        } else {
            Ok(())
        }
    };
    let entity = match (version, d[2]) {
        (_, AC_HEADER) => return Ok(None),
        (UacVersion::V1, AC_INPUT_TERMINAL) => {
            need(12, "input terminal")?;
            Entity::InputTerminal {
                id: d[3],
                terminal_type: le16(d, 4),
                clock: None,
                channels: d[7],
            }
        }
        (UacVersion::V2, AC_INPUT_TERMINAL) => {
            need(17, "input terminal")?;
            Entity::InputTerminal {
                id: d[3],
                terminal_type: le16(d, 4),
                clock: Some(d[7]),
                channels: d[8],
            }
        }
        (UacVersion::V1, AC_OUTPUT_TERMINAL) => {
            need(9, "output terminal")?;
            Entity::OutputTerminal {
                id: d[3],
                terminal_type: le16(d, 4),
                source: d[7],
                clock: None,
            }
        }
        (UacVersion::V2, AC_OUTPUT_TERMINAL) => {
            need(12, "output terminal")?;
            Entity::OutputTerminal {
                id: d[3],
                terminal_type: le16(d, 4),
                source: d[7],
                clock: Some(d[8]),
            }
        }
        (UacVersion::V1, AC_FEATURE_UNIT) => {
            need(7, "feature unit")?;
            let size = d[5] as usize;
            let count = (d.len() - 7).checked_div(size).unwrap_or(0);
            let channels = (0..count)
                .map(|channel| {
                    let at = 6 + channel * size;
                    let bits = d[at..at + size.min(4)]
                        .iter()
                        .rev()
                        .fold(0u32, |bits, byte| bits << 8 | *byte as u32);
                    let mut controls = [Access::None; 13];
                    for (bit, access) in controls.iter_mut().enumerate().take(10) {
                        *access = Access::uac1(bits & (1 << bit) != 0);
                    }
                    ChannelControls(controls)
                })
                .collect();
            Entity::FeatureUnit {
                id: d[3],
                source: d[4],
                channels,
            }
        }
        (UacVersion::V2, AC_FEATURE_UNIT) => {
            need(10, "feature unit")?;
            let count = (d.len() - 6) / 4;
            let channels = (0..count)
                .map(|channel| {
                    let bits = le32(d, 5 + channel * 4);
                    let mut controls = [Access::None; 13];
                    for (index, access) in controls.iter_mut().enumerate() {
                        *access = Access::uac2(bits, index as u32);
                    }
                    ChannelControls(controls)
                })
                .collect();
            Entity::FeatureUnit {
                id: d[3],
                source: d[4],
                channels,
            }
        }
        (_, AC_MIXER_UNIT) => {
            need(5, "mixer unit")?;
            let sources = sources_at(d, 5)?;
            let pins = sources.len();
            // bNrChannels, then the channel configuration (2 bytes in USB
            // Audio 1.0, 4 in 2.0) and iChannelNames; the controls bitmap
            // ends before iMixer, and in USB Audio 2.0 before bmControls.
            let (controls_at, trailer) = match version {
                UacVersion::V1 => (9 + pins, 1),
                UacVersion::V2 => (11 + pins, 2),
            };
            need(controls_at + trailer, "mixer unit")?;
            Entity::MixerUnit {
                id: d[3],
                channels: d[5 + pins],
                controls: d[controls_at..d.len() - trailer].to_vec(),
                sources,
            }
        }
        (_, AC_SELECTOR_UNIT) => {
            need(5, "selector unit")?;
            let sources = sources_at(d, 5)?;
            let selector = match version {
                UacVersion::V1 => Access::ReadWrite,
                UacVersion::V2 => Access::uac2(
                    *d.get(5 + sources.len())
                        .ok_or_else(|| short("selector unit"))? as u32,
                    0,
                ),
            };
            Entity::SelectorUnit {
                id: d[3],
                sources,
                selector,
            }
        }
        (UacVersion::V1, AC1_PROCESSING_UNIT | AC1_EXTENSION_UNIT)
        | (UacVersion::V2, AC2_PROCESSING_UNIT | AC2_EXTENSION_UNIT) => {
            need(8, "processing unit")?;
            let sources = sources_at(d, 7)?;
            let pins = sources.len();
            let extension = matches!(
                (version, d[2]),
                (UacVersion::V1, AC1_EXTENSION_UNIT) | (UacVersion::V2, AC2_EXTENSION_UNIT)
            );
            // bNrChannels, the channel configuration and iChannelNames come
            // before the controls: bControlSize and bmControls in USB Audio
            // 1.0, D0 the Enable control; a bitmap of bit pairs in 2.0, D1..0
            // the Enable control.
            let enable = match version {
                UacVersion::V1 => {
                    need(13 + pins, "processing unit")?;
                    Access::uac1(d[11 + pins] > 0 && d[12 + pins] & 0x01 != 0)
                }
                UacVersion::V2 => {
                    need(14 + pins, "processing unit")?;
                    Access::uac2(d[13 + pins] as u32, 0)
                }
            };
            Entity::ProcessingUnit {
                id: d[3],
                kind: if extension {
                    ProcessingKind::Extension
                } else {
                    ProcessingKind::Processing
                },
                process: le16(d, 4),
                channels: Some(d[7 + pins]),
                enable: vec![enable],
                sources,
            }
        }
        (UacVersion::V2, AC2_EFFECT_UNIT) => {
            need(12, "effect unit")?;
            let count = (d.len() - 8) / 4;
            Entity::ProcessingUnit {
                id: d[3],
                kind: ProcessingKind::Effect,
                process: le16(d, 4),
                sources: vec![d[6]],
                channels: None,
                enable: (0..count)
                    .map(|channel| Access::uac2(le32(d, 7 + channel * 4), 0))
                    .collect(),
            }
        }
        (UacVersion::V2, AC2_SAMPLE_RATE_CONVERTER) => {
            need(5, "sample rate converter")?;
            Entity::SampleRateConverter {
                id: d[3],
                source: d[4],
            }
        }
        (UacVersion::V2, AC2_CLOCK_SOURCE) => {
            need(8, "clock source")?;
            let controls = d[5] as u32;
            Entity::ClockSource {
                id: d[3],
                attributes: d[4],
                frequency: Access::uac2(controls, 0),
                validity: Access::uac2(controls, 1),
            }
        }
        (UacVersion::V2, AC2_CLOCK_SELECTOR) => {
            need(7, "clock selector")?;
            let sources = sources_at(d, 5)?;
            let controls = *d
                .get(5 + sources.len())
                .ok_or_else(|| short("clock selector"))? as u32;
            Entity::ClockSelector {
                id: d[3],
                sources,
                selector: Access::uac2(controls, 0),
            }
        }
        (UacVersion::V2, AC2_CLOCK_MULTIPLIER) => {
            need(7, "clock multiplier")?;
            Entity::ClockMultiplier {
                id: d[3],
                source: d[4],
                numerator: Access::uac2(d[5] as u32, 0),
                denominator: Access::uac2(d[5] as u32, 1),
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(entity))
}

fn parse_alt(
    version: UacVersion,
    interface: &crate::descriptor::Interface,
    super_speed: bool,
) -> Result<Option<StreamingAlt>> {
    let general = interface
        .extra
        .iter()
        .find(|d| d.len() > 2 && d[1] == CS_INTERFACE && d[2] == AS_GENERAL);
    let format = interface
        .extra
        .iter()
        .find(|d| d.len() > 3 && d[1] == CS_INTERFACE && d[2] == AS_FORMAT_TYPE);
    let (Some(general), Some(format)) = (general, format) else {
        return Ok(None);
    };
    if format[3] != FORMAT_TYPE_I {
        return Ok(None);
    }
    let Some(data) = interface.endpoints.iter().find(|endpoint| {
        endpoint.transfer_type() == TransferType::Isochronous
            && endpoint.usage_type() != UsageType::Feedback
    }) else {
        return Ok(None);
    };
    let (terminal_link, controls, pcm, raw_data, channels, subslot, bits, uac1_rates) =
        match version {
            UacVersion::V1 => {
                if general.len() < 7 || format.len() < 8 {
                    return Err(short("streaming"));
                }
                // As Linux (`parse_audio_format_i_type`): an undefined or
                // invalid format tag is taken as PCM.
                let tag = le16(general, 5);
                if !(tag == UAC1_FORMAT_UNDEFINED || tag == UAC1_FORMAT_PCM || tag >= 64) {
                    return Ok(None);
                }
                let count = format[7] as usize;
                let rates = if count == 0 {
                    if format.len() < 14 {
                        return Err(short("format type"));
                    }
                    Uac1Rates::Continuous {
                        min: le24(format, 8),
                        max: le24(format, 11),
                    }
                } else {
                    if format.len() < 8 + 3 * count {
                        return Err(short("format type"));
                    }
                    Uac1Rates::Discrete(
                        (0..count)
                            .map(|index| le24(format, 8 + 3 * index))
                            .collect(),
                    )
                };
                (
                    general[3],
                    0,
                    true,
                    false,
                    format[4],
                    format[5],
                    format[6],
                    Some(rates),
                )
            }
            UacVersion::V2 => {
                if general.len() < 16 || format.len() < 6 {
                    return Err(short("streaming"));
                }
                // As Linux: no format at all is taken as PCM.
                let formats = le32(general, 6);
                let raw_data = formats & UAC2_FORMAT_RAW_DATA != 0;
                let others = formats & !UAC2_FORMAT_RAW_DATA;
                let pcm = others & UAC2_FORMAT_PCM != 0 || !raw_data && others == 0;
                if !pcm && !raw_data {
                    return Ok(None);
                }
                (
                    general[3],
                    general[4],
                    pcm,
                    raw_data,
                    general[10],
                    format[4],
                    format[5],
                    None,
                )
            }
        };
    let max_rate = (version == UacVersion::V2 && format[0] == 10 && format.len() >= 10)
        .then(|| le32(format, 6));
    // The class-specific endpoint: bmAttributes, then in USB Audio 1.0
    // bLockDelayUnits and wLockDelay, in 2.0 bmControls before them. Some
    // devices put it before the standard endpoint, where Linux looks for it
    // too.
    let cs_endpoint = |d: &&Vec<u8>| d.len() > 3 && d[1] == CS_ENDPOINT && d[2] == EP_GENERAL;
    let general = data
        .extra
        .iter()
        .find(cs_endpoint)
        .or_else(|| interface.extra.iter().find(cs_endpoint));
    let attributes = general.map_or(0, |d| d[3]);
    let (rate_control, pitch, data_overrun, data_underrun, lock_at) = match version {
        UacVersion::V1 => (
            attributes & EP1_SAMPLING_FREQUENCY != 0,
            Access::uac1(attributes & EP1_PITCH != 0),
            Access::None,
            Access::None,
            4,
        ),
        UacVersion::V2 => {
            let controls = general.and_then(|d| d.get(4)).copied().unwrap_or(0) as u32;
            (
                false,
                Access::uac2(controls, 0),
                Access::uac2(controls, 1),
                Access::uac2(controls, 2),
                5,
            )
        }
    };
    let lock_delay = general.filter(|d| d.len() >= lock_at + 3).and_then(|d| {
        match (d[lock_at], le16(d, lock_at + 1)) {
            (_, 0) => None,
            (1, delay) => Some(LockDelay::Milliseconds(delay)),
            (2, delay) => Some(LockDelay::Samples(delay)),
            _ => None,
        }
    });
    Ok(Some(StreamingAlt {
        interface: interface.number,
        alt_setting: interface.alt_setting,
        terminal_link,
        controls,
        pcm,
        raw_data,
        channels,
        subslot,
        bits,
        big_endian: false,
        uac1_rates,
        endpoint_address: data.address,
        sync_type: data.sync_type(),
        usage_type: data.usage_type(),
        max_payload: data.max_payload(super_speed),
        interval: data.interval,
        rate_control,
        max_packets_only: attributes & EP_MAX_PACKETS_ONLY != 0,
        max_rate,
        pitch,
        data_overrun,
        data_underrun,
        lock_delay,
        feedback: feedback_endpoint(interface, data),
    }))
}

fn feedback_endpoint(
    interface: &crate::descriptor::Interface,
    data: &Endpoint,
) -> Option<FeedbackEndpoint> {
    // As Linux does: an OUT data endpoint, first of its alternate setting,
    // asynchronous or with no synchronization declared, takes the second
    // endpoint as its feedback when that one is isochronous IN and names no
    // endpoint itself. A data endpoint that names its feedback endpoint in
    // bSynchAddress names it with or without the direction bit.
    if data.is_in() || matches!(data.sync_type(), SyncType::Synchronous | SyncType::Adaptive) {
        return None;
    }
    let [first, second, ..] = interface.endpoints.as_slice() else {
        return None;
    };
    let named = data.sync_address.filter(|address| *address != 0);
    (first.address == data.address
        && second.is_in()
        && second.transfer_type() == TransferType::Isochronous
        && second.usage_type() != UsageType::ImplicitFeedbackData
        && second.sync_address.is_none_or(|address| address == 0)
        && named.is_none_or(|address| second.address == address | 0x80))
    .then_some(FeedbackEndpoint {
        address: second.address,
        max_packet_size: second.max_packet_size,
        interval: second.interval,
        refresh: second.refresh,
    })
}

impl AudioFunction {
    /// Finds the first audio function of a configuration, as the quirks of
    /// the device correct it; `super_speed` tells how to read the payload of
    /// its endpoints.
    pub fn parse(
        configuration: &Configuration,
        super_speed: bool,
        quirks: &Quirks,
    ) -> Result<Self> {
        let control = configuration
            .interfaces
            .iter()
            .find(|interface| {
                interface.class == CLASS_AUDIO && interface.subclass == SUBCLASS_CONTROL
            })
            .ok_or_else(|| Error::NotAudio("no AudioControl interface".into()))?;
        let version = match control.protocol {
            PROTOCOL_V1 => UacVersion::V1,
            PROTOCOL_V2 => UacVersion::V2,
            PROTOCOL_V3 => return Err(Error::NotAudio("USB Audio 3.0 is not supported".into())),
            other => {
                return Err(Error::NotAudio(format!(
                    "AudioControl protocol {other:#04x} is not USB Audio 1.0 or 2.0"
                )));
            }
        };
        let header = control
            .extra
            .iter()
            .find(|d| d.len() > 2 && d[1] == CS_INTERFACE && d[2] == AC_HEADER)
            .ok_or_else(|| Error::NotAudio("no AudioControl header".into()))?;
        let members: Vec<u8> = match version {
            UacVersion::V1 if header.len() >= 8 => sources_at(header, 8)?,
            // As Linux (`snd_usb_create_streams`): the interface association
            // of the AudioControl interface, or of the next interface when
            // it is one of USB Audio 2.0, which the NuForce UDH-100 needs.
            _ => {
                let association_of = |number: u8| {
                    configuration.associations.iter().find(|association| {
                        (association.first_interface as u16
                            ..association.first_interface as u16
                                + association.interface_count as u16)
                            .contains(&(number as u16))
                    })
                };
                let association = association_of(control.number)
                    .or_else(|| {
                        association_of(control.number.wrapping_add(1)).filter(|association| {
                            association.class == CLASS_AUDIO && association.protocol == PROTOCOL_V2
                        })
                    })
                    .ok_or_else(|| {
                        Error::NotAudio("USB Audio 2.0 needs an interface association".into())
                    })?;
                let first = association.first_interface as u16;
                (first..(first + association.interface_count as u16).min(256))
                    .map(|number| number as u8)
                    .filter(|number| *number != control.number)
                    .collect()
            }
        };
        let mut entities = Vec::new();
        for descriptor in control
            .extra
            .iter()
            .filter(|d| d.len() > 3 && d[1] == CS_INTERFACE)
        {
            entities.extend(parse_entity(version, descriptor)?);
        }
        if quirks.skips_volume_controls() {
            for entity in &mut entities {
                if let Entity::FeatureUnit { channels, .. } = entity {
                    for controls in channels {
                        controls.0[FeatureControl::Volume as usize - 1] = Access::None;
                    }
                }
            }
        }
        let first_source = entities.iter().find_map(|entity| match entity {
            Entity::ClockSource { id, .. } => Some(*id),
            _ => None,
        });
        let selector = entities
            .iter()
            .any(|entity| matches!(entity, Entity::ClockSelector { .. }));
        if let Some(first_source) =
            first_source.filter(|_| quirks.first_clock_source() && !selector)
        {
            for entity in &mut entities {
                if let Entity::InputTerminal { clock, .. } | Entity::OutputTerminal { clock, .. } =
                    entity
                {
                    *clock = Some(first_source);
                }
            }
        }
        let mut alts = Vec::new();
        for interface in configuration.interfaces.iter().filter(|interface| {
            interface.class == CLASS_AUDIO
                && interface.subclass == SUBCLASS_STREAMING
                && members.contains(&interface.number)
        }) {
            if let Some(mut alt) = parse_alt(version, interface, super_speed)?
                .filter(|alt| !quirks.skips_alt(version, alt))
            {
                quirks.fix_alt(version, &mut alt);
                alts.push(alt);
            }
        }
        if !alts.iter().any(StreamingAlt::is_playback) {
            return Err(Error::NotAudio("no playback alternate setting".into()));
        }
        // As Linux, the first endpoint of the interface, when it is an
        // interrupt IN one.
        let interrupt = control
            .endpoints
            .first()
            .filter(|endpoint| {
                endpoint.is_in() && endpoint.transfer_type() == TransferType::Interrupt
            })
            .map(|endpoint| InterruptEndpoint {
                address: endpoint.address,
                max_packet_size: endpoint.max_packet_size,
                interval: endpoint.interval,
            });
        Ok(AudioFunction {
            version,
            control_interface: control.number,
            interrupt,
            entities,
            alts,
        })
    }

    pub fn entity(&self, id: u8) -> Option<&Entity> {
        self.entities.iter().find(|entity| entity.id() == id)
    }

    /// Interfaces of the function: the AudioControl one and every
    /// AudioStreaming one.
    pub fn interfaces(&self) -> Vec<u8> {
        let mut interfaces = vec![self.control_interface];
        for alt in &self.alts {
            if !interfaces.contains(&alt.interface) {
                interfaces.push(alt.interface);
            }
        }
        interfaces
    }

    /// The clock entity that drives a terminal.
    pub fn terminal_clock(&self, terminal: u8) -> Option<u8> {
        match self.entity(terminal)? {
            Entity::InputTerminal { clock, .. } | Entity::OutputTerminal { clock, .. } => *clock,
            _ => None,
        }
    }

    /// The paths of the signal from a streaming input terminal to the output
    /// terminals that are not USB streaming ones: each output terminal with
    /// the entities between it and the input terminal, the one nearest the
    /// output first.
    pub fn playback_paths(&self, terminal: u8) -> Vec<(u8, Vec<u8>)> {
        self.entities
            .iter()
            .filter_map(|entity| match entity {
                Entity::OutputTerminal {
                    id,
                    terminal_type,
                    source,
                    ..
                } if *terminal_type != TERMINAL_USB_STREAMING => {
                    let mut path = Vec::new();
                    self.path_to(*source, terminal, &mut path)
                        .then_some((*id, path))
                }
                _ => None,
            })
            .collect()
    }

    /// The entities whose signal the entity `id` feeds.
    pub fn consumers(&self, id: u8) -> impl Iterator<Item = &Entity> {
        self.entities
            .iter()
            .filter(move |entity| entity.signal_sources().contains(&id))
    }

    /// Logical channels of the cluster an entity puts out.
    pub fn cluster_channels(&self, id: u8) -> Option<u8> {
        let mut id = id;
        for _ in 0..=self.entities.len() {
            match self.entity(id)? {
                Entity::InputTerminal { channels, .. }
                | Entity::MixerUnit { channels, .. }
                | Entity::ProcessingUnit {
                    channels: Some(channels),
                    ..
                } => return Some(*channels),
                entity => id = *entity.signal_sources().first()?,
            }
        }
        None
    }

    /// Whether `target` feeds `from`, collecting the entities on the way.
    fn path_to(&self, from: u8, target: u8, path: &mut Vec<u8>) -> bool {
        if path.len() > self.entities.len() {
            return false;
        }
        if from == target {
            return true;
        }
        let Some(entity) = self.entity(from) else {
            return false;
        };
        path.push(from);
        if entity
            .signal_sources()
            .iter()
            .any(|source| self.path_to(*source, target, path))
        {
            return true;
        }
        path.pop();
        false
    }
}

impl fmt::Display for AudioFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "audio function {:?}, AudioControl interface {}{}",
            self.version,
            self.control_interface,
            match &self.interrupt {
                Some(interrupt) => format!(
                    ", interrupt endpoint {:#04x} max {} bytes interval {}",
                    interrupt.address, interrupt.max_packet_size, interrupt.interval
                ),
                None => String::new(),
            }
        )?;
        for entity in &self.entities {
            writeln!(f, "  {entity:?}")?;
        }
        for alt in &self.alts {
            writeln!(
                f,
                "  interface {} alt {} {} terminal {} {} {} ch subslot {} bits {} endpoint {:#04x} {:?} {:?} max {} bytes interval {}{}{}{}{}{}",
                alt.interface,
                alt.alt_setting,
                if alt.is_playback() {
                    "playback"
                } else {
                    "capture"
                },
                alt.terminal_link,
                match (alt.pcm, alt.raw_data) {
                    (true, true) => "PCM and raw data",
                    (true, false) => "PCM",
                    _ => "raw data",
                },
                alt.channels,
                alt.subslot,
                alt.bits,
                alt.endpoint_address,
                alt.sync_type,
                alt.usage_type,
                alt.max_payload,
                alt.interval,
                match &alt.feedback {
                    Some(feedback) => format!(
                        " feedback {:#04x} max {} interval {}",
                        feedback.address, feedback.max_packet_size, feedback.interval
                    ),
                    None => String::new(),
                },
                match &alt.uac1_rates {
                    Some(rates) => format!(" rates {rates:?}"),
                    None => String::new(),
                },
                if alt.rate_control {
                    " rate control"
                } else {
                    ""
                },
                if alt.max_packets_only {
                    " max packets only"
                } else {
                    ""
                },
                match alt.lock_delay {
                    Some(LockDelay::Milliseconds(ms)) => format!(" lock delay {ms} ms"),
                    Some(LockDelay::Samples(samples)) => format!(" lock delay {samples} samples"),
                    None => String::new(),
                }
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::Descriptors;

    const E1DA: &[u8] = include_bytes!("../tests/fixtures/e1da-9039s.bin");

    fn e1da() -> AudioFunction {
        AudioFunction::parse(
            &Descriptors::parse(E1DA).unwrap().configurations[0],
            false,
            &Quirks::lookup(0x2fc6, 0x6013, 0x0201, None, None),
        )
        .unwrap()
    }

    #[test]
    fn the_interrupt_endpoint_is_the_first_of_the_control_interface() {
        let mut configuration = Descriptors::parse(E1DA).unwrap().configurations.remove(0);
        configuration.interfaces[0].endpoints.push(Endpoint {
            address: 0x83,
            attributes: 0x03,
            max_packet_size: 6,
            interval: 8,
            refresh: None,
            sync_address: None,
            extra: Vec::new(),
        });
        assert_eq!(
            AudioFunction::parse(
                &configuration,
                false,
                &Quirks::lookup(0x2fc6, 0x6013, 0x0201, None, None)
            )
            .unwrap()
            .interrupt,
            Some(InterruptEndpoint {
                address: 0x83,
                max_packet_size: 6,
                interval: 8
            })
        );
    }

    #[test]
    fn e1da_entities() {
        let function = e1da();
        assert_eq!(function.version, UacVersion::V2);
        assert_eq!(function.control_interface, 0);
        assert_eq!(function.interrupt, None);
        assert_eq!(
            function.entity(5),
            Some(&Entity::ClockSource {
                id: 5,
                attributes: 3,
                frequency: Access::ReadWrite,
                validity: Access::Read
            })
        );
        assert_eq!(function.terminal_clock(1), Some(5));
        let Some(Entity::FeatureUnit {
            source, channels, ..
        }) = function.entity(3)
        else {
            panic!("no feature unit");
        };
        assert_eq!(*source, 1);
        assert_eq!(channels.len(), 3);
        assert_eq!(
            (channels[0].mute(), channels[0].volume()),
            (Access::ReadWrite, Access::ReadWrite)
        );
        assert_eq!(
            (channels[1].mute(), channels[1].volume()),
            (Access::None, Access::ReadWrite)
        );
        assert_eq!(function.playback_paths(1)[0].1.last(), Some(&3));
        assert_eq!(function.interfaces(), vec![0, 1]);
    }

    #[test]
    fn e1da_alternate_settings() {
        let function = e1da();
        let formats: Vec<_> = function
            .alts
            .iter()
            .map(|alt| {
                (
                    alt.alt_setting,
                    alt.pcm,
                    alt.raw_data,
                    alt.subslot,
                    alt.bits,
                )
            })
            .collect();
        assert_eq!(
            formats,
            [
                (1, true, false, 2, 16),
                (2, true, false, 3, 24),
                (3, true, false, 4, 32),
                (4, false, true, 4, 32)
            ]
        );
        for alt in &function.alts {
            assert!(alt.is_playback());
            assert_eq!(alt.channels, 2);
            assert_eq!(alt.terminal_link, 1);
            assert_eq!(alt.sync_type, SyncType::Asynchronous);
            assert_eq!(alt.max_payload, 776);
            assert_eq!(alt.interval, 1);
            assert!(alt.active_alt_readable());
            assert_eq!(
                alt.feedback,
                Some(FeedbackEndpoint {
                    address: 0x81,
                    max_packet_size: 4,
                    interval: 4,
                    refresh: None
                })
            );
        }
    }

    #[test]
    fn uac1_format_with_discrete_rates() {
        let interface = crate::descriptor::Interface {
            number: 1,
            alt_setting: 1,
            class: 1,
            subclass: 2,
            protocol: 0,
            name_index: 0,
            extra: vec![
                vec![7, 0x24, 1, 1, 1, 1, 0],
                vec![
                    14, 0x24, 2, 1, 2, 3, 24, 2, 0x44, 0xAC, 0x00, 0x80, 0xBB, 0x00,
                ],
            ],
            endpoints: vec![
                Endpoint {
                    address: 0x01,
                    attributes: 0x05,
                    max_packet_size: 294,
                    interval: 1,
                    refresh: Some(0),
                    sync_address: Some(0x81),
                    extra: vec![vec![7, 0x25, 1, 1, 0, 0, 0]],
                },
                Endpoint {
                    address: 0x81,
                    attributes: 0x01,
                    max_packet_size: 3,
                    interval: 1,
                    refresh: Some(5),
                    sync_address: Some(0),
                    extra: Vec::new(),
                },
            ],
        };
        let alt = parse_alt(UacVersion::V1, &interface, false)
            .unwrap()
            .unwrap();
        assert_eq!((alt.channels, alt.subslot, alt.bits), (2, 3, 24));
        assert_eq!(
            alt.uac1_rates,
            Some(Uac1Rates::Discrete(vec![44100, 48000]))
        );
        assert!(alt.rate_control);
        assert_eq!(
            alt.feedback
                .map(|feedback| (feedback.address, feedback.refresh)),
            Some((0x81, Some(5)))
        );
    }
}
