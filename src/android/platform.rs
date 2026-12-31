// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the library needs from the Java side of Android, and the data it gets
//! back.
//!
//! Some Android APIs exist only in Java: the device list of `AudioManager`,
//! `AudioTrack`, the mixer attributes, `UsbManager`. The application
//! implements them in the callbacks of `lux_android_init`, and
//! [`Platform`] wraps the callbacks, so the drivers reach them through
//! [`Platform`].
#![allow(unsafe_code)]

use std::sync::Arc;

use serde::Deserialize;

use crate::android::sink::Feed;
use crate::stream::Shared;

/// Java-only services the library drives. Every method can be called from any
/// thread; the implementation attaches the thread to the Java VM when needed.
pub trait Platform: Send + Sync {
    /// Identity of the device and system-wide audio properties.
    fn system(&self) -> Result<SystemInfo, String>;

    /// Audio output devices and attached USB audio devices.
    fn devices(&self) -> Result<Devices, String>;

    /// Attaches the calling thread to the Java VM for its whole life, which
    /// OpenSL ES needs to create its Java routing proxy.
    fn attach_current_thread(&self);

    /// `AudioTrack.getMinBufferSize`, in bytes, or the error code it returned.
    fn min_buffer_size(&self, sample_rate: u32, channel_mask: i32, encoding: i32) -> i32;

    /// Creates an `AudioTrack` routed to `request.device_id`.
    fn open_track(&self, request: &TrackRequest) -> Result<Box<dyn Track>, String>;

    /// Sets the bit-perfect mixer attributes on a device for media playback.
    /// Returns whether Android accepted them.
    fn set_bit_perfect_mixer(
        &self,
        device_id: i32,
        mixer: &MixerAttributes,
    ) -> Result<bool, String>;

    /// The preferred mixer attributes currently set for media on a device.
    fn preferred_mixer(&self, device_id: i32) -> Result<Option<MixerAttributes>, String>;

    /// Clears the preferred mixer attributes for media on a device.
    fn clear_mixer(&self, device_id: i32);

    /// Routes the Java routing proxy of an OpenSL ES player (a global
    /// reference to an `AudioRouting`) to a device.
    #[cfg(target_os = "android")]
    fn route_proxy(&self, proxy: JavaObject, device_id: i32) -> Result<bool, String>;

    /// Status of the `AudioTrack` behind an OpenSL ES routing proxy.
    #[cfg(target_os = "android")]
    fn proxy_status(&self, proxy: JavaObject) -> Result<TrackStatus, String>;

    /// The output of `getprop`: every system property the app can read.
    fn system_properties(&self) -> Result<String, String>;

    /// The audio ports and patches of the audio policy, through the hidden
    /// `AudioManager.listAudioPorts` and `listAudioPatches`. `None` from
    /// Android 9, which restricts hidden APIs.
    fn audio_routes(&self) -> Result<Option<AudioRoutes>, String>;

    /// The members of the framework audio classes, by reflection. `None`
    /// from Android 9, which restricts hidden APIs.
    fn framework_members(&self) -> Result<Option<Vec<ClassMembers>>, String>;

    /// The rows of the `Settings.System` and `Settings.Global` tables the
    /// app can read.
    fn settings(&self) -> Result<Vec<SettingRow>, String>;

    /// Asks the user for the permission to use a USB device.
    fn request_usb_permission(&self, device_name: &str) -> Result<(), String>;

    /// Opens a USB device with `UsbManager.openDevice` and returns the usbfs
    /// file descriptor of the connection, which stays open until
    /// [`Platform::close_usb_device`].
    fn open_usb_device(&self, device_name: &str) -> Result<i32, String>;

    /// Closes the connection of a descriptor from [`Platform::open_usb_device`].
    fn close_usb_device(&self, fd: i32);

    /// The outputs or their specifications changed outside a call of the
    /// app: the platform tells the app.
    fn outputs_changed(&self);
}

/// The memory a track writes from, which Java direct buffers cover: the
/// ring of the output and the silence of its feed. The track holds it until
/// it is released, so the memory outlives every write.
#[derive(Clone)]
pub struct TrackMemory {
    ring: Arc<Shared>,
    silence: Arc<[u8]>,
}

impl TrackMemory {
    /// The memory of what a stream plays.
    pub(crate) fn of(feed: &Feed) -> Self {
        Self {
            ring: feed.shared().clone(),
            silence: feed.silence(),
        }
    }

    /// The address and length of the ring.
    pub(crate) fn ring(&self) -> (*mut u8, usize) {
        let (data, capacity, frame_bytes, _, _) = self.ring.ring();
        (data, capacity as usize * frame_bytes as usize)
    }

    /// The address and length of the silence, which the track only reads.
    pub(crate) fn silence(&self) -> (*mut u8, usize) {
        (self.silence.as_ptr().cast_mut(), self.silence.len())
    }
}

/// A raw JNI global reference owned by someone else (OpenSL ES).
#[cfg(target_os = "android")]
#[derive(Clone, Copy, Debug)]
pub struct JavaObject(pub *mut std::ffi::c_void);

// SAFETY: a JNI global reference is valid on every thread.
#[cfg(target_os = "android")]
unsafe impl Send for JavaObject {}

/// An `AudioTrack` created by the platform. Its methods may be called from
/// different threads, one at a time per method.
pub trait Track: Send + Sync {
    /// Probes whether the track goes straight to the HAL: on a track that
    /// is not FAST, `setPlaybackRate` fails only on direct and offloaded
    /// tracks. Must be called before [`Track::play`].
    fn probe_direct(&self) -> Result<DirectProbe, String>;

    /// Takes the memory the track writes from, before its first write.
    fn attach(&self, memory: TrackMemory) -> Result<(), String>;

    fn play(&self) -> Result<(), String>;

    /// Writes up to `length` bytes of the ring from `offset` without
    /// blocking. Returns the bytes written, 0 when the track is full. A HW
    /// A/V sync track takes `timestamp_ns`, the presentation time of the
    /// first frame written.
    fn write(
        &self,
        offset: usize,
        length: usize,
        timestamp_ns: Option<i64>,
    ) -> Result<usize, String>;

    /// Writes up to `length` bytes of the silence from `offset` like
    /// [`Track::write`].
    fn write_silence(
        &self,
        offset: usize,
        length: usize,
        timestamp_ns: Option<i64>,
    ) -> Result<usize, String>;

    /// Stops at once, dropping the queued data.
    fn halt(&self);

    fn status(&self) -> Result<TrackStatus, String>;
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub(crate) sdk_int: i32,
    pub(crate) release: String,
    pub(crate) manufacturer: String,
    /// `Build.BRAND`.
    pub(crate) brand: String,
    pub(crate) model: String,
    pub(crate) device: String,
    pub(crate) fingerprint: String,
    /// `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE`.
    pub(crate) output_sample_rate: Option<String>,
    /// `AudioManager.PROPERTY_OUTPUT_FRAMES_PER_BUFFER`.
    pub(crate) output_frames_per_buffer: Option<String>,
    /// `AudioTrack.getNativeOutputSampleRate(STREAM_MUSIC)`.
    pub(crate) native_output_sample_rate: i32,
    pub(crate) music_volume: i32,
    pub(crate) music_volume_max: i32,
    /// `AudioManager.getDirectProfilesForAttributes` for media, Android 13 and newer.
    pub(crate) direct_profiles: Option<Vec<Profile>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Devices {
    pub(crate) android: Vec<AndroidDevice>,
    pub(crate) usb: Vec<UsbDevice>,
}

/// An `AudioDeviceInfo` output device.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AndroidDevice {
    pub(crate) id: i32,
    #[serde(rename = "type")]
    pub(crate) kind: i32,
    pub(crate) product_name: String,
    /// Android 9 and newer.
    pub(crate) address: Option<String>,
    pub(crate) sample_rates: Vec<u32>,
    pub(crate) channel_counts: Vec<u32>,
    pub(crate) channel_masks: Vec<i32>,
    pub(crate) channel_index_masks: Vec<i32>,
    pub(crate) encodings: Vec<i32>,
    /// `getAudioProfiles`, Android 12 and newer.
    pub(crate) profiles: Option<Vec<Profile>>,
    /// `AudioManager.getSupportedMixerAttributes`, Android 14 and newer.
    pub(crate) mixer_attributes: Option<Vec<MixerAttributes>>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    pub(crate) format: i32,
    pub(crate) sample_rates: Vec<u32>,
    pub(crate) channel_masks: Vec<i32>,
    pub(crate) channel_index_masks: Vec<i32>,
    pub(crate) encapsulation_type: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MixerAttributes {
    pub sample_rate: u32,
    pub encoding: i32,
    pub channel_mask: i32,
    pub(crate) behavior: i32,
}

/// An attached USB device with an audio interface, from `UsbManager`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsbDevice {
    /// usbfs path, the key of the device in `UsbManager`.
    pub(crate) name: String,
    pub(crate) vendor_id: u16,
    pub(crate) product_id: u16,
    pub(crate) manufacturer: Option<String>,
    pub(crate) product: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) audio_interfaces: u32,
    pub(crate) has_permission: bool,
}

#[derive(Clone, Debug)]
pub struct TrackRequest {
    pub device_id: i32,
    pub sample_rate: u32,
    /// `AudioFormat.ENCODING_*`.
    pub encoding: i32,
    /// `AudioFormat.CHANNEL_OUT_*`.
    pub channel_mask: i32,
    pub buffer_bytes: i32,
    /// Sets `AudioAttributes.FLAG_HW_AV_SYNC` and writes with timestamps.
    pub hw_av_sync: bool,
}

/// Outcome of [`Track::probe_direct`].
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectProbe {
    /// `AudioTrack.getState()` before the probe.
    pub(crate) state: i32,
    /// `AudioTrack.getPerformanceMode()`.
    pub(crate) performance_mode: i32,
    /// `setPlaybackRate(rate - 1)` result.
    pub(crate) result: i32,
    /// Whether the original rate was set back and read back.
    pub(crate) restored: bool,
    /// `AudioAttributes` flags the track was built with, by reflection up to Android 8.1.
    pub(crate) attribute_flags: Option<i32>,
    /// Output flags of the native track (`native_get_flags`), by reflection
    /// up to Android 8.1. Android adds no flag to them when the policy
    /// promotes the track to a direct output.
    pub(crate) output_flags: Option<i32>,
}

/// The audio ports and patches of the audio policy.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioRoutes {
    pub(crate) mix_ports: Vec<MixPort>,
    pub(crate) patches: Vec<AudioPatch>,
}

/// An `AudioMixPort`: an output stream of the HAL opened by the policy.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MixPort {
    pub(crate) id: i32,
    pub(crate) io_handle: i32,
    /// Name of the policy profile, the mix port of the configuration.
    pub(crate) name: String,
    /// `AudioPort.ROLE_*`: 1 is source, an output.
    pub(crate) role: i32,
    pub(crate) active: Option<PortConfig>,
}

/// An `AudioPortConfig`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortConfig {
    pub(crate) sample_rate: u32,
    /// `AudioFormat.ENCODING_*`; Android 8 reports 24-bit formats as float.
    pub(crate) format: i32,
    pub(crate) channel_mask: i32,
}

/// An `AudioPatch`: sources connected to sinks.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioPatch {
    pub(crate) sources: Vec<PatchEnd>,
    pub(crate) sinks: Vec<PatchEnd>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PatchEnd {
    /// Handle of the port; for a device port it is the `AudioDeviceInfo` id.
    pub(crate) port_id: i32,
    pub(crate) mix: bool,
    pub(crate) config: PortConfig,
}

/// Members of a framework class, as reflection lists them.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassMembers {
    pub(crate) class_name: String,
    /// Static integer constants, name and value.
    pub(crate) constants: Vec<(String, i64)>,
    /// Names of the other fields and of the methods.
    pub(crate) members: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingRow {
    pub(crate) table: String,
    pub(crate) name: String,
    pub(crate) value: String,
}

/// Read back from an `AudioTrack`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackStatus {
    /// `getSampleRate`, the configured rate. Zero on the routing proxy of an
    /// OpenSL ES player, whose Java fields are not filled in. The rate of
    /// the frames the player writes: on a native DSD track, four times the
    /// rate of the track.
    pub(crate) sample_rate: u32,
    /// `getPlaybackRate`, read from the native track.
    pub(crate) playback_rate: u32,
    pub(crate) encoding: i32,
    pub(crate) channel_count: u32,
    pub(crate) performance_mode: i32,
    pub(crate) routed_device_id: Option<i32>,
    pub(crate) underruns: i32,
    /// `getPlaybackHeadPosition`, frames.
    pub(crate) head_position: i64,
    pub(crate) buffer_frames: i32,
}

/// `AudioTrack.STATE_INITIALIZED`.
pub(crate) const TRACK_STATE_INITIALIZED: i32 = 1;
/// `AudioTrack.ERROR_INVALID_OPERATION`.
pub(crate) const TRACK_ERROR_INVALID_OPERATION: i32 = -3;
/// `AudioTrack.PERFORMANCE_MODE_LOW_LATENCY`.
pub(crate) const PERFORMANCE_MODE_LOW_LATENCY: i32 = 1;
/// `AudioMixerAttributes.MIXER_BEHAVIOR_BIT_PERFECT`.
pub(crate) const MIXER_BEHAVIOR_BIT_PERFECT: i32 = 1;
/// `AudioPort.ROLE_SOURCE`.
pub(crate) const PORT_ROLE_SOURCE: i32 = 1;
/// `AudioFormat.CHANNEL_OUT_STEREO`.
pub(crate) const CHANNEL_OUT_STEREO: i32 = 12;
