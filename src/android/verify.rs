// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Evidence that playback reaches the DAC without resampling, with the
//! degree of certainty each output path can prove. A certainty claims only
//! what the evidence shows.

use std::fmt;

use serde::Serialize;

#[cfg(target_os = "android")]
use crate::android::format::SampleFormat;
use crate::android::names;
use crate::android::platform::{
    AudioRoutes, CHANNEL_OUT_STEREO, DirectProbe, MixPort, MixerAttributes,
    PERFORMANCE_MODE_LOW_LATENCY, PORT_ROLE_SOURCE, TRACK_ERROR_INVALID_OPERATION,
    TRACK_STATE_INITIALIZED, TrackStatus,
};
use crate::stream::Shared;

/// The app names a certainty in its language: JSON carries its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Certainty {
    /// The library drives the DAC itself: no Android component in the path.
    BitPerfectGuaranteed,
    /// Android set the bit-perfect mixer behavior on the device and the
    /// track matches it.
    BitPerfectByAndroid,
    /// The samples reach the DAC in an exact format, but the stream has
    /// gaps: packets lost on the bus or underruns.
    BitExactWithGaps,
    /// The stream reaches the HAL without the Android mixer; the HAL or the
    /// DSP behind it may still process it.
    DirectToHal,
    /// Nothing proves that the samples are left untouched.
    MixedOrResampledPossible,
}

/// A certainty, the gaps of the stream and the facts that decide it.
#[derive(Clone, Debug)]
pub(crate) struct Evidence {
    pub(crate) certainty: Certainty,
    pub(crate) gaps: Gaps,
    pub(crate) reasons: Vec<String>,
}

/// Gaps in a stream: audio that did not reach the DAC, or reached it late.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Gaps {
    /// Packets that failed on the bus or went out shorter than queued.
    pub(crate) lost_packets: u64,
    /// Times the output ran dry and played silence.
    pub(crate) underruns: u64,
}

impl Gaps {
    /// The underruns of a stream: `device` where the device ran dry, and
    /// those of `ring`, which ran empty while the player played.
    pub(crate) fn underruns(device: u64, ring: Option<&Shared>) -> Self {
        Self {
            underruns: device + ring.map_or(0, |ring| ring.status().underruns),
            ..Self::default()
        }
    }

    /// The certainty of a path of `certainty` for a stream with these gaps:
    /// a bit-perfect path with gaps is [`Certainty::BitExactWithGaps`].
    pub(crate) fn certainty(self, certainty: Certainty) -> Certainty {
        match certainty {
            Certainty::BitPerfectGuaranteed | Certainty::BitPerfectByAndroid
                if self != Self::default() =>
            {
                Certainty::BitExactWithGaps
            }
            certainty => certainty,
        }
    }
}

impl Evidence {
    fn new(certainty: Certainty, reasons: Vec<String>) -> Self {
        Self {
            certainty,
            gaps: Gaps::default(),
            reasons,
        }
    }

    fn mixed(reason: impl Into<String>) -> Self {
        Self::new(Certainty::MixedOrResampledPossible, vec![reason.into()])
    }

    /// The evidence for a stream with `gaps`. A stream with gaps is not
    /// bit-perfect, whatever its path: a bit-perfect certainty becomes
    /// [`Certainty::BitExactWithGaps`].
    pub(crate) fn with_gaps(mut self, gaps: Gaps) -> Self {
        if gaps.lost_packets > 0 {
            self.reasons.push(format!(
                "{} packets failed on the bus or went out short: their audio did not reach the DAC",
                gaps.lost_packets
            ));
        }
        if gaps.underruns > 0 {
            self.reasons.push(format!(
                "{} underruns: the output ran dry and played silence within the stream",
                gaps.underruns
            ));
        }
        self.certainty = gaps.certainty(self.certainty);
        self.gaps = gaps;
        self
    }
}

/// The certainty in the logs, with the gaps of a path that reaches the DAC
/// or the HAL directly.
impl fmt::Display for Evidence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.certainty {
            Certainty::BitPerfectGuaranteed => "bit-perfect guaranteed",
            Certainty::BitPerfectByAndroid => "bit-perfect by Android",
            Certainty::BitExactWithGaps => "bit-exact path",
            Certainty::DirectToHal => "direct to HAL",
            Certainty::MixedOrResampledPossible => {
                return formatter.write_str("mixed/resampled possible");
            }
        })?;
        if self.gaps.lost_packets > 0 {
            write!(formatter, ", {} packets lost", self.gaps.lost_packets)?;
        }
        if self.gaps.underruns > 0 {
            write!(formatter, ", {} underruns", self.gaps.underruns)?;
        }
        Ok(())
    }
}

/// The USB Audio Class driver, which owns the DAC: no Android component is
/// in the path, so playback is bit-perfect once the DAC read back the rate
/// it was set to and the samples go out unchanged, the player leaves the
/// volume to the DAC and the units of the DAC are neutral, as long as the
/// stream has no gaps (see [`Evidence::with_gaps`]).
pub(crate) fn usb(
    confirmation: Option<&luxoutput_uac::Confirmation>,
    file_bits: Option<u32>,
    software_volume: bool,
    path_active: &[String],
) -> Evidence {
    use luxoutput_pack::WireFormat;
    let Some(confirmation) = confirmation else {
        return Evidence::mixed("the stream has not started: the DAC has not confirmed the rate");
    };
    if !confirmation.clock_read_back {
        return Evidence::mixed(format!(
            "the DAC has not read its rate back: {} Hz is fixed, or the DAC does not take the request or answers it with no rate",
            confirmation.clock_rate
        ));
    }
    let carried = match (confirmation.wire, file_bits) {
        (WireFormat::Pcm { subslot, bits, .. }, Some(file))
            if u32::from(bits) == file && u32::from(subslot) * 8 >= file =>
        {
            format!("the {file}-bit samples go out unchanged in {subslot}-byte subslots")
        }
        (WireFormat::Pcm { subslot, bits, .. }, Some(file))
            if u32::from(bits) > file && u32::from(subslot) * 8 >= u32::from(bits) =>
        {
            format!(
                "the {file}-bit samples go out unchanged in the top bits of {bits}-bit samples in {subslot}-byte subslots, the bits below them zero"
            )
        }
        (WireFormat::Dop { subslot }, None) => {
            format!("the DSD bits go out unchanged as DoP 1.1 in {subslot}-byte subslots")
        }
        (WireFormat::Dsd { .. }, None) => "the DSD bits go out unchanged as native DSD".to_owned(),
        (wire, _) => {
            return Evidence::mixed(format!(
                "the samples of the file do not fit the wire format {wire:?} unchanged"
            ));
        }
    };
    let mut reasons = vec![
        "the library drives the DAC over usbfs: no Android mixer, resampler or effect is in the path".to_owned(),
        format!(
            "the DAC read back the rate it was set to, {} Hz{}",
            confirmation.clock_rate_read,
            if confirmation.clock_valid == Some(true) {
                ", and reports its clock valid"
            } else {
                ""
            }
        ),
        carried,
    ];
    if software_volume {
        reasons.push(
            "the DAC has no hardware volume the player can set: the player sets the volume on the samples"
                .to_owned(),
        );
        return Evidence::new(Certainty::MixedOrResampledPossible, reasons);
    }
    if !path_active.is_empty() {
        reasons.push(format!(
            "controls of the DAC that may change the signal stay as found: {}",
            path_active.join("; ")
        ));
        return Evidence::new(Certainty::MixedOrResampledPossible, reasons);
    }
    reasons.push(
        "no software volume, and the units of the DAC are neutral: only the hardware volume of the DAC applies"
            .to_owned(),
    );
    Evidence::new(Certainty::BitPerfectGuaranteed, reasons)
}

/// Which output stream of the HAL feeds the device a track is routed to,
/// read from the audio patches before the track was created and while it
/// plays.
#[derive(Clone, Debug)]
pub(crate) enum RouteFinding {
    /// The patches could not be compared, for the reason given.
    Unread(String),
    /// The output mix ports while the track plays: `opened` holds the ones
    /// that did not exist before the track was created. With `patched`
    /// they are the ones patched to the routed device; without, the policy
    /// reports no patch for the device and they are all the outputs.
    Fed {
        patched: bool,
        opened: Vec<MixPort>,
        existing: Vec<MixPort>,
    },
}

impl RouteFinding {
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Unread(reason) => reason.clone(),
            Self::Fed {
                patched,
                opened,
                existing,
            } => {
                let mut parts: Vec<String> = Vec::new();
                if !patched {
                    parts.push(
                        "the policy reports no patch to the routed device; outputs".to_owned(),
                    );
                }
                parts.extend(
                    opened
                        .iter()
                        .map(|port| format!("{} (opened for the track)", port_text(port))),
                );
                parts.extend(
                    existing
                        .iter()
                        .map(|port| format!("{} (open before the track)", port_text(port))),
                );
                if opened.is_empty() && existing.is_empty() {
                    parts.push("none".to_owned());
                }
                parts.join("; ")
            }
        }
    }
}

fn port_text(port: &MixPort) -> String {
    match &port.active {
        Some(config) => format!(
            "mix port \"{}\", I/O handle {}, {} Hz, {}, {}",
            port.name,
            port.io_handle,
            config.sample_rate,
            names::encoding(config.format),
            names::channel_mask(config.channel_mask)
        ),
        None => format!(
            "mix port \"{}\", I/O handle {}, no active configuration",
            port.name, port.io_handle
        ),
    }
}

/// Compares the audio routes before a track was created with the routes
/// while it plays on `routed`.
pub(crate) fn route(
    before: Option<&AudioRoutes>,
    after: Option<&AudioRoutes>,
    routed: Option<i32>,
) -> RouteFinding {
    let (Some(before), Some(after)) = (before, after) else {
        return RouteFinding::Unread(
            "the audio patches are read only up to Android 8.1, through hidden APIs".to_owned(),
        );
    };
    let Some(routed) = routed else {
        return RouteFinding::Unread("the routed device is not known yet".to_owned());
    };
    let outputs = after
        .mix_ports
        .iter()
        .filter(|port| port.role == PORT_ROLE_SOURCE);
    let patched: Vec<&MixPort> = after
        .patches
        .iter()
        .filter(|patch| {
            patch
                .sinks
                .iter()
                .any(|sink| !sink.mix && sink.port_id == routed)
        })
        .flat_map(|patch| patch.sources.iter().filter(|source| source.mix))
        .filter_map(|source| outputs.clone().find(|port| port.id == source.port_id))
        .collect();
    let has_patch = !patched.is_empty();
    let feeding = if has_patch {
        patched
    } else {
        outputs.collect()
    };
    let (mut opened, mut existing) = (Vec::new(), Vec::new());
    for port in feeding {
        let known = before
            .mix_ports
            .iter()
            .any(|old| old.io_handle == port.io_handle);
        if known {
            existing.push(port.clone());
        } else {
            opened.push(port.clone());
        }
    }
    RouteFinding::Fed {
        patched: has_patch,
        opened,
        existing,
    }
}

/// Direct to HAL when Android opened one output for the track, at the file
/// rate, and patched it to the routed device.
fn route_evidence(route: &RouteFinding, source_rate: u32) -> Option<Evidence> {
    let RouteFinding::Fed {
        patched, opened, ..
    } = route
    else {
        return None;
    };
    let [port] = opened.as_slice() else {
        return None;
    };
    if port.active.as_ref()?.sample_rate != source_rate {
        return None;
    }
    let routing = if *patched {
        "and patched it to the routed device"
    } else {
        "while the track played; the policy reports no patches, so the output is told by its opening"
    };
    Some(Evidence::new(
        Certainty::DirectToHal,
        vec![
            format!(
                "Android opened an output for this track, {}, {routing}: the policy opens the mixer outputs at startup, and opens an output for a single track only when the track is direct",
                port_text(port)
            ),
            format!("the output runs at the file rate, {source_rate} Hz"),
            "the HAL or its DSP may still apply volume or processing".to_owned(),
        ],
    ))
}

/// An `AudioTrack` that asks for a direct output, judged by the audio
/// routes and by the direct probe.
pub(crate) fn direct_track(
    probe: Option<&DirectProbe>,
    status: &TrackStatus,
    source_rate: u32,
    route: &RouteFinding,
) -> Evidence {
    if let Some(evidence) = route_evidence(route, source_rate) {
        return evidence;
    }
    let by_probe = 'probe: {
        let Some(probe) = probe else {
            break 'probe Evidence::mixed("the direct probe could not run");
        };
        if probe.state != TRACK_STATE_INITIALIZED {
            break 'probe Evidence::mixed(format!(
                "the direct probe is not valid: track state {}",
                probe.state
            ));
        }
        if probe.performance_mode == PERFORMANCE_MODE_LOW_LATENCY {
            break 'probe Evidence::mixed("FAST track: it plays through the FastMixer");
        }
        if probe.result != TRACK_ERROR_INVALID_OPERATION {
            let mut reasons = vec![format!(
                "setPlaybackRate accepted a rate change (result {}): the track is not direct on the client side; a direct output the policy chose for it is not visible to this probe",
                probe.result
            )];
            if !probe.restored {
                reasons.push("the original playback rate could not be set back".to_owned());
            }
            break 'probe Evidence::new(Certainty::MixedOrResampledPossible, reasons);
        }
        let track_rate = status.sample_rate;
        if track_rate != source_rate {
            break 'probe Evidence::mixed(format!(
                "the track runs at {track_rate} Hz, the file at {source_rate} Hz"
            ));
        }
        Evidence::new(
            Certainty::DirectToHal,
            vec![
                "setPlaybackRate rejected a rate change on a track that is not FAST: the track is direct or offloaded to the HAL".to_owned(),
                format!("the track runs at the file rate, {source_rate} Hz"),
                "the HAL or its DSP may still apply volume or processing".to_owned(),
            ],
        )
    };
    if by_probe.certainty == Certainty::DirectToHal {
        return by_probe;
    }
    let mut reasons = vec![format!("audio routes: {}", route.text())];
    reasons.extend(by_probe.reasons);
    Evidence::new(Certainty::MixedOrResampledPossible, reasons)
}

/// An OpenSL ES player that asks for a direct output: only the audio
/// routes can tell.
#[cfg(target_os = "android")]
pub(crate) fn direct_player(route: &RouteFinding, source_rate: u32) -> Evidence {
    route_evidence(route, source_rate).unwrap_or_else(|| {
        Evidence::new(
            Certainty::MixedOrResampledPossible,
            vec![
                format!("audio routes: {}", route.text()),
                "the routing proxy of OpenSL ES cannot prove a direct path: setPlaybackRate succeeds on a track the policy promotes".to_owned(),
            ],
        )
    })
}

/// An `AudioTrack` with the bit-perfect mixer attributes of Android.
pub(crate) fn bit_perfect_mixer(
    requested: &MixerAttributes,
    status: &TrackStatus,
    device_id: i32,
) -> Evidence {
    let mut missing = Vec::new();
    if status.sample_rate != requested.sample_rate
        || status.encoding != requested.encoding
        || status.channel_count != 2
        || requested.channel_mask != CHANNEL_OUT_STEREO
    {
        missing.push("the track format differs from the mixer format".to_owned());
    }
    match status.routed_device_id {
        Some(routed) if routed == device_id => {}
        Some(routed) => missing.push(format!("the track is routed to device {routed}")),
        None => missing.push("the routed device is not known yet".to_owned()),
    }
    if missing.is_empty() {
        Evidence::new(
            Certainty::BitPerfectByAndroid,
            vec![
                "Android accepted the bit-perfect mixer attributes and reads them back".to_owned(),
                "the track matches the mixer rate, format and channels and is routed to the device"
                    .to_owned(),
            ],
        )
    } else {
        Evidence::new(Certainty::MixedOrResampledPossible, missing)
    }
}

/// What an AAudio stream granted.
#[cfg(target_os = "android")]
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct AaudioGrant {
    pub(crate) exclusive: bool,
    pub(crate) stream_rate: u32,
    /// Rate and format of the hardware, reported from Android 14.
    pub(crate) hardware: Option<(u32, Option<SampleFormat>)>,
    pub(crate) music_volume: i32,
    pub(crate) music_volume_max: i32,
}

/// An AAudio stream.
#[cfg(target_os = "android")]
pub(crate) fn aaudio(grant: &AaudioGrant, source_rate: u32, source_bits: u32) -> Evidence {
    if !grant.exclusive {
        return Evidence::mixed("shared stream: Android mixes it with the other streams");
    }
    if grant.stream_rate != source_rate {
        return Evidence::mixed(format!(
            "the stream runs at {} Hz, the file at {source_rate} Hz",
            grant.stream_rate
        ));
    }
    let Some((hardware_rate, hardware_format)) = grant.hardware else {
        return Evidence::mixed(
            "exclusive stream, but the hardware rate is reported only from Android 14: the AAudio client may convert",
        );
    };
    if hardware_rate != source_rate {
        return Evidence::mixed(format!(
            "the AAudio client converts {source_rate} Hz to the hardware rate {hardware_rate} Hz"
        ));
    }
    if !hardware_format.is_some_and(|format| format.carries(source_bits)) {
        return Evidence::mixed("the hardware format does not carry the file samples exactly");
    }
    if grant.music_volume < grant.music_volume_max {
        return Evidence::mixed(format!(
            "music volume {} of {}: the AAudio client scales the samples",
            grant.music_volume, grant.music_volume_max
        ));
    }
    Evidence::new(
        Certainty::DirectToHal,
        vec![
            "exclusive (MMAP) stream at the file rate, on hardware at the same rate and a format that carries the samples".to_owned(),
            "music volume at maximum".to_owned(),
            "the HAL or its DSP may still apply processing".to_owned(),
        ],
    )
}

/// An `AudioTrack` with the media attributes: the mixer of Android plays it.
pub(crate) fn mixed_track() -> Evidence {
    Evidence::mixed("a media track plays through the mixer of Android")
}

/// An OpenSL ES player: nothing in OpenSL ES proves the path.
#[cfg(target_os = "android")]
pub(crate) fn opensles() -> Evidence {
    Evidence::mixed(
        "OpenSL ES plays through an AudioTrack of the mixer and proves nothing about the path",
    )
}

#[cfg(test)]
mod tests {
    use super::{Certainty, Evidence, Gaps};

    #[test]
    fn gaps_go_to_the_app_as_numbers_and_to_the_log_as_words() {
        let gaps = Gaps {
            lost_packets: 2,
            underruns: 3,
        };
        let evidence = |certainty| Evidence::new(certainty, Vec::new()).with_gaps(gaps);
        let exact = evidence(Certainty::BitPerfectGuaranteed);
        assert_eq!(
            serde_json::json!([exact.certainty, exact.gaps]),
            serde_json::json!(["bitExactWithGaps", {"lostPackets": 2, "underruns": 3}])
        );
        assert_eq!(
            exact.to_string(),
            "bit-exact path, 2 packets lost, 3 underruns"
        );
        assert_eq!(
            evidence(Certainty::MixedOrResampledPossible).to_string(),
            "mixed/resampled possible"
        );
    }
}
