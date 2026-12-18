// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The strategies that ask Android for a direct output to the built-in DAC,
//! without the mixer.
//!
//! No public API asks for a direct output with stereo PCM up to 192 kHz:
//! the Android policy opens one only on explicit request, and the Java and
//! OpenSL ES layers never pass the direct flag. Each strategy reaches it
//! another way:
//!
//! - **track offload**: the Qualcomm policy promotes a media `AudioTrack`
//!   with no output flags to a direct PCM output, when the policy declares
//!   one in the exact format of the track. Java adds the deep buffer flag
//!   to a media track with a buffer of 100 ms or more, which stops the
//!   promotion, so the buffer stays below that;
//! - **HW A/V sync**: `AudioAttributes.FLAG_HW_AV_SYNC` makes Android ask
//!   for a direct output that declares HW A/V sync, with no fallback to the
//!   mixer, and every write carries a timestamp header;
//! - **OpenSL ES track offload**: an OpenSL ES player in performance mode
//!   none has no output flags, as the track offload needs, and it is the
//!   only public path that submits 24-bit integer PCM before Android 12.
//!
//! The policy decides in all three cases; the stream reports what was
//! requested, what was granted and the evidence about the path.

use std::fmt::Write;

use crate::android::names;
use crate::android::platform::{AndroidDevice, AudioRoutes, Platform};
use crate::android::policy::AudioPolicy;

use super::builtin_dac::WIRED;
use super::{Availability, Driver};
/// A media track with a buffer this long, or longer, gets the deep buffer
/// flag from Java (`AudioTrack.shouldEnablePowerSaving`).
const DEEP_BUFFER_MILLIS: u32 = 100;
/// Buffer of a HW A/V sync track, in multiples of the minimum buffer.
const HW_AV_SYNC_BUFFER_MULTIPLIER: i32 = 4;
/// Largest buffer of a track offload, in multiples of the minimum buffer.
const TRACK_OFFLOAD_MAX_MULTIPLIER: i32 = 4;

/// The direct strategies built on `AudioTrack`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackStrategy {
    TrackOffload,
    HwAvSync,
}

pub(crate) fn availability(
    driver: Driver,
    device: &AndroidDevice,
    policy: &AudioPolicy,
) -> Availability {
    if !WIRED.contains(&device.kind) {
        return Availability::Unavailable(
            "offered on the wired headset, headphone and line outputs of the built-in DAC"
                .to_owned(),
        );
    }
    match driver {
        Driver::DirectHwAvSync if policy.readable() && !policy.declares_hw_av_sync() => {
            Availability::Unavailable(
                "the audio policy of the device declares no HW A/V sync output, and Android has no mixer fallback for it"
                    .to_owned(),
            )
        }
        Driver::DirectOpenSlEs => super::opensles_availability(),
        _ => Availability::Playable,
    }
}

/// Buffer of a direct Java track, in bytes: a HW A/V sync track has
/// attribute flags, which keep Java from adding the deep buffer flag; a
/// track offload stays below the deep buffer threshold.
pub(crate) fn buffer_bytes(
    hw_av_sync: bool,
    minimum: i32,
    sample_rate: u32,
    frame_bytes: usize,
) -> i32 {
    if hw_av_sync {
        return minimum * HW_AV_SYNC_BUFFER_MULTIPLIER;
    }
    let deep =
        (u64::from(sample_rate) * frame_bytes as u64 * u64::from(DEEP_BUFFER_MILLIS) / 1000) as i32;
    let buffer = (1..=TRACK_OFFLOAD_MAX_MULTIPLIER)
        .rev()
        .map(|multiple| minimum * multiple)
        .find(|bytes| *bytes < deep);
    buffer.unwrap_or_else(|| {
        log::warn!(
            "the minimum buffer, {minimum} bytes, reaches {DEEP_BUFFER_MILLIS} ms: Java gives the track the deep buffer flag"
        );
        minimum
    })
}

/// The audio routes, or `None` when they cannot be read.
pub(crate) fn read_routes(platform: &dyn Platform) -> Option<AudioRoutes> {
    match platform.audio_routes() {
        Ok(routes) => routes,
        Err(error) => {
            log::warn!("audio routes not read: {error}");
            None
        }
    }
}

/// Writes the audio routes to `out`, a line per mix port and per patch.
pub(crate) fn write_routes(out: &mut String, owner: &str, routes: &AudioRoutes) {
    for port in &routes.mix_ports {
        let _ = writeln!(
            out,
            "{owner}: mix port {} \"{}\": I/O handle {}, role {}, active {}",
            port.id,
            port.name,
            port.io_handle,
            port.role,
            port.active.as_ref().map_or_else(
                || "none".to_owned(),
                |config| format!(
                    "{} Hz, {}, {}",
                    config.sample_rate,
                    names::encoding(config.format),
                    names::channel_mask(config.channel_mask)
                )
            )
        );
    }
    for patch in &routes.patches {
        let ends = |ends: &[crate::android::platform::PatchEnd]| {
            ends.iter()
                .map(|end| {
                    format!(
                        "{} port {} at {} Hz",
                        if end.mix { "mix" } else { "device" },
                        end.port_id,
                        end.config.sample_rate
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(
            out,
            "{owner}: patch {} -> {}",
            ends(&patch.sources),
            ends(&patch.sinks)
        );
    }
}
