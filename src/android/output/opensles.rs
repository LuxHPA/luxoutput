// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! OpenSL ES driver, called through the NDK, available on every supported
//! Android version.
//!
//! A player is an Android simple buffer queue of chunks, which its callback
//! fills from the feed and queues again as they play. OpenSL ES cannot choose
//! a device: the player is routed through its Java routing proxy, an
//! `AudioTrack` that also reports the rate, the format, the underruns and
//! the routed device of the track behind the player.
#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::{Driver, Granted, Opened, PathCertainty, PlayRequest, Stream, StreamPoll};
use crate::android::format::SampleFormat;
use crate::android::platform::{AudioRoutes, JavaObject, Platform, TrackStatus};
use crate::android::sink::Feed;
use crate::android::verify::{self, Certainty, RouteFinding};
use crate::android::{lock, names};
use crate::stream::Shared;

type InterfaceId = *const c_void;
type Object = *const *const ObjectItf;
type Engine = *const *const EngineItf;
type Play = *const *const PlayItf;
type BufferQueue = *const *const BufferQueueItf;
type Configuration = *const *const ConfigurationItf;
type Opaque = *const c_void;

const SUCCESS: u32 = 0;
const TRUE: u32 = 1;
const FALSE: u32 = 0;
const ENGINE_OPTION_THREADSAFE: u32 = 1;
const DATALOCATOR_ANDROID_SIMPLE_BUFFER_QUEUE: u32 = 0x8000_07BD;
const DATALOCATOR_OUTPUT_MIX: u32 = 4;
const DATAFORMAT_PCM: u32 = 2;
const ANDROID_DATAFORMAT_PCM_EX: u32 = 4;
const REPRESENTATION_SIGNED_INT: u32 = 1;
const REPRESENTATION_FLOAT: u32 = 3;
const SPEAKER_FRONT_LEFT_RIGHT: u32 = 0x1 | 0x2;
const BYTE_ORDER_LITTLE_ENDIAN: u32 = 2;
const PLAYSTATE_STOPPED: u32 = 1;
const PLAYSTATE_PLAYING: u32 = 3;
const JAVA_PROXY_ROUTING: u32 = 1;
/// `SL_ANDROID_KEY_PERFORMANCE_MODE` and `SL_ANDROID_PERFORMANCE_NONE`.
const KEY_PERFORMANCE_MODE: &[u8] = b"androidPerformanceMode\0";
const PERFORMANCE_NONE: u32 = 0;
/// `SL_ANDROID_KEY_STREAM_TYPE` and `SL_ANDROID_STREAM_MEDIA`.
const KEY_STREAM_TYPE: &[u8] = b"androidPlaybackStreamType\0";
const STREAM_MEDIA: u32 = 3;
const QUEUED_BUFFERS: u32 = 4;
/// Milliseconds of audio per queued buffer.
const BUFFER_MILLIS: u32 = 20;

#[repr(C)]
struct ObjectItf {
    realize: unsafe extern "C" fn(Object, u32) -> u32,
    resume: Opaque,
    get_state: Opaque,
    get_interface: unsafe extern "C" fn(Object, InterfaceId, *mut c_void) -> u32,
    register_callback: Opaque,
    abort_async_operation: Opaque,
    destroy: unsafe extern "C" fn(Object),
}

#[repr(C)]
struct EngineItf {
    create_led_device: Opaque,
    create_vibra_device: Opaque,
    create_audio_player: unsafe extern "C" fn(
        Engine,
        *mut Object,
        *mut DataSource,
        *mut DataSink,
        u32,
        *const InterfaceId,
        *const u32,
    ) -> u32,
    create_audio_recorder: Opaque,
    create_midi_player: Opaque,
    create_listener: Opaque,
    create_3d_group: Opaque,
    create_output_mix:
        unsafe extern "C" fn(Engine, *mut Object, u32, *const InterfaceId, *const u32) -> u32,
}

#[repr(C)]
struct PlayItf {
    set_play_state: unsafe extern "C" fn(Play, u32) -> u32,
    get_play_state: unsafe extern "C" fn(Play, *mut u32) -> u32,
    get_duration: Opaque,
    get_position: unsafe extern "C" fn(Play, *mut u32) -> u32,
}

type BufferCallback = unsafe extern "C" fn(BufferQueue, *mut c_void);

#[repr(C)]
struct BufferQueueItf {
    enqueue: unsafe extern "C" fn(BufferQueue, *const c_void, u32) -> u32,
    clear: unsafe extern "C" fn(BufferQueue) -> u32,
    get_state: Opaque,
    register_callback:
        unsafe extern "C" fn(BufferQueue, Option<BufferCallback>, *mut c_void) -> u32,
}

#[repr(C)]
struct ConfigurationItf {
    set_configuration: unsafe extern "C" fn(Configuration, *const u8, *const c_void, u32) -> u32,
    get_configuration: Opaque,
    acquire_java_proxy: unsafe extern "C" fn(Configuration, u32, *mut *mut c_void) -> u32,
    release_java_proxy: unsafe extern "C" fn(Configuration, u32) -> u32,
}

#[repr(C)]
struct EngineOption {
    feature: u32,
    data: u32,
}

#[repr(C)]
struct DataSource {
    locator: *mut c_void,
    format: *mut c_void,
}

#[repr(C)]
struct DataSink {
    locator: *mut c_void,
    format: *mut c_void,
}

#[repr(C)]
struct BufferQueueLocator {
    locator_type: u32,
    buffers: u32,
}

#[repr(C)]
struct OutputMixLocator {
    locator_type: u32,
    output_mix: Object,
}

/// `SLAndroidDataFormat_PCM_EX`; its first seven fields are `SLDataFormat_PCM`.
#[repr(C)]
struct PcmFormat {
    format_type: u32,
    channels: u32,
    sample_rate_millihertz: u32,
    bits_per_sample: u32,
    container_size: u32,
    channel_mask: u32,
    endianness: u32,
    representation: u32,
}

#[link(name = "OpenSLES")]
unsafe extern "C" {
    fn slCreateEngine(
        engine: *mut Object,
        options: u32,
        option_list: *const EngineOption,
        interfaces: u32,
        ids: *const InterfaceId,
        required: *const u32,
    ) -> u32;
    static SL_IID_ENGINE: InterfaceId;
    static SL_IID_PLAY: InterfaceId;
    static SL_IID_ANDROIDSIMPLEBUFFERQUEUE: InterfaceId;
    static SL_IID_ANDROIDCONFIGURATION: InterfaceId;
}

struct EngineHandle {
    engine: Engine,
}

// SAFETY: the engine is created thread-safe.
unsafe impl Send for EngineHandle {}
unsafe impl Sync for EngineHandle {}

fn engine() -> Result<Engine, String> {
    static ENGINE: OnceLock<Result<EngineHandle, String>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let options = [EngineOption {
                feature: ENGINE_OPTION_THREADSAFE,
                data: TRUE,
            }];
            let mut object: Object = ptr::null();
            // SAFETY: OpenSL ES engine creation with valid pointers; the
            // engine lives for the whole process.
            unsafe {
                check(
                    "slCreateEngine",
                    slCreateEngine(
                        &mut object,
                        1,
                        options.as_ptr(),
                        0,
                        ptr::null(),
                        ptr::null(),
                    ),
                )?;
                check("engine Realize", ((**object).realize)(object, FALSE))?;
                let mut engine: Engine = ptr::null();
                check(
                    "engine GetInterface",
                    ((**object).get_interface)(
                        object,
                        SL_IID_ENGINE,
                        ptr::from_mut(&mut engine).cast(),
                    ),
                )?;
                Ok(EngineHandle { engine })
            }
        })
        .as_ref()
        .map(|handle| handle.engine)
        .map_err(Clone::clone)
}

/// Whether OpenSL ES can play on this system.
pub(crate) fn availability() -> Result<(), String> {
    engine().map(|_| ())
}

/// Opens a player that plays the request on its device. A `direct` player
/// asks for no output flags (performance mode none, media stream), as the
/// track offload of the Qualcomm policy needs, in the exact integer format.
pub(crate) fn open(request: &PlayRequest, direct: bool) -> Result<Opened, String> {
    let engine = engine()?;
    let taken = if direct {
        Driver::DirectOpenSlEs
    } else {
        Driver::OpenSlEs
    }
    .sample_formats(request.system.sdk_int);
    let formats = request.carriers(|format| taken.contains(&format));
    let mut failures = Vec::new();
    for format in formats {
        log::info!(
            "OpenSL ES request: {} Hz, {}, {} channels, routed to device {}, performance mode {}",
            request.sample_rate,
            format.name(),
            request.channels,
            request.device.id,
            if direct {
                "none, media stream"
            } else {
                "default"
            }
        );
        let routes_before = direct
            .then(|| super::direct::read_routes(request.platform.as_ref()))
            .flatten();
        match Player::create(engine, request, format, direct) {
            Ok(player) => {
                let stream = OpenSlStream::new(request, format, player, direct, routes_before);
                let granted = stream.granted();
                return Ok(Opened {
                    stream: Box::new(stream),
                    granted,
                });
            }
            Err(error) => {
                log::warn!("OpenSL ES refused {}: {error}", format.name());
                failures.push(format!("{}: {error}", format.name()));
            }
        }
    }
    Err(format!(
        "OpenSL ES refused every format: {}",
        failures.join("; ")
    ))
}

/// State shared with the buffer queue callback.
struct CallbackState {
    /// The feed, which the stream installs before it queues the first chunk.
    buffer: UnsafeCell<Option<Feed>>,
    chunk_bytes: usize,
    /// The chunks the feed is copied into, one per queued buffer.
    chunks: Box<[UnsafeCell<u8>]>,
    enqueued: AtomicU32,
}

// SAFETY: the feed and the chunks are touched only by `enqueue_next`, which
// the owner thread calls before the player plays and the queue callback
// afterwards, never both at once; a chunk is rewritten only after the queue
// played it.
unsafe impl Sync for CallbackState {}

impl CallbackState {
    fn new(chunk_bytes: usize) -> Self {
        let chunks = chunk_bytes * QUEUED_BUFFERS as usize;
        Self {
            buffer: UnsafeCell::new(None),
            chunk_bytes,
            chunks: (0..chunks).map(|_| UnsafeCell::new(0)).collect(),
            enqueued: AtomicU32::new(0),
        }
    }

    /// Queues the next chunk of the feed; returns whether it queued one.
    /// The feed always has one, filled with silence where the player wrote
    /// nothing yet.
    fn enqueue_next(&self, queue: BufferQueue) -> bool {
        // SAFETY: see `unsafe impl Sync`.
        let Some(live) = (unsafe { &mut *self.buffer.get() }) else {
            return false;
        };
        let index = self.enqueued.load(Ordering::Acquire) % QUEUED_BUFFERS;
        let start = index as usize * self.chunk_bytes;
        // SAFETY: the queue holds fewer than `QUEUED_BUFFERS` buffers
        // when a chunk is queued, and plays them in order, so the
        // chunk at `index` is not queued; see `unsafe impl Sync`.
        let chunk = unsafe {
            std::slice::from_raw_parts_mut(
                UnsafeCell::raw_get(self.chunks[start..].as_ptr()),
                self.chunk_bytes,
            )
        };
        live.read(chunk);
        // SAFETY: the chunk lives in the chunks, which outlive the player.
        let result =
            unsafe { ((**queue).enqueue)(queue, chunk.as_ptr().cast(), chunk.len() as u32) };
        if result == SUCCESS {
            self.enqueued.fetch_add(1, Ordering::Release);
        }
        result == SUCCESS
    }
}

unsafe extern "C" fn on_buffer_done(queue: BufferQueue, context: *mut c_void) {
    // SAFETY: `context` is the `CallbackState` registered with the queue,
    // which outlives the player.
    let state = unsafe { &*context.cast::<CallbackState>() };
    state.enqueue_next(queue);
}

/// OpenSL ES objects of one player, destroyed on drop.
struct Player {
    mix: Object,
    player: Object,
    play: Play,
    queue: BufferQueue,
    configuration: Option<Configuration>,
    proxy: Option<JavaObject>,
    callback: Box<CallbackState>,
}

// SAFETY: OpenSL ES objects of a thread-safe engine can be used from any
// thread.
unsafe impl Send for Player {}

impl Player {
    fn create(
        engine: Engine,
        request: &PlayRequest,
        format: SampleFormat,
        direct: bool,
    ) -> Result<Self, String> {
        let callback = Box::new(CallbackState::new(
            (request.sample_rate * BUFFER_MILLIS / 1000) as usize
                * format.bytes()
                * request.channels as usize,
        ));
        let mut player = Self {
            mix: ptr::null(),
            player: ptr::null(),
            play: ptr::null(),
            queue: ptr::null(),
            configuration: None,
            proxy: None,
            callback,
        };
        // SAFETY: OpenSL ES calls with valid pointers; every object created
        // here is destroyed by `Drop` when an error returns early.
        unsafe {
            check(
                "CreateOutputMix",
                ((**engine).create_output_mix)(
                    engine,
                    &mut player.mix,
                    0,
                    ptr::null(),
                    ptr::null(),
                ),
            )?;
            check(
                "output mix Realize",
                ((**player.mix).realize)(player.mix, FALSE),
            )?;
            let mut locator = BufferQueueLocator {
                locator_type: DATALOCATOR_ANDROID_SIMPLE_BUFFER_QUEUE,
                buffers: QUEUED_BUFFERS,
            };
            let (format_type, bits, representation) = match format {
                SampleFormat::I16 => (DATAFORMAT_PCM, 16, REPRESENTATION_SIGNED_INT),
                SampleFormat::I24Packed => {
                    (ANDROID_DATAFORMAT_PCM_EX, 24, REPRESENTATION_SIGNED_INT)
                }
                SampleFormat::I32 => (ANDROID_DATAFORMAT_PCM_EX, 32, REPRESENTATION_SIGNED_INT),
                SampleFormat::F32 => (ANDROID_DATAFORMAT_PCM_EX, 32, REPRESENTATION_FLOAT),
            };
            let mut pcm = PcmFormat {
                format_type,
                channels: request.channels,
                sample_rate_millihertz: request.sample_rate * 1000,
                bits_per_sample: bits,
                container_size: bits,
                channel_mask: SPEAKER_FRONT_LEFT_RIGHT,
                endianness: BYTE_ORDER_LITTLE_ENDIAN,
                representation,
            };
            let mut source = DataSource {
                locator: ptr::from_mut(&mut locator).cast(),
                format: ptr::from_mut(&mut pcm).cast(),
            };
            let mut mix_locator = OutputMixLocator {
                locator_type: DATALOCATOR_OUTPUT_MIX,
                output_mix: player.mix,
            };
            let mut sink = DataSink {
                locator: ptr::from_mut(&mut mix_locator).cast(),
                format: ptr::null_mut(),
            };
            let ids = [SL_IID_ANDROIDSIMPLEBUFFERQUEUE, SL_IID_ANDROIDCONFIGURATION];
            let required = [TRUE, TRUE];
            check(
                "CreateAudioPlayer",
                ((**engine).create_audio_player)(
                    engine,
                    &mut player.player,
                    &mut source,
                    &mut sink,
                    2,
                    ids.as_ptr(),
                    required.as_ptr(),
                ),
            )?;
            let object = player.player;
            let mut configuration: Configuration = ptr::null();
            check(
                "GetInterface(ANDROIDCONFIGURATION)",
                ((**object).get_interface)(
                    object,
                    SL_IID_ANDROIDCONFIGURATION,
                    ptr::from_mut(&mut configuration).cast(),
                ),
            )?;
            player.configuration = Some(configuration);
            if direct {
                for (key, value, name) in [
                    (
                        KEY_PERFORMANCE_MODE,
                        PERFORMANCE_NONE,
                        "performance mode none",
                    ),
                    (KEY_STREAM_TYPE, STREAM_MEDIA, "media stream"),
                ] {
                    check(
                        &format!("SetConfiguration({name})"),
                        ((**configuration).set_configuration)(
                            configuration,
                            key.as_ptr(),
                            ptr::from_ref(&value).cast(),
                            size_of::<u32>() as u32,
                        ),
                    )?;
                }
            }
            check("player Realize", ((**object).realize)(object, FALSE))?;
            check(
                "GetInterface(PLAY)",
                ((**object).get_interface)(
                    object,
                    SL_IID_PLAY,
                    ptr::from_mut(&mut player.play).cast(),
                ),
            )?;
            check(
                "GetInterface(ANDROIDSIMPLEBUFFERQUEUE)",
                ((**object).get_interface)(
                    object,
                    SL_IID_ANDROIDSIMPLEBUFFERQUEUE,
                    ptr::from_mut(&mut player.queue).cast(),
                ),
            )?;
            let context = ptr::from_ref(&*player.callback).cast_mut().cast::<c_void>();
            check(
                "RegisterCallback",
                ((**player.queue).register_callback)(player.queue, Some(on_buffer_done), context),
            )?;
            let mut proxy = ptr::null_mut();
            let result = ((**configuration).acquire_java_proxy)(
                configuration,
                JAVA_PROXY_ROUTING,
                &mut proxy,
            );
            if result != SUCCESS || proxy.is_null() {
                return Err(format!(
                    "the routing proxy, which routes the player to device {}, was not acquired: {}",
                    request.device.id,
                    result_name(result)
                ));
            }
            let proxy = JavaObject(proxy);
            player.proxy = Some(proxy);
            if !request.platform.route_proxy(proxy, request.device.id)? {
                return Err(format!(
                    "device {} is gone or refused the routing proxy",
                    request.device.id
                ));
            }
        }
        Ok(player)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: destroys the objects created in `create`, the player first.
        unsafe {
            if let (Some(configuration), Some(_)) = (self.configuration, self.proxy) {
                ((**configuration).release_java_proxy)(configuration, JAVA_PROXY_ROUTING);
            }
            if !self.player.is_null() {
                ((**self.player).destroy)(self.player);
            }
            if !self.mix.is_null() {
                ((**self.mix).destroy)(self.mix);
            }
        }
    }
}

struct OpenSlStream {
    platform: Arc<dyn Platform>,
    player: Player,
    source_format: String,
    source_rate: u32,
    format: SampleFormat,
    requested_device: i32,
    status: Mutex<Option<TrackStatus>>,
    /// Why the status of the routing proxy was last not read; none while it reads.
    status_failure: Mutex<Option<String>>,
    /// The ring the callback reads, once the player started.
    ring: Option<Arc<Shared>>,
    /// Highest position reported: the position returns to 0 once the queue has drained.
    max_frames: u64,
    /// The player asks for a direct output.
    direct: bool,
    /// Audio routes read just before the player was created.
    routes_before: Option<AudioRoutes>,
    route: Option<RouteFinding>,
    /// The certainty of the path, decided again once the routes are read.
    path_certainty: PathCertainty<bool>,
}

impl OpenSlStream {
    fn new(
        request: &PlayRequest,
        format: SampleFormat,
        player: Player,
        direct: bool,
        routes_before: Option<AudioRoutes>,
    ) -> Self {
        let stream = Self {
            platform: request.platform.clone(),
            player,
            source_format: request.source_format(),
            source_rate: request.sample_rate,
            format,
            requested_device: request.device.id,
            status: Mutex::new(None),
            status_failure: Mutex::new(None),
            ring: None,
            max_frames: 0,
            direct,
            routes_before,
            route: None,
            path_certainty: PathCertainty::default(),
        };
        stream.refresh_status();
        stream
    }

    /// The routes read while playing, or why they are not read yet.
    fn route_finding(&self) -> RouteFinding {
        self.route.clone().unwrap_or_else(|| {
            RouteFinding::Unread("the audio patches are read once the player plays".to_owned())
        })
    }

    /// The evidence about the path of the player, before the gaps of the
    /// stream.
    fn path_evidence(&self, route: &RouteFinding) -> verify::Evidence {
        if self.direct {
            verify::direct_player(route, self.source_rate)
        } else {
            verify::opensles()
        }
    }

    /// The underruns the routing proxy reports and the silence the ring
    /// played.
    fn gaps(&self, status: Option<&TrackStatus>) -> verify::Gaps {
        verify::Gaps::android(
            status.map_or(0, |status| status.underruns.max(0) as u64),
            self.ring.as_ref().map_or(0, |ring| ring.status().silence),
        )
    }

    fn refresh_status(&self) -> Option<TrackStatus> {
        let proxy = self.player.proxy?;
        // The status is read at every refresh: only a change of its outcome goes to the log.
        match self.platform.proxy_status(proxy) {
            Ok(status) => {
                if lock(&self.status_failure).take().is_some() {
                    log::info!("OpenSL ES routing proxy status read again");
                }
                *lock(&self.status) = Some(status.clone());
                Some(status)
            }
            Err(error) => {
                let mut failure = lock(&self.status_failure);
                if failure.as_deref() != Some(error.as_str()) {
                    log::warn!("OpenSL ES routing proxy status: {error}");
                    *failure = Some(error);
                }
                None
            }
        }
    }
}

impl Stream for OpenSlStream {
    fn start(&mut self, feed: Feed) -> Result<(), String> {
        self.ring = Some(feed.shared().clone());
        let player = &self.player;
        // SAFETY: nothing is queued yet, so no callback reads the feed.
        unsafe { *player.callback.buffer.get() = Some(feed) };
        for _ in 0..QUEUED_BUFFERS {
            if !player.callback.enqueue_next(player.queue) {
                break;
            }
        }
        // SAFETY: the play interface of a realized player.
        check("SetPlayState(PLAYING)", unsafe {
            ((**player.play).set_play_state)(player.play, PLAYSTATE_PLAYING)
        })
    }

    fn poll(&mut self) -> StreamPoll {
        let player = &self.player;
        let mut position_millis = 0u32;
        // SAFETY: the play interface of a realized player.
        let position = unsafe { ((**player.play).get_position)(player.play, &mut position_millis) };
        self.max_frames = self
            .max_frames
            .max(u64::from(position_millis) * u64::from(self.source_rate) / 1000);
        let frames = self.max_frames;
        let status = self.refresh_status();
        if self.direct && self.route.is_none() && frames > 0 {
            let after = super::direct::read_routes(self.platform.as_ref());
            let routed = status.as_ref().and_then(|status| status.routed_device_id);
            let finding = verify::route(self.routes_before.as_ref(), after.as_ref(), routed);
            log::info!("audio routes while playing: {}", finding.text());
            self.route = Some(finding);
        }
        StreamPoll {
            frames_played: frames,
            failure: (position != SUCCESS)
                .then(|| format!("GetPosition: {}", result_name(position))),
            device_lost: false,
            hardware_volume: None,
        }
    }

    fn granted(&self) -> Granted {
        let status = lock(&self.status).clone();
        let mut facts = vec![
            ("Source".to_owned(), self.source_format.clone()),
            ("Sent as".to_owned(), self.format.name().to_owned()),
            (
                "Requested device".to_owned(),
                self.requested_device.to_string(),
            ),
            (
                "Routing".to_owned(),
                "preferred device set on the routing proxy".to_owned(),
            ),
        ];
        let gaps = self.gaps(status.as_ref());
        match status {
            Some(status) => {
                facts.push((
                    "Track playback rate".to_owned(),
                    format!("{} Hz", status.playback_rate),
                ));
                facts.push((
                    "Performance mode".to_owned(),
                    names::track_performance_mode(status.performance_mode),
                ));
                facts.push((
                    "Routed device".to_owned(),
                    status
                        .routed_device_id
                        .map_or_else(|| "not known yet".to_owned(), |id| id.to_string()),
                ));
            }
            None => facts.push((
                "Track".to_owned(),
                "not reported without the routing proxy".to_owned(),
            )),
        }
        let route = self.route_finding();
        if self.direct {
            facts.push(("Audio routes".to_owned(), route.text()));
        }
        let evidence = self.path_evidence(&route).with_gaps(gaps);
        Granted { facts, evidence }
    }

    fn certainty(&mut self) -> Certainty {
        let gaps = self.gaps(lock(&self.status).as_ref());
        // The path is decided again once the routes are read while playing.
        let routes_read = self.route.is_some();
        let mut path = std::mem::take(&mut self.path_certainty);
        let certainty = path.get(routes_read, || {
            self.path_evidence(&self.route_finding()).certainty
        });
        self.path_certainty = path;
        gaps.certainty(certainty)
    }

    fn stop(&mut self) {
        let player = &self.player;
        // SAFETY: interfaces of a realized player.
        unsafe {
            ((**player.play).set_play_state)(player.play, PLAYSTATE_STOPPED);
            ((**player.queue).clear)(player.queue);
        }
    }
}

fn check(call: &str, result: u32) -> Result<(), String> {
    if result == SUCCESS {
        Ok(())
    } else {
        Err(format!("{call}: {}", result_name(result)))
    }
}

fn result_name(result: u32) -> String {
    let name = match result {
        1 => "PRECONDITIONS_VIOLATED",
        2 => "PARAMETER_INVALID",
        3 => "MEMORY_FAILURE",
        4 => "RESOURCE_ERROR",
        5 => "RESOURCE_LOST",
        6 => "IO_ERROR",
        7 => "BUFFER_INSUFFICIENT",
        8 => "CONTENT_CORRUPTED",
        9 => "CONTENT_UNSUPPORTED",
        10 => "CONTENT_NOT_FOUND",
        11 => "PERMISSION_DENIED",
        12 => "FEATURE_UNSUPPORTED",
        13 => "INTERNAL_ERROR",
        14 => "UNKNOWN_ERROR",
        15 => "OPERATION_ABORTED",
        16 => "CONTROL_LOST",
        _ => return format!("SLresult {result}"),
    };
    format!("SL_RESULT_{name} ({result})")
}
