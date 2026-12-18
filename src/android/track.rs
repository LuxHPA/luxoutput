// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `AudioTrack` of a stream. The application creates it in its
//! `open_track` callback; the library plays, writes and reads it through
//! JNI, writing from direct buffers over the ring and the silence of the
//! feed, so a write allocates neither in Rust nor in Java.
#![allow(unsafe_code)]

use std::sync::{Arc, OnceLock};

use jni::errors::Error;
use jni::objects::{JMethodID, JObject};
use jni::refs::Global;
use jni::signature::{Primitive, ReturnType};
use jni::sys::jvalue;
use jni::{Env, JValue, JavaVM, jni_sig, jni_str};

use crate::android::callbacks::{Callbacks, parse, reply};
use crate::android::names;
use crate::android::platform::{DirectProbe, Track, TrackMemory, TrackStatus};

/// `AudioTrack.WRITE_NON_BLOCKING`.
const WRITE_NON_BLOCKING: i32 = 1;

/// The Java methods the library calls on an `AudioTrack`, resolved once.
pub(crate) struct Methods {
    play: JMethodID,
    pause: JMethodID,
    flush: JMethodID,
    release: JMethodID,
    /// `write(ByteBuffer, int, int)`.
    write: JMethodID,
    /// `write(ByteBuffer, int, int, long)`, for HW A/V sync.
    write_timed: JMethodID,
    /// `Buffer.position(int)`.
    position: JMethodID,
    /// `Buffer.limit(int)`.
    limit: JMethodID,
    sample_rate: JMethodID,
    playback_rate: JMethodID,
    audio_format: JMethodID,
    channel_count: JMethodID,
    performance_mode: JMethodID,
    routed_device: JMethodID,
    underrun_count: JMethodID,
    playback_head_position: JMethodID,
    buffer_size_in_frames: JMethodID,
    /// `AudioDeviceInfo.getId()`.
    device_id: JMethodID,
}

impl Methods {
    pub(crate) fn resolve(env: &mut Env) -> Result<Self, Error> {
        let track = jni_str!("android/media/AudioTrack");
        let buffer = jni_str!("java/nio/Buffer");
        Ok(Self {
            play: env.get_method_id(track, jni_str!("play"), jni_sig!("()V"))?,
            pause: env.get_method_id(track, jni_str!("pause"), jni_sig!("()V"))?,
            flush: env.get_method_id(track, jni_str!("flush"), jni_sig!("()V"))?,
            release: env.get_method_id(track, jni_str!("release"), jni_sig!("()V"))?,
            write: env.get_method_id(
                track,
                jni_str!("write"),
                jni_sig!("(Ljava/nio/ByteBuffer;II)I"),
            )?,
            write_timed: env.get_method_id(
                track,
                jni_str!("write"),
                jni_sig!("(Ljava/nio/ByteBuffer;IIJ)I"),
            )?,
            position: env.get_method_id(
                buffer,
                jni_str!("position"),
                jni_sig!("(I)Ljava/nio/Buffer;"),
            )?,
            limit: env.get_method_id(
                buffer,
                jni_str!("limit"),
                jni_sig!("(I)Ljava/nio/Buffer;"),
            )?,
            sample_rate: env.get_method_id(track, jni_str!("getSampleRate"), jni_sig!("()I"))?,
            playback_rate: env.get_method_id(
                track,
                jni_str!("getPlaybackRate"),
                jni_sig!("()I"),
            )?,
            audio_format: env.get_method_id(track, jni_str!("getAudioFormat"), jni_sig!("()I"))?,
            channel_count: env.get_method_id(
                track,
                jni_str!("getChannelCount"),
                jni_sig!("()I"),
            )?,
            performance_mode: env.get_method_id(
                track,
                jni_str!("getPerformanceMode"),
                jni_sig!("()I"),
            )?,
            routed_device: env.get_method_id(
                track,
                jni_str!("getRoutedDevice"),
                jni_sig!("()Landroid/media/AudioDeviceInfo;"),
            )?,
            underrun_count: env.get_method_id(
                track,
                jni_str!("getUnderrunCount"),
                jni_sig!("()I"),
            )?,
            playback_head_position: env.get_method_id(
                track,
                jni_str!("getPlaybackHeadPosition"),
                jni_sig!("()I"),
            )?,
            buffer_size_in_frames: env.get_method_id(
                track,
                jni_str!("getBufferSizeInFrames"),
                jni_sig!("()I"),
            )?,
            device_id: env.get_method_id(
                jni_str!("android/media/AudioDeviceInfo"),
                jni_str!("getId"),
                jni_sig!("()I"),
            )?,
        })
    }
}

/// Calls an `int` method without arguments.
fn int(env: &mut Env, object: &JObject, method: JMethodID) -> Result<i32, Error> {
    // SAFETY: every method passed here is an `()I` method of the class of
    // `object`.
    unsafe {
        env.call_method_unchecked(object, method, ReturnType::Primitive(Primitive::Int), &[])
    }?
    .i()
}

/// Calls a `void` method without arguments.
fn void(env: &mut Env, object: &JObject, method: JMethodID) -> Result<(), Error> {
    // SAFETY: every method passed here is a `()V` method of the class of
    // `object`.
    unsafe {
        env.call_method_unchecked(object, method, ReturnType::Primitive(Primitive::Void), &[])
    }?
    .v()
}

/// The status of an `AudioTrack`.
pub(crate) fn status(
    env: &mut Env,
    methods: &Methods,
    track: &JObject,
) -> Result<TrackStatus, Error> {
    // SAFETY: `getRoutedDevice` returns an `AudioDeviceInfo` or null.
    let device = unsafe {
        env.call_method_unchecked(track, methods.routed_device, ReturnType::Object, &[])
    }?
    .l()?;
    let routed_device_id = if device.is_null() {
        None
    } else {
        Some(int(env, &device, methods.device_id)?)
    };
    Ok(TrackStatus {
        sample_rate: int(env, track, methods.sample_rate)? as u32,
        playback_rate: int(env, track, methods.playback_rate)? as u32,
        encoding: int(env, track, methods.audio_format)?,
        channel_count: int(env, track, methods.channel_count)? as u32,
        performance_mode: int(env, track, methods.performance_mode)?,
        routed_device_id,
        underruns: int(env, track, methods.underrun_count)?,
        // The head position is an unsigned 32-bit count.
        head_position: i64::from(int(env, track, methods.playback_head_position)? as u32),
        buffer_frames: int(env, track, methods.buffer_size_in_frames)?,
    })
}

/// The text of a JNI failure, with the Java exception it caught.
pub(crate) fn describe(error: Error) -> String {
    match error {
        Error::CaughtJavaException { name, msg, .. } => format!("{name}: {msg}"),
        other => other.to_string(),
    }
}

/// The direct buffers a track writes from.
struct Buffers {
    ring: Global<JObject<'static>>,
    silence: Global<JObject<'static>>,
    silence_bytes: usize,
    /// The memory under the buffers, alive until the track is released.
    _memory: TrackMemory,
}

/// An `AudioTrack` of the application, released and deleted on drop.
pub(crate) struct JniTrack {
    vm: JavaVM,
    methods: Arc<Methods>,
    callbacks: Callbacks,
    track: Global<JObject<'static>>,
    buffers: OnceLock<Buffers>,
}

// SAFETY: the global references and the JavaVM are valid on every thread,
// and the application implements its callbacks for any thread.
unsafe impl Send for JniTrack {}
unsafe impl Sync for JniTrack {}

impl JniTrack {
    pub(crate) fn new(
        vm: JavaVM,
        methods: Arc<Methods>,
        callbacks: Callbacks,
        track: Global<JObject<'static>>,
    ) -> Self {
        Self {
            vm,
            methods,
            callbacks,
            track,
            buffers: OnceLock::new(),
        }
    }

    fn call<T>(
        &self,
        call: impl FnOnce(&mut Env, &JObject) -> Result<T, Error>,
    ) -> Result<T, String> {
        self.vm
            .attach_current_thread(|env| call(env, self.track.as_obj()))
            .map_err(describe)
    }

    /// Writes `length` bytes of `buffer` from `offset` without blocking.
    fn put(
        &self,
        buffer: &JObject,
        offset: usize,
        length: usize,
        timestamp_ns: Option<i64>,
    ) -> Result<usize, String> {
        let methods = &self.methods;
        let written = self.call(|env, track| {
            let limit = [JValue::Int((offset + length) as i32).as_jni()];
            let position = [JValue::Int(offset as i32).as_jni()];
            // SAFETY: `limit(int)` and `position(int)` of `java.nio.Buffer`,
            // which return the buffer.
            unsafe {
                env.call_method_unchecked(buffer, methods.limit, ReturnType::Object, &limit)?;
                env.call_method_unchecked(buffer, methods.position, ReturnType::Object, &position)?;
            }
            let size = JValue::Int(length as i32).as_jni();
            let mode = JValue::Int(WRITE_NON_BLOCKING).as_jni();
            let data = jvalue { l: buffer.as_raw() };
            // SAFETY: the two `write` methods of `AudioTrack` on a direct
            // `ByteBuffer`, with their arguments.
            unsafe {
                match timestamp_ns {
                    Some(timestamp) => env.call_method_unchecked(
                        track,
                        methods.write_timed,
                        ReturnType::Primitive(Primitive::Int),
                        &[data, size, mode, JValue::Long(timestamp).as_jni()],
                    ),
                    None => env.call_method_unchecked(
                        track,
                        methods.write,
                        ReturnType::Primitive(Primitive::Int),
                        &[data, size, mode],
                    ),
                }
            }?
            .i()
        })?;
        usize::try_from(written)
            .map_err(|_| format!("AudioTrack.write returned {}", names::track_error(written)))
    }

    fn buffers(&self) -> Result<&Buffers, String> {
        self.buffers
            .get()
            .ok_or_else(|| "the track has no memory to write from".to_owned())
    }
}

impl Track for JniTrack {
    fn probe_direct(&self) -> Result<DirectProbe, String> {
        let c = &self.callbacks;
        let track = self.track.as_obj().as_raw();
        parse(&reply("probe_direct", |keep, text| {
            // SAFETY: the callbacks of the application, with their context,
            // on the global reference of the track.
            unsafe { (c.probe_direct)(c.context, track.cast(), keep, text) }
        })?)
    }

    fn attach(&self, memory: TrackMemory) -> Result<(), String> {
        let buffers = self.call(move |env, _| {
            let (ring, ring_bytes) = memory.ring();
            let (silence, silence_bytes) = memory.silence();
            // SAFETY: the track holds `memory` in its buffers, and releases
            // the AudioTrack before it drops them: nothing reads the direct
            // buffers once the memory is gone.
            let ring = unsafe { env.new_direct_byte_buffer(ring, ring_bytes) }?;
            let silence = unsafe { env.new_direct_byte_buffer(silence, silence_bytes) }?;
            Ok(Buffers {
                ring: env.new_global_ref(JObject::from(ring))?,
                silence: env.new_global_ref(JObject::from(silence))?,
                silence_bytes,
                _memory: memory,
            })
        })?;
        self.buffers
            .set(buffers)
            .map_err(|_| "the track already has its memory".to_owned())
    }

    fn play(&self) -> Result<(), String> {
        self.call(|env, track| void(env, track, self.methods.play))
    }

    fn write(
        &self,
        offset: usize,
        length: usize,
        timestamp_ns: Option<i64>,
    ) -> Result<usize, String> {
        self.put(self.buffers()?.ring.as_obj(), offset, length, timestamp_ns)
    }

    fn write_silence(&self, length: usize, timestamp_ns: Option<i64>) -> Result<usize, String> {
        let buffers = self.buffers()?;
        let length = length.min(buffers.silence_bytes);
        self.put(buffers.silence.as_obj(), 0, length, timestamp_ns)
    }

    fn halt(&self) {
        if let Err(error) = self.call(|env, track| {
            void(env, track, self.methods.pause)?;
            void(env, track, self.methods.flush)
        }) {
            log::warn!("AudioTrack halt: {error}");
        }
    }

    fn status(&self) -> Result<TrackStatus, String> {
        self.call(|env, track| status(env, &self.methods, track))
    }
}

impl Drop for JniTrack {
    fn drop(&mut self) {
        if let Err(error) = self.call(|env, track| void(env, track, self.methods.release)) {
            log::warn!("AudioTrack release: {error}");
        }
    }
}
