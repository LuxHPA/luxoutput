// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! AAudio driver, called through the NDK: shared streams, and exclusive
//! (MMAP) streams where the device offers them.
//!
//! The entry points are resolved at run time from `libaaudio.so`, so the
//! library loads on every Android version and uses the functions of newer
//! versions (the hardware rate and format of Android 14) where they exist.
//! AAudio is available from Android 8.0 (API 26), but on 8.0 it is not
//! reliable on every device: there it is offered only after a stream opens,
//! starts and calls back, and the outcome is logged.
#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use luxoutput_uac::{Runner, ThreadRunner};

use super::{Driver, Granted, Opened, PathCertainty, PlayRequest, Section, Stream, StreamPoll};
use crate::android::format::SampleFormat;
use crate::android::lock;
use crate::android::platform::Platform;
use crate::android::sink::Feed;
use crate::android::verify::{self, AaudioGrant, Certainty};
use crate::stream::Shared;

type Builder = c_void;
type RawStream = c_void;
type DataCallback = unsafe extern "C" fn(*mut RawStream, *mut c_void, *mut c_void, i32) -> i32;
type ErrorCallback = unsafe extern "C" fn(*mut RawStream, *mut c_void, i32);

const OK: i32 = 0;
/// `AAUDIO_UNSPECIFIED`.
const UNSPECIFIED: i32 = 0;
const DIRECTION_OUTPUT: i32 = 0;
const SHARING_EXCLUSIVE: i32 = 0;
const SHARING_SHARED: i32 = 1;
const PERFORMANCE_NONE: i32 = 10;
const PERFORMANCE_LOW_LATENCY: i32 = 12;
const CALLBACK_CONTINUE: i32 = 0;
const CALLBACK_STOP: i32 = 1;
const STATE_DISCONNECTED: i32 = 13;
const ERROR_DISCONNECTED: i32 = -899;
const FORMAT_I16: i32 = 1;
const FORMAT_FLOAT: i32 = 2;
const FORMAT_I24_PACKED: i32 = 3;
const FORMAT_I32: i32 = 4;
const RTLD_NOW: c_int = 2;
const START_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// The music volume is read at most this often while an exclusive stream
/// plays.
const MUSIC_VOLUME_PERIOD: Duration = Duration::from_secs(1);

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn sched_getscheduler(pid: c_int) -> c_int;
}

/// The AAudio entry points of the running system.
struct Api {
    create_builder: unsafe extern "C" fn(*mut *mut Builder) -> i32,
    set_device_id: unsafe extern "C" fn(*mut Builder, i32),
    set_sample_rate: unsafe extern "C" fn(*mut Builder, i32),
    set_channel_count: unsafe extern "C" fn(*mut Builder, i32),
    set_format: unsafe extern "C" fn(*mut Builder, i32),
    set_sharing_mode: unsafe extern "C" fn(*mut Builder, i32),
    set_direction: unsafe extern "C" fn(*mut Builder, i32),
    set_performance_mode: unsafe extern "C" fn(*mut Builder, i32),
    set_data_callback: unsafe extern "C" fn(*mut Builder, Option<DataCallback>, *mut c_void),
    set_error_callback: unsafe extern "C" fn(*mut Builder, Option<ErrorCallback>, *mut c_void),
    open_stream: unsafe extern "C" fn(*mut Builder, *mut *mut RawStream) -> i32,
    delete_builder: unsafe extern "C" fn(*mut Builder) -> i32,
    close: unsafe extern "C" fn(*mut RawStream) -> i32,
    request_start: unsafe extern "C" fn(*mut RawStream) -> i32,
    request_stop: unsafe extern "C" fn(*mut RawStream) -> i32,
    state: unsafe extern "C" fn(*mut RawStream) -> i32,
    sample_rate: unsafe extern "C" fn(*mut RawStream) -> i32,
    channel_count: unsafe extern "C" fn(*mut RawStream) -> i32,
    format: unsafe extern "C" fn(*mut RawStream) -> i32,
    sharing_mode: unsafe extern "C" fn(*mut RawStream) -> i32,
    performance_mode: unsafe extern "C" fn(*mut RawStream) -> i32,
    device_id: unsafe extern "C" fn(*mut RawStream) -> i32,
    frames_per_burst: unsafe extern "C" fn(*mut RawStream) -> i32,
    buffer_size: unsafe extern "C" fn(*mut RawStream) -> i32,
    buffer_capacity: unsafe extern "C" fn(*mut RawStream) -> i32,
    xrun_count: unsafe extern "C" fn(*mut RawStream) -> i32,
    frames_read: unsafe extern "C" fn(*mut RawStream) -> i64,
    result_text: unsafe extern "C" fn(i32) -> *const c_char,
    /// Android 14 and newer.
    hardware_sample_rate: Option<unsafe extern "C" fn(*mut RawStream) -> i32>,
    hardware_channel_count: Option<unsafe extern "C" fn(*mut RawStream) -> i32>,
    hardware_format: Option<unsafe extern "C" fn(*mut RawStream) -> i32>,
}

/// Reads a symbol address as the function pointer type `F`.
///
/// # Safety
///
/// `F` must be the function pointer type of the symbol.
unsafe fn function<F: Copy>(address: *mut c_void) -> F {
    assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: same size, and the caller guarantees the type.
    unsafe { std::mem::transmute_copy(&address) }
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: dlopen with a NUL-terminated name.
        let library = unsafe { dlopen(c"libaaudio.so".as_ptr(), RTLD_NOW) };
        if library.is_null() {
            return Err("libaaudio.so is not on this system".to_owned());
        }
        let symbol = |name: &CStr| {
            // SAFETY: dlsym on a handle from dlopen, with a NUL-terminated name.
            let address = unsafe { dlsym(library, name.as_ptr()) };
            (!address.is_null()).then_some(address)
        };
        macro_rules! required {
            ($name:literal) => {
                match symbol($name) {
                    // SAFETY: the symbol is the AAudio function of that name,
                    // whose C signature the field type declares.
                    Some(address) => unsafe { function(address) },
                    None => return Err(format!("libaaudio.so has no {}", $name.to_string_lossy())),
                }
            };
        }
        macro_rules! optional {
            ($name:literal) => {
                // SAFETY: as for `required!`.
                symbol($name).map(|address| unsafe { function(address) })
            };
        }
        Ok(Api {
            create_builder: required!(c"AAudio_createStreamBuilder"),
            set_device_id: required!(c"AAudioStreamBuilder_setDeviceId"),
            set_sample_rate: required!(c"AAudioStreamBuilder_setSampleRate"),
            set_channel_count: required!(c"AAudioStreamBuilder_setChannelCount"),
            set_format: required!(c"AAudioStreamBuilder_setFormat"),
            set_sharing_mode: required!(c"AAudioStreamBuilder_setSharingMode"),
            set_direction: required!(c"AAudioStreamBuilder_setDirection"),
            set_performance_mode: required!(c"AAudioStreamBuilder_setPerformanceMode"),
            set_data_callback: required!(c"AAudioStreamBuilder_setDataCallback"),
            set_error_callback: required!(c"AAudioStreamBuilder_setErrorCallback"),
            open_stream: required!(c"AAudioStreamBuilder_openStream"),
            delete_builder: required!(c"AAudioStreamBuilder_delete"),
            close: required!(c"AAudioStream_close"),
            request_start: required!(c"AAudioStream_requestStart"),
            request_stop: required!(c"AAudioStream_requestStop"),
            state: required!(c"AAudioStream_getState"),
            sample_rate: required!(c"AAudioStream_getSampleRate"),
            channel_count: required!(c"AAudioStream_getChannelCount"),
            format: required!(c"AAudioStream_getFormat"),
            sharing_mode: required!(c"AAudioStream_getSharingMode"),
            performance_mode: required!(c"AAudioStream_getPerformanceMode"),
            device_id: required!(c"AAudioStream_getDeviceId"),
            frames_per_burst: required!(c"AAudioStream_getFramesPerBurst"),
            buffer_size: required!(c"AAudioStream_getBufferSizeInFrames"),
            buffer_capacity: required!(c"AAudioStream_getBufferCapacityInFrames"),
            xrun_count: required!(c"AAudioStream_getXRunCount"),
            frames_read: required!(c"AAudioStream_getFramesRead"),
            result_text: required!(c"AAudio_convertResultToText"),
            hardware_sample_rate: optional!(c"AAudioStream_getHardwareSampleRate"),
            hardware_channel_count: optional!(c"AAudioStream_getHardwareChannelCount"),
            hardware_format: optional!(c"AAudioStream_getHardwareFormat"),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Whether AAudio can play on this system. On Android 8.0 the first call
/// opens, starts and stops a silent stream and caches the outcome.
pub(crate) fn availability(sdk_int: i32) -> Result<(), String> {
    let api = api()?;
    if sdk_int > 26 {
        return Ok(());
    }
    static PROBE: OnceLock<Result<(), String>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let outcome = start_probe(api);
            match &outcome {
                Ok(()) => log::info!(
                    "AAudio on Android 8.0: a test stream opened, started and called back"
                ),
                Err(reason) => log::warn!("AAudio on Android 8.0 is not offered: {reason}"),
            }
            outcome
        })
        .clone()
}

/// Specifications of AAudio on a device, read from a shared and an
/// exclusive stream opened without a format, then closed.
pub(crate) fn device_section(device_id: i32) -> Section {
    let mut section = Section::new("AAudio on this device");
    let api = match api() {
        Ok(api) => api,
        Err(reason) => {
            section.item("AAudio", reason);
            return section;
        }
    };
    let shared = Config {
        device_id,
        exclusive: false,
        performance: PERFORMANCE_NONE,
        format: None,
    };
    match StreamHandle::open(api, &shared, None) {
        Ok(stream) => {
            section.item(
                "Native sample rate",
                format!("{} Hz", stream.get(api.sample_rate)),
            );
            section.item("Native format", format_name(stream.get(api.format)));
            section.item("Native channels", stream.get(api.channel_count).to_string());
            section.item(
                "Frames per burst",
                stream.get(api.frames_per_burst).to_string(),
            );
            section.item(
                "Buffer capacity",
                format!("{} frames", stream.get(api.buffer_capacity)),
            );
            section.item(
                "Performance mode",
                performance_name(stream.get(api.performance_mode)),
            );
            if let Some(text) = hardware_text(api, &stream) {
                section.item("Hardware", text);
            }
        }
        Err(error) => section.item("Shared stream", error),
    }
    let exclusive = Config {
        device_id,
        exclusive: true,
        performance: PERFORMANCE_NONE,
        format: None,
    };
    let value = match StreamHandle::open(api, &exclusive, None) {
        Ok(stream) if stream.get(api.sharing_mode) == SHARING_EXCLUSIVE => format!(
            "granted: {} Hz, {}, burst {} frames",
            stream.get(api.sample_rate),
            format_name(stream.get(api.format)),
            stream.get(api.frames_per_burst)
        ),
        Ok(_) => "not granted: AAudio opened a shared stream".to_owned(),
        Err(error) => format!("open failed: {error}"),
    };
    section.item("Exclusive (MMAP)", value);
    section
}

/// Opens a stream that plays the request on its device.
pub(crate) fn open(request: &PlayRequest, exclusive: bool) -> Result<Opened, String> {
    let api = api()?;
    let taken = Driver::AAudioShared.sample_formats(request.system.sdk_int);
    let formats = request.carriers(|format| taken.contains(&format));
    let mut failures = Vec::new();
    for format in formats {
        let config = Config {
            device_id: request.device.id,
            exclusive,
            performance: PERFORMANCE_NONE,
            format: Some((format, request.sample_rate, request.channels)),
        };
        log::info!(
            "AAudio request: device {}, {} Hz, {}, {} channels, {}",
            request.device.id,
            request.sample_rate,
            format.name(),
            request.channels,
            if exclusive {
                "exclusive, low latency"
            } else {
                "shared, no performance mode"
            }
        );
        let callback = Box::new(CallbackState {
            buffer: UnsafeCell::new(None),
            frame_bytes: AtomicUsize::new(format.bytes() * request.channels as usize),
            error: AtomicI32::new(OK),
            calls: AtomicU32::new(0),
        });
        let stream = match StreamHandle::open(api, &config, Some(callback.callbacks())) {
            Ok(stream) => stream,
            Err(error) => {
                log::warn!("AAudio refused {}: {error}", format.name());
                failures.push(format!("{}: {error}", format.name()));
                continue;
            }
        };
        let granted_format = stream.get(api.format);
        if granted_format != format_code(format) {
            failures.push(format!(
                "{}: AAudio granted {}",
                format.name(),
                format_name(granted_format)
            ));
            continue;
        }
        let granted_rate = stream.get(api.sample_rate);
        let granted_channels = stream.get(api.channel_count);
        if granted_rate != request.sample_rate as i32 || granted_channels != request.channels as i32
        {
            return Err(format!(
                "AAudio granted {granted_rate} Hz and {granted_channels} channels for {} Hz and {} channels",
                request.sample_rate, request.channels
            ));
        }
        // AAudio reports 0, unspecified, while the route of a stream is not
        // known yet, as on the legacy path before it starts.
        let granted_device = stream.get(api.device_id);
        if granted_device != UNSPECIFIED && granted_device != request.device.id {
            return Err(format!(
                "AAudio routed the stream to device {granted_device} instead of device {}",
                request.device.id
            ));
        }
        let stream = AaudioStream {
            api,
            stream,
            callback,
            ring: None,
            source_format: request.source_format(),
            source_rate: request.sample_rate,
            source_bits: request.bits,
            exclusive_requested: exclusive,
            requested_device: request.device.id,
            format,
            platform: request.platform.clone(),
            music_volume: (request.system.music_volume, request.system.music_volume_max),
            music_volume_read_at: Instant::now(),
            path_certainty: PathCertainty::default(),
        };
        let granted = stream.granted();
        return Ok(Opened {
            stream: Box::new(stream),
            granted,
        });
    }
    Err(format!(
        "AAudio refused every format: {}",
        failures.join("; ")
    ))
}

struct Config {
    device_id: i32,
    exclusive: bool,
    /// Performance mode of a shared stream; an exclusive one is low latency.
    performance: i32,
    /// Format, rate and channels; `None` leaves them to AAudio.
    format: Option<(SampleFormat, u32, u32)>,
}

/// The callbacks of a stream and the state they are handed, which outlives
/// the stream.
struct Callbacks {
    data: DataCallback,
    error: Option<ErrorCallback>,
    user: *mut c_void,
}

/// State shared with the callbacks, which only touch atomics and the buffer.
struct CallbackState {
    /// The feed, which the stream installs before it starts; from then on
    /// only the data callback touches it.
    buffer: UnsafeCell<Option<Feed>>,
    frame_bytes: AtomicUsize,
    error: AtomicI32,
    calls: AtomicU32,
}

impl CallbackState {
    fn callbacks(&self) -> Callbacks {
        Callbacks {
            data: on_data,
            error: Some(on_error),
            user: ptr::from_ref(self).cast_mut().cast(),
        }
    }
}

unsafe extern "C" fn on_data(
    _stream: *mut RawStream,
    user: *mut c_void,
    audio: *mut c_void,
    frames: i32,
) -> i32 {
    // SAFETY: `user` is the `CallbackState` the stream was opened with,
    // which outlives the stream; `audio` holds `frames` frames.
    let state = unsafe { &*user.cast::<CallbackState>() };
    let bytes = frames.max(0) as usize * state.frame_bytes.load(Ordering::Relaxed);
    if !audio.is_null() && bytes > 0 {
        // SAFETY: as above.
        let out = unsafe { std::slice::from_raw_parts_mut(audio.cast::<u8>(), bytes) };
        // SAFETY: the data callback alone touches the installed feed.
        match unsafe { &mut *state.buffer.get() } {
            Some(feed) => feed.read(out),
            None => out.fill(0),
        }
    }
    state.calls.fetch_add(1, Ordering::Relaxed);
    CALLBACK_CONTINUE
}

unsafe extern "C" fn on_error(_stream: *mut RawStream, user: *mut c_void, error: i32) {
    // SAFETY: as in `on_data`.
    let state = unsafe { &*user.cast::<CallbackState>() };
    state.error.store(error, Ordering::Release);
}

/// An open AAudio stream, closed on drop.
struct StreamHandle {
    api: &'static Api,
    raw: *mut RawStream,
}

// SAFETY: AAudio streams can be used from any thread.
unsafe impl Send for StreamHandle {}

impl StreamHandle {
    fn open(
        api: &'static Api,
        config: &Config,
        callbacks: Option<Callbacks>,
    ) -> Result<Self, String> {
        let mut builder = ptr::null_mut();
        // SAFETY: AAudio builder calls on a builder created here and
        // deleted before returning; the callback state outlives the stream.
        unsafe {
            check(api, (api.create_builder)(&mut builder))?;
            (api.set_direction)(builder, DIRECTION_OUTPUT);
            (api.set_device_id)(builder, config.device_id);
            if let Some((format, rate, channels)) = config.format {
                (api.set_format)(builder, format_code(format));
                (api.set_sample_rate)(builder, rate as i32);
                (api.set_channel_count)(builder, channels as i32);
            }
            if config.exclusive {
                // AAudio tries MMAP only for low-latency streams.
                (api.set_sharing_mode)(builder, SHARING_EXCLUSIVE);
                (api.set_performance_mode)(builder, PERFORMANCE_LOW_LATENCY);
            } else {
                (api.set_sharing_mode)(builder, SHARING_SHARED);
                (api.set_performance_mode)(builder, config.performance);
            }
            if let Some(callbacks) = callbacks {
                (api.set_data_callback)(builder, Some(callbacks.data), callbacks.user);
                (api.set_error_callback)(builder, callbacks.error, callbacks.user);
            }
            let mut raw = ptr::null_mut();
            let result = (api.open_stream)(builder, &mut raw);
            (api.delete_builder)(builder);
            check(api, result)?;
            Ok(Self { api, raw })
        }
    }

    fn get(&self, getter: unsafe extern "C" fn(*mut RawStream) -> i32) -> i32 {
        // SAFETY: an AAudio getter on an open stream.
        unsafe { getter(self.raw) }
    }

    fn start(&self) -> Result<(), String> {
        // SAFETY: an open stream.
        check(self.api, unsafe { (self.api.request_start)(self.raw) })
    }

    fn stop(&self) {
        // SAFETY: an open stream.
        unsafe { (self.api.request_stop)(self.raw) };
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        // SAFETY: closes the stream once; AAudio stops the callbacks first.
        unsafe { (self.api.close)(self.raw) };
    }
}

fn check(api: &Api, result: i32) -> Result<(), String> {
    if result >= OK {
        Ok(())
    } else {
        Err(result_text(api, result))
    }
}

fn result_text(api: &Api, result: i32) -> String {
    // SAFETY: AAudio returns a static NUL-terminated string.
    let text = unsafe { CStr::from_ptr((api.result_text)(result)) };
    format!("{} ({result})", text.to_string_lossy())
}

fn start_probe(api: &'static Api) -> Result<(), String> {
    let config = Config {
        device_id: 0,
        exclusive: false,
        performance: PERFORMANCE_NONE,
        format: None,
    };
    let callback = CallbackState {
        buffer: UnsafeCell::new(None),
        frame_bytes: AtomicUsize::new(0),
        error: AtomicI32::new(OK),
        calls: AtomicU32::new(0),
    };
    let stream = StreamHandle::open(api, &config, Some(callback.callbacks()))?;
    let frame_bytes = format_of_code(stream.get(api.format)).map_or(0, SampleFormat::bytes)
        * stream.get(api.channel_count).max(0) as usize;
    callback.frame_bytes.store(frame_bytes, Ordering::Relaxed);
    stream.start()?;
    let started = Instant::now();
    while callback.calls.load(Ordering::Relaxed) == 0 && started.elapsed() < START_PROBE_TIMEOUT {
        std::thread::sleep(Duration::from_millis(10));
    }
    stream.stop();
    let calls = callback.calls.load(Ordering::Relaxed);
    drop(stream);
    if calls == 0 {
        Err("a started stream never called back".to_owned())
    } else {
        Ok(())
    }
}

/// How long the silent stream of [`CallbackRunner`] may take to call back
/// before the loop runs on a thread of its own.
const RUNNER_CALLBACK_TIMEOUT: Duration = Duration::from_secs(1);

/// Runs the loop of a USB stream inside the data callback of a silent,
/// low-latency stream on the default output, the thread Android schedules
/// in real time for audio; where no stream opens or calls back in time, on
/// a thread of its own. The silent stream stops once the loop returns.
pub(crate) struct CallbackRunner;

/// The loop of a stream, which the data callback takes once.
struct RunnerState {
    work: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Set once the data callback has taken the loop.
    called: AtomicBool,
    frame_bytes: usize,
}

/// The silent stream and the state its callback runs from; the stream is
/// declared first, so that it closes before the state is dropped.
struct RunnerGuard {
    _stream: StreamHandle,
    _state: Box<RunnerState>,
}

unsafe extern "C" fn on_runner_data(
    _stream: *mut RawStream,
    user: *mut c_void,
    audio: *mut c_void,
    frames: i32,
) -> i32 {
    // SAFETY: `user` is the `RunnerState` the stream was opened with, which
    // outlives the stream.
    let state = unsafe { &*user.cast::<RunnerState>() };
    let work = state
        .work
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    state.called.store(true, Ordering::Release);
    if let Some(work) = work {
        // SAFETY: querying the policy of the calling thread.
        let policy = unsafe { sched_getscheduler(0) };
        log::info!("USB stream loop on the AAudio callback thread, scheduling policy {policy}");
        work();
    }
    let bytes = frames.max(0) as usize * state.frame_bytes;
    if !audio.is_null() && bytes > 0 {
        // SAFETY: `audio` holds `frames` frames.
        unsafe { ptr::write_bytes(audio.cast::<u8>(), 0, bytes) };
    }
    CALLBACK_STOP
}

impl Runner for CallbackRunner {
    fn run(&self, work: Box<dyn FnOnce() + Send>) -> std::io::Result<Box<dyn Send>> {
        let state = Box::new(RunnerState {
            work: Mutex::new(Some(work)),
            called: AtomicBool::new(false),
            frame_bytes: 4,
        });
        let started = api().and_then(|api| {
            let config = Config {
                device_id: 0,
                exclusive: false,
                performance: PERFORMANCE_LOW_LATENCY,
                format: Some((SampleFormat::I16, 48000, 2)),
            };
            let callbacks = Callbacks {
                data: on_runner_data,
                error: None,
                user: ptr::from_ref(state.as_ref()).cast_mut().cast(),
            };
            let stream = StreamHandle::open(api, &config, Some(callbacks))?;
            stream.start()?;
            let opened = Instant::now();
            while !state.called.load(Ordering::Acquire)
                && opened.elapsed() < RUNNER_CALLBACK_TIMEOUT
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(stream)
        });
        let work = lock(&state.work).take();
        let Some(work) = work else {
            return Ok(Box::new(RunnerGuard {
                _stream: started.map_err(std::io::Error::other)?,
                _state: state,
            }));
        };
        match started {
            Ok(_) => log::warn!(
                "the silent AAudio stream did not call back: USB stream loop on a thread of its own"
            ),
            Err(error) => {
                log::warn!(
                    "no silent AAudio stream ({error}): USB stream loop on a thread of its own"
                )
            }
        }
        ThreadRunner.run(work)
    }
}

struct AaudioStream {
    api: &'static Api,
    /// Declared before `callback`: the stream closes before the state it
    /// calls back into is dropped.
    stream: StreamHandle,
    callback: Box<CallbackState>,
    /// The ring the callback reads, once the stream started.
    ring: Option<Arc<Shared>>,
    source_format: String,
    source_rate: u32,
    source_bits: u32,
    exclusive_requested: bool,
    requested_device: i32,
    format: SampleFormat,
    platform: Arc<dyn Platform>,
    /// The music volume of Android and its maximum, which scale the samples of
    /// an exclusive stream.
    music_volume: (i32, i32),
    music_volume_read_at: Instant,
    /// The certainty of the path, decided again when the grant changes.
    path_certainty: PathCertainty<AaudioGrant>,
}

impl AaudioStream {
    /// What the stream granted, as the evidence weighs it.
    fn grant(&self) -> AaudioGrant {
        let api = self.api;
        let stream = &self.stream;
        AaudioGrant {
            exclusive: stream.get(api.sharing_mode) == SHARING_EXCLUSIVE,
            stream_rate: stream.get(api.sample_rate).max(0) as u32,
            hardware: api
                .hardware_sample_rate
                .zip(api.hardware_format)
                .map(|(rate, format)| {
                    (
                        stream.get(rate).max(0) as u32,
                        format_of_code(stream.get(format)),
                    )
                }),
            music_volume: self.music_volume.0,
            music_volume_max: self.music_volume.1,
        }
    }

    /// The underruns of the stream and the silence the ring played.
    fn gaps(&self) -> verify::Gaps {
        verify::Gaps::android(
            self.stream.get(self.api.xrun_count).max(0) as u64,
            self.ring.as_ref().map_or(0, |ring| ring.status().silence),
        )
    }
}

impl Stream for AaudioStream {
    fn start(&mut self, feed: Feed) -> Result<(), String> {
        self.ring = Some(feed.shared().clone());
        // SAFETY: the stream has not started, so no callback reads the feed.
        unsafe { *self.callback.buffer.get() = Some(feed) };
        self.stream.start()
    }

    fn poll(&mut self) -> StreamPoll {
        let api = self.api;
        if self.exclusive_requested && self.music_volume_read_at.elapsed() >= MUSIC_VOLUME_PERIOD {
            self.music_volume_read_at = Instant::now();
            match self.platform.system() {
                Ok(system) => {
                    self.music_volume = (system.music_volume, system.music_volume_max);
                }
                Err(error) => log::warn!("music volume not read: {error}"),
            }
        }
        // SAFETY: an open stream.
        let frames_read = unsafe { (api.frames_read)(self.stream.raw) }.max(0) as u64;
        let error = self.callback.error.load(Ordering::Acquire);
        let disconnected =
            error == ERROR_DISCONNECTED || self.stream.get(api.state) == STATE_DISCONNECTED;
        let failure = if error != OK {
            Some(format!("AAudio stream error: {}", result_text(api, error)))
        } else if disconnected {
            Some("AAudio stream disconnected".to_owned())
        } else {
            None
        };
        StreamPoll {
            frames_played: frames_read,
            failure,
            device_lost: disconnected,
            hardware_volume: None,
        }
    }

    fn granted(&self) -> Granted {
        let api = self.api;
        let stream = &self.stream;
        let grant = self.grant();
        let (exclusive, sample_rate) = (grant.exclusive, grant.stream_rate);
        let mut facts = vec![
            ("Source".to_owned(), self.source_format.clone()),
            ("Sent as".to_owned(), self.format.name().to_owned()),
            (
                "Sharing mode".to_owned(),
                format!(
                    "{} (requested {})",
                    if exclusive {
                        "exclusive (MMAP)"
                    } else {
                        "shared"
                    },
                    if self.exclusive_requested {
                        "exclusive"
                    } else {
                        "shared"
                    }
                ),
            ),
            (
                "Performance mode".to_owned(),
                performance_name(stream.get(api.performance_mode)),
            ),
            ("Stream sample rate".to_owned(), format!("{sample_rate} Hz")),
            (
                "Stream format".to_owned(),
                format_name(stream.get(api.format)),
            ),
            (
                "Stream channels".to_owned(),
                stream.get(api.channel_count).to_string(),
            ),
        ];
        facts.extend(hardware_text(api, stream).map(|text| ("Hardware".to_owned(), text)));
        facts.extend([
            (
                "Frames per burst".to_owned(),
                stream.get(api.frames_per_burst).to_string(),
            ),
            (
                "Buffer".to_owned(),
                format!(
                    "{} of {} frames",
                    stream.get(api.buffer_size),
                    stream.get(api.buffer_capacity)
                ),
            ),
            (
                "Requested device".to_owned(),
                self.requested_device.to_string(),
            ),
            (
                "Routed device".to_owned(),
                stream.get(api.device_id).to_string(),
            ),
            (
                "Music volume".to_owned(),
                format!("{} of {}", grant.music_volume, grant.music_volume_max),
            ),
        ]);
        let evidence =
            verify::aaudio(&grant, self.source_rate, self.source_bits).with_gaps(self.gaps());
        Granted { facts, evidence }
    }

    fn certainty(&mut self) -> Certainty {
        let grant = self.grant();
        let (source_rate, source_bits) = (self.source_rate, self.source_bits);
        let certainty = self.path_certainty.get(grant, || {
            verify::aaudio(&grant, source_rate, source_bits).certainty
        });
        self.gaps().certainty(certainty)
    }

    fn stop(&mut self) {
        self.stream.stop();
    }
}

/// The hardware format of a stream, which Android reports from Android 14.
fn hardware_text(api: &Api, stream: &StreamHandle) -> Option<String> {
    match (
        api.hardware_sample_rate,
        api.hardware_format,
        api.hardware_channel_count,
    ) {
        (Some(rate), Some(format), Some(channels)) => Some(format!(
            "{} Hz, {}, {} channels",
            stream.get(rate),
            format_name(stream.get(format)),
            stream.get(channels)
        )),
        _ => None,
    }
}

fn format_code(format: SampleFormat) -> i32 {
    match format {
        SampleFormat::I16 => FORMAT_I16,
        SampleFormat::I24Packed => FORMAT_I24_PACKED,
        SampleFormat::I32 => FORMAT_I32,
        SampleFormat::F32 => FORMAT_FLOAT,
    }
}

fn format_of_code(code: i32) -> Option<SampleFormat> {
    match code {
        FORMAT_I16 => Some(SampleFormat::I16),
        FORMAT_I24_PACKED => Some(SampleFormat::I24Packed),
        FORMAT_I32 => Some(SampleFormat::I32),
        FORMAT_FLOAT => Some(SampleFormat::F32),
        _ => None,
    }
}

fn format_name(code: i32) -> String {
    format_of_code(code).map_or_else(
        || format!("format {code}"),
        |format| format.name().to_owned(),
    )
}

fn performance_name(mode: i32) -> String {
    match mode {
        10 => "none".to_owned(),
        11 => "power saving".to_owned(),
        12 => "low latency".to_owned(),
        13 => "power saving, offloaded".to_owned(),
        _ => format!("mode {mode}"),
    }
}
