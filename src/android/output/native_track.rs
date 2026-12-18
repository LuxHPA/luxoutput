// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native `android::AudioTrack` of `libaudioclient`, created with the
//! output flags and the format of the built-in DAC, which no public API
//! passes, and driven by the core: it writes the audio, starts, stops and
//! reads the track itself.
//!
//! `libaudioclient` is a private platform library: since Android 7 the
//! linker refuses to load it for an app. Every app process has it loaded
//! already, because the Android runtime links it, so the core finds it with
//! `dl_iterate_phdr` and resolves the symbols from its dynamic symbol table
//! without the linker. The mangled name of a symbol encodes its parameter
//! types, so a symbol found under its exact name has the signature the core
//! calls it with. `AudioTrack::set` changed its parameters over the
//! releases; the core calls the overload of each:
//!
//! - Android 8.0 and 8.1: callback, user, uid and pid;
//! - Android 9 to 15: the same, then the selected device;
//! - Android 16: callback interface, attribution source, selected device;
//! - Android 17 and newer: the same, then the log session id.
//!
//! From Android 15 the constructor takes the attribution source too. The
//! track runs in the sync transfer mode: the core writes without blocking,
//! no callback thread.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock};

use super::builtin_dac::{Plan, Sample};
use crate::android::platform::{
    DirectProbe, TRACK_ERROR_INVALID_OPERATION, TRACK_STATE_INITIALIZED, Track, TrackMemory,
    TrackStatus,
};
use crate::android::{lock, names};

/// `android::AudioTrack::AudioTrack()`, up to Android 16.
const CONSTRUCTOR: &CStr = c"_ZN7android10AudioTrackC1Ev";
/// `android::AudioTrack::AudioTrack(const AttributionSourceState&)`, from Android 15.
const ATTRIBUTED_CONSTRUCTOR: &CStr =
    c"_ZN7android10AudioTrackC1ERKNS_7content22AttributionSourceStateE";
/// `AudioTrack::set` of Android 8.0 and 8.1.
const SET_ANDROID_8: &CStr = c"_ZN7android10AudioTrack3setE19audio_stream_type_tj14audio_format_tjm20audio_output_flags_tPFviPvS4_ES4_iRKNS_2spINS_7IMemoryEEEb15audio_session_tNS0_13transfer_typeEPK20audio_offload_info_tjiPK18audio_attributes_tbf";
/// `AudioTrack::set` of Android 9 to 15, with the selected device.
const SET_ANDROID_9: &CStr = c"_ZN7android10AudioTrack3setE19audio_stream_type_tj14audio_format_tjm20audio_output_flags_tPFviPvS4_ES4_iRKNS_2spINS_7IMemoryEEEb15audio_session_tNS0_13transfer_typeEPK20audio_offload_info_tjiPK18audio_attributes_tbfi";
/// `AudioTrack::set` of Android 16, with the attribution source.
const SET_ANDROID_16: &CStr = c"_ZN7android10AudioTrack3setE19audio_stream_type_tj14audio_format_t20audio_channel_mask_tm20audio_output_flags_tRKNS_2wpINS0_19IAudioTrackCallbackEEEiRKNS_2spINS_7IMemoryEEEb15audio_session_tNS0_13transfer_typeEPK20audio_offload_info_tRKNS_7content22AttributionSourceStateEPK18audio_attributes_tbfi";
/// `AudioTrack::set` of Android 17, with the log session id.
const SET_ANDROID_17: &CStr = c"_ZN7android10AudioTrack3setE19audio_stream_type_tj14audio_format_t20audio_channel_mask_tm20audio_output_flags_tRKNS_2wpINS0_19IAudioTrackCallbackEEEiRKNS_2spINS_7IMemoryEEEb15audio_session_tNS0_13transfer_typeEPK20audio_offload_info_tRKNS_7content22AttributionSourceStateEPK18audio_attributes_tbfiRKNSt3__112basic_stringIcNSR_11char_traitsIcEENSR_9allocatorIcEEEE";
/// The vtable of `android::AudioTrack`.
const VTABLE: &CStr = c"_ZTVN7android10AudioTrackE";
/// Where the vtable pointer of a constructed object points into the vtable:
/// past the offset to top and the type info, and past the offset of a
/// virtual `RefBase` where the class has one (Android 17 does).
const ADDRESS_POINT: usize = 16;
const ADDRESS_POINT_VIRTUAL_BASE: usize = 24;
/// `AUDIO_FORMAT_MAIN_MASK`: a format with a main format other than PCM
/// has frames of one byte on the client side.
const AUDIO_FORMAT_MAIN_MASK: u32 = 0xFF00_0000;
const WRITE: &CStr = c"_ZN7android10AudioTrack5writeEPKvmb";
const START: &CStr = c"_ZN7android10AudioTrack5startEv";
const STOP: &CStr = c"_ZN7android10AudioTrack4stopEv";
const PAUSE: &CStr = c"_ZN7android10AudioTrack5pauseEv";
const FLUSH: &CStr = c"_ZN7android10AudioTrack5flushEv";
const GET_POSITION: &CStr = c"_ZN7android10AudioTrack11getPositionEPj";
const SET_SAMPLE_RATE: &CStr = c"_ZN7android10AudioTrack13setSampleRateEj";
const SET_OUTPUT_DEVICE: &CStr = c"_ZN7android10AudioTrack15setOutputDeviceEi";
const GET_SAMPLE_RATE: &CStr = c"_ZNK7android10AudioTrack13getSampleRateEv";
const GET_UNDERRUN_COUNT: &CStr = c"_ZNK7android10AudioTrack16getUnderrunCountEv";
/// `android::RefBase::incStrong(const void*) const`.
const INC_STRONG: &CStr = c"_ZNK7android7RefBase9incStrongEPKv";
/// `android::RefBase::decStrong(const void*) const`.
const DEC_STRONG: &CStr = c"_ZNK7android7RefBase9decStrongEPKv";
/// The vtable of `android::content::AttributionSourceState`.
const ATTRIBUTION_VTABLE: &CStr = c"_ZTVN7android7content22AttributionSourceStateE";

/// Bytes allocated for an `android::AudioTrack`, well above its size (under
/// 1.5 KiB up to Android 17), so that vendor fields added to the class fit.
const OBJECT_BYTES: usize = 16 * 1024;
/// Bytes of the attribution source the core builds, above its size (0x98
/// on Android 17).
const ATTRIBUTION_BYTES: usize = 1024;

const AUDIO_STREAM_DEFAULT: c_int = -1;
const AUDIO_CHANNEL_OUT_STEREO: u32 = 0x3;
const AUDIO_STREAM_MUSIC: u32 = 3;
const AUDIO_SESSION_ALLOCATE: c_int = 0;
/// `AudioTrack::TRANSFER_SYNC`: the app writes, no callback thread.
const TRANSFER_SYNC: c_int = 3;
const AUDIO_UID_INVALID: u32 = u32::MAX;
const AUDIO_CONTENT_TYPE_MUSIC: u32 = 2;
const AUDIO_USAGE_MEDIA: u32 = 1;
const AUDIO_ATTRIBUTES_TAGS_MAX_SIZE: usize = 256;
/// `status_t` codes of the native framework.
const NO_ERROR: i32 = 0;
const WOULD_BLOCK: i32 = -11;
const INVALID_OPERATION: i32 = -38;

/// `audio_attributes_t`.
#[repr(C)]
struct AudioAttributes {
    content_type: u32,
    usage: u32,
    source: u32,
    flags: u32,
    tags: [c_char; AUDIO_ATTRIBUTES_TAGS_MAX_SIZE],
}

/// `audio_offload_info_t` up to version 0.3, followed by room for the
/// fields of later versions, which stay zero.
#[repr(C)]
struct OffloadInfo {
    version: u16,
    size: u16,
    sample_rate: u32,
    channel_mask: u32,
    format: u32,
    stream_type: u32,
    bit_rate: u32,
    duration_us: i64,
    has_video: bool,
    is_streaming: bool,
    bit_width: u32,
    offload_buffer_size: u32,
    usage: u32,
    encapsulation_mode: u32,
    content_id: i32,
    sync_id: i32,
    reserved: [u8; 192],
}

/// Bytes of `audio_offload_info_t` the track is told about.
const OFFLOAD_INFO_BYTES: u16 = 0x40;

type Constructor = unsafe extern "C" fn(*mut c_void);
type AttributedConstructor = unsafe extern "C" fn(*mut c_void, *const c_void);
type SetAndroid8 = unsafe extern "C" fn(
    this: *mut c_void,
    stream_type: c_int,
    sample_rate: u32,
    format: u32,
    channel_mask: u32,
    frame_count: usize,
    flags: u32,
    callback: *const c_void,
    user: *mut c_void,
    notification_frames: i32,
    shared_buffer: *const *const c_void,
    thread_can_call_java: bool,
    session_id: c_int,
    transfer_type: c_int,
    offload_info: *const OffloadInfo,
    uid: u32,
    pid: c_int,
    attributes: *const AudioAttributes,
    do_not_reconnect: bool,
    max_required_speed: f32,
) -> i32;
type SetAndroid9 = unsafe extern "C" fn(
    this: *mut c_void,
    stream_type: c_int,
    sample_rate: u32,
    format: u32,
    channel_mask: u32,
    frame_count: usize,
    flags: u32,
    callback: *const c_void,
    user: *mut c_void,
    notification_frames: i32,
    shared_buffer: *const *const c_void,
    thread_can_call_java: bool,
    session_id: c_int,
    transfer_type: c_int,
    offload_info: *const OffloadInfo,
    uid: u32,
    pid: c_int,
    attributes: *const AudioAttributes,
    do_not_reconnect: bool,
    max_required_speed: f32,
    selected_device_id: c_int,
) -> i32;
type SetAndroid16 = unsafe extern "C" fn(
    this: *mut c_void,
    stream_type: c_int,
    sample_rate: u32,
    format: u32,
    channel_mask: u32,
    frame_count: usize,
    flags: u32,
    callback: *const [usize; 2],
    notification_frames: i32,
    shared_buffer: *const *const c_void,
    thread_can_call_java: bool,
    session_id: c_int,
    transfer_type: c_int,
    offload_info: *const OffloadInfo,
    attribution_source: *const c_void,
    attributes: *const AudioAttributes,
    do_not_reconnect: bool,
    max_required_speed: f32,
    selected_device_id: c_int,
) -> i32;
type SetAndroid17 = unsafe extern "C" fn(
    this: *mut c_void,
    stream_type: c_int,
    sample_rate: u32,
    format: u32,
    channel_mask: u32,
    frame_count: usize,
    flags: u32,
    callback: *const [usize; 2],
    notification_frames: i32,
    shared_buffer: *const *const c_void,
    thread_can_call_java: bool,
    session_id: c_int,
    transfer_type: c_int,
    offload_info: *const OffloadInfo,
    attribution_source: *const c_void,
    attributes: *const AudioAttributes,
    do_not_reconnect: bool,
    max_required_speed: f32,
    selected_device_id: c_int,
    log_session_id: *const [usize; 3],
) -> i32;
type RefCount = unsafe extern "C" fn(*const c_void, *const c_void);
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, bool) -> isize;
type Call = unsafe extern "C" fn(*mut c_void) -> i32;
type Action = unsafe extern "C" fn(*mut c_void);
type GetPosition = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type SetU32 = unsafe extern "C" fn(*mut c_void, u32) -> i32;
type SetI32 = unsafe extern "C" fn(*mut c_void, c_int) -> i32;
type GetU32 = unsafe extern "C" fn(*const c_void) -> u32;

enum Construct {
    Plain(Constructor),
    Attributed(AttributedConstructor),
}

enum Set {
    Android8(SetAndroid8),
    Android9(SetAndroid9),
    Android16(SetAndroid16),
    Android17(SetAndroid17),
}

struct Symbols {
    construct: Construct,
    set: Set,
    /// The address of the vtable of the attribution source, where the
    /// constructor or `set` take one.
    attribution_vtable: Option<usize>,
    /// The address of the vtable of `AudioTrack`.
    vtable: usize,
    inc_strong: RefCount,
    dec_strong: RefCount,
    write: Write,
    start: Call,
    stop: Action,
    pause: Action,
    flush: Action,
    get_position: GetPosition,
    set_sample_rate: SetU32,
    set_output_device: SetI32,
    get_sample_rate: GetU32,
    get_underrun_count: GetU32,
}

/// Whether the track can be created on Android `sdk_int`.
pub(crate) fn availability(sdk_int: i32) -> Result<(), String> {
    if !cfg!(target_arch = "aarch64") {
        return Err("built for arm64 only".to_owned());
    }
    symbols(sdk_int).map(|_| ())
}

fn symbols(sdk_int: i32) -> Result<&'static Symbols, String> {
    static SYMBOLS: OnceLock<Result<Symbols, String>> = OnceLock::new();
    SYMBOLS
        .get_or_init(|| {
            let client = elf::Library::find("/libaudioclient.so")?;
            let utils = elf::Library::find("/libutils.so")?;
            let lookup = |library: &elf::Library, name: &CStr| {
                library
                    .symbol(name)
                    .ok_or_else(|| format!("{} is not in {}", name.to_string_lossy(), library.name))
            };
            let (plain, attributed) = (
                client.symbol(CONSTRUCTOR),
                client.symbol(ATTRIBUTED_CONSTRUCTOR),
            );
            // SAFETY: the symbols have the exact mangled names of these
            // functions, so they have these signatures.
            let construct = unsafe {
                match (plain, attributed, sdk_int >= 35) {
                    (Some(plain), None, _) | (Some(plain), Some(_), false) => {
                        Construct::Plain(std::mem::transmute::<*const c_void, Constructor>(plain))
                    }
                    (_, Some(attributed), _) => {
                        Construct::Attributed(std::mem::transmute::<
                            *const c_void,
                            AttributedConstructor,
                        >(attributed))
                    }
                    (None, None, _) => {
                        return Err("libaudioclient has no AudioTrack constructor".to_owned());
                    }
                }
            };
            // SAFETY: as above.
            let set = unsafe {
                match sdk_int {
                    ..=27 => Set::Android8(std::mem::transmute::<*const c_void, SetAndroid8>(
                        lookup(&client, SET_ANDROID_8)?,
                    )),
                    28..=35 => Set::Android9(std::mem::transmute::<*const c_void, SetAndroid9>(
                        lookup(&client, SET_ANDROID_9)?,
                    )),
                    36 => Set::Android16(std::mem::transmute::<*const c_void, SetAndroid16>(
                        lookup(&client, SET_ANDROID_16)?,
                    )),
                    _ => Set::Android17(std::mem::transmute::<*const c_void, SetAndroid17>(
                        lookup(&client, SET_ANDROID_17)?,
                    )),
                }
            };
            let attribution_vtable = match (&construct, &set) {
                (Construct::Plain(_), Set::Android8(_) | Set::Android9(_)) => None,
                _ => Some(lookup(
                    &elf::Library::find("/framework-permission-aidl-cpp.so")?,
                    ATTRIBUTION_VTABLE,
                )? as usize),
            };
            // SAFETY: as above.
            unsafe {
                Ok(Symbols {
                    construct,
                    set,
                    attribution_vtable,
                    vtable: lookup(&client, VTABLE)? as usize,
                    inc_strong: std::mem::transmute::<*const c_void, RefCount>(lookup(
                        &utils, INC_STRONG,
                    )?),
                    dec_strong: std::mem::transmute::<*const c_void, RefCount>(lookup(
                        &utils, DEC_STRONG,
                    )?),
                    write: std::mem::transmute::<*const c_void, Write>(lookup(&client, WRITE)?),
                    start: std::mem::transmute::<*const c_void, Call>(lookup(&client, START)?),
                    stop: std::mem::transmute::<*const c_void, Action>(lookup(&client, STOP)?),
                    pause: std::mem::transmute::<*const c_void, Action>(lookup(&client, PAUSE)?),
                    flush: std::mem::transmute::<*const c_void, Action>(lookup(&client, FLUSH)?),
                    get_position: std::mem::transmute::<*const c_void, GetPosition>(lookup(
                        &client,
                        GET_POSITION,
                    )?),
                    set_sample_rate: std::mem::transmute::<*const c_void, SetU32>(lookup(
                        &client,
                        SET_SAMPLE_RATE,
                    )?),
                    set_output_device: std::mem::transmute::<*const c_void, SetI32>(lookup(
                        &client,
                        SET_OUTPUT_DEVICE,
                    )?),
                    get_sample_rate: std::mem::transmute::<*const c_void, GetU32>(lookup(
                        &client,
                        GET_SAMPLE_RATE,
                    )?),
                    get_underrun_count: std::mem::transmute::<*const c_void, GetU32>(lookup(
                        &client,
                        GET_UNDERRUN_COUNT,
                    )?),
                })
            }
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// A zeroed `AttributionSourceState` with its vtable and the invalid pid and
/// uid, which the track replaces with those of the process: every other
/// field is empty, and empty is all zeros for its strings, vector and
/// binder.
struct AttributionSource(Vec<u64>);

impl AttributionSource {
    fn new(vtable: usize) -> Self {
        let mut words = vec![0u64; ATTRIBUTION_BYTES / 8];
        // A vtable pointer points past the offset to top and the type info.
        words[0] = (vtable + 16) as u64;
        // `pid` at 0x8 and `uid` at 0xC, both -1.
        words[1] = u64::MAX;
        Self(words)
    }
}

/// A native track the core holds a strong reference to and drives;
/// dropping it releases the reference, and the last one destroys the track.
pub(crate) struct NativeTrack {
    object: *mut c_void,
    /// The `RefBase` of the object.
    ref_base: *const c_void,
    symbols: &'static Symbols,
    /// The memory the track writes from, once attached.
    memory: OnceLock<TrackMemory>,
    rate: u32,
    sample: Sample,
    /// Bytes of a frame of the track, which every write keeps whole.
    frame_bytes: usize,
    /// Frames the player writes per frame of the track.
    rate_scale: u32,
    /// Frames of the player per unit of the position of the track, as a
    /// fraction: the track counts frames of PCM, and bytes of any other
    /// format.
    position_scale: (u64, u64),
    /// The position of the track, unwrapped.
    position: Mutex<u64>,
    buffer_frames: i32,
}

// SAFETY: `android::AudioTrack` is used from any thread, and its reference
// count is atomic; the core calls each method from one thread at a time.
unsafe impl Send for NativeTrack {}
unsafe impl Sync for NativeTrack {}

impl NativeTrack {
    /// Creates a stereo media track for `plan`, routed to `device_id`. On
    /// failure it returns why, with the `status_t` of `set()` when `set()`
    /// refused the track.
    pub(crate) fn create(sdk_int: i32, plan: &Plan, device_id: i32) -> Result<Self, String> {
        let symbols = symbols(sdk_int)?;
        let attribution = symbols.attribution_vtable.map(AttributionSource::new);
        // SAFETY: a zeroed allocation larger than the object; the
        // constructor initializes it and the last strong reference frees it
        // with `delete`, which is `free` on Android.
        let object = unsafe { calloc(1, OBJECT_BYTES) };
        if object.is_null() {
            return Err("out of memory".to_owned());
        }
        let attribution = attribution
            .as_ref()
            .map_or(std::ptr::null(), |source| source.0.as_ptr().cast());
        // SAFETY: constructs the object in place; the attribution source is
        // there whenever the constructor takes one.
        let vtable = unsafe {
            match symbols.construct {
                Construct::Attributed(construct) => construct(object, attribution),
                Construct::Plain(construct) => construct(object),
            }
            *object.cast::<*const isize>()
        };
        // A virtual `RefBase` sits at the offset the slot before the
        // address point holds. An object laid out otherwise is left alone,
        // never destroyed.
        let ref_base = match vtable as usize - symbols.vtable {
            ADDRESS_POINT => object.cast_const(),
            // SAFETY: the slot of the offset of the virtual base.
            ADDRESS_POINT_VIRTUAL_BASE => unsafe {
                object.byte_offset(*vtable.sub(3)).cast_const()
            },
            other => {
                return Err(format!(
                    "the AudioTrack vtable pointer is {other} bytes into the vtable, a layout the core does not know"
                ));
            }
        };
        // SAFETY: takes the strong reference that owns the object.
        unsafe { (symbols.inc_strong)(ref_base, object) };
        let rate = plan.rate;
        let feed_frame_bytes = 2 * plan.sample.bytes();
        let scale = u64::from(plan.frames_per_track_frame);
        let proportional = plan.format & AUDIO_FORMAT_MAIN_MASK == 0;
        let track = Self {
            object,
            ref_base,
            symbols,
            memory: OnceLock::new(),
            rate,
            sample: plan.sample,
            frame_bytes: feed_frame_bytes * plan.frames_per_track_frame as usize,
            rate_scale: plan.frames_per_track_frame,
            position_scale: if proportional {
                (scale, 1)
            } else {
                (1, feed_frame_bytes as u64)
            },
            position: Mutex::new(0),
            buffer_frames: if proportional {
                plan.frame_count * scale as usize
            } else {
                plan.frame_count / feed_frame_bytes
            } as i32,
        };
        let attributes = AudioAttributes {
            content_type: AUDIO_CONTENT_TYPE_MUSIC,
            usage: AUDIO_USAGE_MEDIA,
            source: 0,
            flags: 0,
            tags: [0; AUDIO_ATTRIBUTES_TAGS_MAX_SIZE],
        };
        let offload = OffloadInfo {
            version: match sdk_int {
                ..=32 => 0x0001,
                33..=35 => 0x0002,
                _ => 0x0003,
            },
            size: OFFLOAD_INFO_BYTES,
            sample_rate: rate,
            channel_mask: AUDIO_CHANNEL_OUT_STEREO,
            format: plan.format,
            stream_type: AUDIO_STREAM_MUSIC,
            bit_rate: 0,
            duration_us: 0,
            has_video: false,
            is_streaming: false,
            bit_width: match plan.sample {
                Sample::Pcm(format) if format.bytes() < 4 => format.bits(),
                Sample::Pcm(_) | Sample::Pcm824 | Sample::Dsd => 32,
            },
            offload_buffer_size: 0,
            usage: AUDIO_USAGE_MEDIA,
            encapsulation_mode: 0,
            content_id: 0,
            sync_id: 0,
            reserved: [0; 192],
        };
        let offload: *const OffloadInfo = if plan.offload_info {
            &offload
        } else {
            std::ptr::null()
        };
        let no_shared_buffer: *const c_void = std::ptr::null();
        let no_callback = [0usize; 2];
        let no_log_session = [0usize; 3];
        let (format, flags, frames) = (plan.format, plan.flags, plan.frame_count);
        // SAFETY: the arguments of each overload of `set()`; a null `sp`,
        // a null `wp` and an empty `std::string` are all zeros.
        let status = unsafe {
            match symbols.set {
                Set::Android8(set) => set(
                    object,
                    AUDIO_STREAM_DEFAULT,
                    rate,
                    format,
                    AUDIO_CHANNEL_OUT_STEREO,
                    frames,
                    flags,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0,
                    &no_shared_buffer,
                    false,
                    AUDIO_SESSION_ALLOCATE,
                    TRANSFER_SYNC,
                    offload,
                    AUDIO_UID_INVALID,
                    -1,
                    &attributes,
                    false,
                    1.0,
                ),
                Set::Android9(set) => set(
                    object,
                    AUDIO_STREAM_DEFAULT,
                    rate,
                    format,
                    AUDIO_CHANNEL_OUT_STEREO,
                    frames,
                    flags,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0,
                    &no_shared_buffer,
                    false,
                    AUDIO_SESSION_ALLOCATE,
                    TRANSFER_SYNC,
                    offload,
                    AUDIO_UID_INVALID,
                    -1,
                    &attributes,
                    false,
                    1.0,
                    device_id,
                ),
                Set::Android16(set) => set(
                    object,
                    AUDIO_STREAM_DEFAULT,
                    rate,
                    format,
                    AUDIO_CHANNEL_OUT_STEREO,
                    frames,
                    flags,
                    &no_callback,
                    0,
                    &no_shared_buffer,
                    false,
                    AUDIO_SESSION_ALLOCATE,
                    TRANSFER_SYNC,
                    offload,
                    attribution,
                    &attributes,
                    false,
                    1.0,
                    device_id,
                ),
                Set::Android17(set) => set(
                    object,
                    AUDIO_STREAM_DEFAULT,
                    rate,
                    format,
                    AUDIO_CHANNEL_OUT_STEREO,
                    frames,
                    flags,
                    &no_callback,
                    0,
                    &no_shared_buffer,
                    false,
                    AUDIO_SESSION_ALLOCATE,
                    TRANSFER_SYNC,
                    offload,
                    attribution,
                    &attributes,
                    false,
                    1.0,
                    device_id,
                    &no_log_session,
                ),
            }
        };
        if status != NO_ERROR {
            return Err(format!("AudioTrack::set returned status {status}"));
        }
        if matches!(symbols.set, Set::Android8(_)) {
            // SAFETY: a track that `set()` initialized.
            let status = unsafe { (symbols.set_output_device)(object, device_id) };
            if status != NO_ERROR {
                return Err(format!(
                    "AudioTrack::setOutputDevice returned status {status}"
                ));
            }
        }
        Ok(track)
    }

    /// Writes up to `length` bytes from `data` without blocking, in whole
    /// frames of the track: a track with frames of one byte can take part
    /// of a frame, whose rest it then waits to take.
    fn write_bytes(&self, data: *const u8, length: usize) -> Result<usize, String> {
        let write = |offset: usize, length: usize, blocking: bool| {
            // SAFETY: `data` holds `offset + length` bytes, and the track
            // was initialized.
            let written = unsafe {
                (self.symbols.write)(self.object, data.add(offset).cast(), length, blocking)
            };
            match written {
                0.. => Ok(written as usize),
                _ if written == WOULD_BLOCK as isize => Ok(0),
                _ => Err(format!("AudioTrack::write returned status {written}")),
            }
        };
        let mut written = write(0, length / self.frame_bytes * self.frame_bytes, false)?;
        while written % self.frame_bytes != 0 {
            written += write(written, self.frame_bytes - written % self.frame_bytes, true)?;
        }
        Ok(written)
    }
}

impl Track for NativeTrack {
    fn probe_direct(&self) -> Result<DirectProbe, String> {
        // SAFETY: calls on a track that `set()` initialized.
        let (result, restored) = unsafe {
            let result = (self.symbols.set_sample_rate)(self.object, self.rate - 1);
            if result == NO_ERROR {
                (self.symbols.set_sample_rate)(self.object, self.rate);
            }
            (
                result,
                (self.symbols.get_sample_rate)(self.object) == self.rate,
            )
        };
        Ok(DirectProbe {
            state: TRACK_STATE_INITIALIZED,
            performance_mode: 0,
            result: if result == INVALID_OPERATION {
                TRACK_ERROR_INVALID_OPERATION
            } else {
                result
            },
            restored,
            attribute_flags: None,
            output_flags: None,
        })
    }

    fn attach(&self, memory: TrackMemory) -> Result<(), String> {
        self.memory
            .set(memory)
            .map_err(|_| "the track has its memory already".to_owned())
    }

    fn play(&self) -> Result<(), String> {
        // SAFETY: a track that `set()` initialized.
        match unsafe { (self.symbols.start)(self.object) } {
            NO_ERROR => Ok(()),
            status => Err(format!("AudioTrack::start returned status {status}")),
        }
    }

    fn write(
        &self,
        offset: usize,
        length: usize,
        _timestamp_ns: Option<i64>,
    ) -> Result<usize, String> {
        let (base, size) = self
            .memory
            .get()
            .ok_or("the track has no memory to write from")?
            .ring();
        if offset + length > size {
            return Err(format!(
                "write of {length} bytes at {offset} past the {size} bytes of the buffer"
            ));
        }
        // SAFETY: `offset + length` is inside the memory the track holds.
        self.write_bytes(unsafe { base.add(offset) }, length)
    }

    fn write_silence(&self, length: usize, _timestamp_ns: Option<i64>) -> Result<usize, String> {
        let (silence, size) = self
            .memory
            .get()
            .ok_or("the track has no memory to write from")?
            .silence();
        let mut written = 0;
        while written < length {
            let chunk = (length - written).min(size);
            let bytes = self.write_bytes(silence, chunk)?;
            written += bytes;
            if bytes < chunk {
                break;
            }
        }
        Ok(written)
    }

    fn halt(&self) {
        // SAFETY: as above; a paused track drops its data on flush.
        unsafe {
            (self.symbols.pause)(self.object);
            (self.symbols.flush)(self.object);
            (self.symbols.stop)(self.object);
        }
    }

    fn status(&self) -> Result<TrackStatus, String> {
        let mut position = 0u32;
        // SAFETY: calls on a track that `set()` initialized.
        let (status, rate, underruns) = unsafe {
            (
                (self.symbols.get_position)(self.object, &mut position),
                (self.symbols.get_sample_rate)(self.object),
                (self.symbols.get_underrun_count)(self.object),
            )
        };
        if status != NO_ERROR {
            return Err(format!("AudioTrack::getPosition returned status {status}"));
        }
        let unwrapped = {
            let mut last = lock(&self.position);
            *last += u64::from(position.wrapping_sub(*last as u32));
            *last
        };
        let (numerator, denominator) = self.position_scale;
        Ok(TrackStatus {
            sample_rate: rate * self.rate_scale,
            playback_rate: rate * self.rate_scale,
            encoding: match self.sample {
                Sample::Pcm(format) => names::encoding_of(format),
                Sample::Pcm824 | Sample::Dsd => 0,
            },
            channel_count: 2,
            performance_mode: 0,
            routed_device_id: None,
            underruns: underruns as i32,
            // Frames of the player, in a 32-bit counter that wraps like the
            // one of a Java track.
            head_position: i64::from((unwrapped * numerator / denominator) as u32),
            buffer_frames: self.buffer_frames,
        })
    }
}

impl Drop for NativeTrack {
    fn drop(&mut self) {
        // SAFETY: releases the reference taken in `create`.
        unsafe { (self.symbols.dec_strong)(self.ref_base, self.object) };
    }
}

unsafe extern "C" {
    fn calloc(count: usize, size: usize) -> *mut c_void;
}

/// Symbol lookup in the loaded ELF images of the process.
mod elf {
    use std::ffi::{CStr, c_char, c_int, c_void};

    const PT_DYNAMIC: u32 = 2;
    const DT_NULL: i64 = 0;
    const DT_STRTAB: i64 = 5;
    const DT_SYMTAB: i64 = 6;
    const DT_GNU_HASH: i64 = 0x6fff_fef5;

    #[repr(C)]
    struct PhdrInfo {
        addr: usize,
        name: *const c_char,
        phdr: *const Phdr,
        phnum: u16,
    }

    #[repr(C)]
    struct Phdr {
        kind: u32,
        flags: u32,
        offset: u64,
        vaddr: u64,
        paddr: u64,
        filesz: u64,
        memsz: u64,
        align: u64,
    }

    #[repr(C)]
    struct Dyn {
        tag: i64,
        value: u64,
    }

    #[repr(C)]
    struct Sym {
        name: u32,
        info: u8,
        other: u8,
        shndx: u16,
        value: u64,
        size: u64,
    }

    unsafe extern "C" {
        fn dl_iterate_phdr(
            callback: unsafe extern "C" fn(*mut PhdrInfo, usize, *mut c_void) -> c_int,
            data: *mut c_void,
        ) -> c_int;
    }

    /// A loaded library and the tables of its dynamic section.
    pub(crate) struct Library {
        pub(crate) name: String,
        base: usize,
        strtab: usize,
        symtab: usize,
        gnu_hash: usize,
    }

    impl Library {
        /// The loaded library whose path ends with `suffix`.
        pub(crate) fn find(suffix: &str) -> Result<Self, String> {
            struct Search<'a> {
                suffix: &'a str,
                found: Option<Result<Library, String>>,
            }
            unsafe extern "C" fn visit(
                info: *mut PhdrInfo,
                _size: usize,
                data: *mut c_void,
            ) -> c_int {
                // SAFETY: the linker passes a valid entry and our `Search`.
                let (info, search) = unsafe { (&*info, &mut *data.cast::<Search>()) };
                if info.name.is_null() {
                    return 0;
                }
                // SAFETY: the name of a loaded library is a C string.
                let name = unsafe { CStr::from_ptr(info.name) }.to_string_lossy();
                if !name.ends_with(search.suffix) {
                    return 0;
                }
                // SAFETY: the program headers of a loaded library.
                search.found = Some(unsafe { Library::from_info(info, name.into_owned()) });
                1
            }
            let mut search = Search {
                suffix,
                found: None,
            };
            // SAFETY: `visit` only reads the entries and writes `search`.
            unsafe { dl_iterate_phdr(visit, std::ptr::from_mut(&mut search).cast()) };
            search
                .found
                .unwrap_or_else(|| Err(format!("{} is not loaded", suffix.trim_start_matches('/'))))
        }

        /// # Safety
        /// `info` must describe a library loaded in the process.
        unsafe fn from_info(info: &PhdrInfo, name: String) -> Result<Self, String> {
            let base = info.addr;
            // SAFETY: the program headers of the library.
            let headers = unsafe { std::slice::from_raw_parts(info.phdr, usize::from(info.phnum)) };
            let dynamic = headers
                .iter()
                .find(|header| header.kind == PT_DYNAMIC)
                .ok_or_else(|| format!("{name} has no dynamic section"))?;
            let (mut strtab, mut symtab, mut gnu_hash) = (0, 0, 0);
            let mut entry = (base + dynamic.vaddr as usize) as *const Dyn;
            // SAFETY: the dynamic section ends with DT_NULL.
            unsafe {
                while (*entry).tag != DT_NULL {
                    let address = (*entry).value as usize;
                    // The linker of Android leaves the addresses unrelocated.
                    let address = if address < base {
                        base + address
                    } else {
                        address
                    };
                    match (*entry).tag {
                        DT_STRTAB => strtab = address,
                        DT_SYMTAB => symtab = address,
                        DT_GNU_HASH => gnu_hash = address,
                        _ => {}
                    }
                    entry = entry.add(1);
                }
            }
            if strtab == 0 || symtab == 0 || gnu_hash == 0 {
                return Err(format!("{name} has no GNU hash symbol table"));
            }
            Ok(Self {
                name,
                base,
                strtab,
                symtab,
                gnu_hash,
            })
        }

        /// The address of the defined symbol `name`.
        pub(crate) fn symbol(&self, name: &CStr) -> Option<*const c_void> {
            let bytes = name.to_bytes();
            let hash = bytes.iter().fold(5381u32, |hash, byte| {
                hash.wrapping_mul(33).wrapping_add(u32::from(*byte))
            });
            // SAFETY: reads the GNU hash table of a loaded library, laid out
            // as the ELF specification of the GNU hash section defines it.
            unsafe {
                let header = self.gnu_hash as *const u32;
                let buckets_count = *header;
                let symbol_offset = *header.add(1);
                let bloom_size = *header.add(2) as usize;
                let buckets = header.add(4).cast::<u64>().add(bloom_size).cast::<u32>();
                let chains = buckets.add(buckets_count as usize);
                let mut index = *buckets.add((hash % buckets_count) as usize);
                if index < symbol_offset {
                    return None;
                }
                loop {
                    let chain = *chains.add((index - symbol_offset) as usize);
                    if (chain | 1) == (hash | 1) {
                        let symbol = &*(self.symtab as *const Sym).add(index as usize);
                        let candidate =
                            CStr::from_ptr((self.strtab + symbol.name as usize) as *const c_char);
                        if candidate.to_bytes() == bytes && symbol.shndx != 0 && symbol.value != 0 {
                            return Some((self.base + symbol.value as usize) as *const c_void);
                        }
                    }
                    if chain & 1 != 0 {
                        return None;
                    }
                    index += 1;
                }
            }
        }
    }
}
