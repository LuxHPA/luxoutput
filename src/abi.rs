//! The C interface of `include/luxoutput.h`: the structures, the exported functions and the
//! translation of their arguments, results and events.
#![allow(unsafe_code, non_camel_case_types)]

use crate::{
    events::{self, Callback, Event, Level},
    format::{Access, DsdFormat, FixedGain, Followed, HardwareLevel, PcmFormat, Representation},
    output,
    stream::{
        AlsaBuffer, AlsaIo, AlsaPeriod, Backend, Command, Config, Failure, Latency, Mixer, Output,
        Reply, Request, VolumeMode, status,
    },
};
use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char, c_void},
    sync::atomic::AtomicU64,
    time::Duration,
};

/// Version of the interface.
const ABI_VERSION: u32 = 9;

#[repr(C)]
pub struct lux_config {
    pub device: *const c_char,
    pub mixer: *const c_char,
    pub alsa_buffer_frames: u64,
    pub alsa_period_frames: u64,
    pub backend: u32,
    pub access: u32,
    pub volume: u32,
    pub pcm_format: u32,
    pub dsd_format: u32,
    pub priority: u32,
    pub alsa_buffer_ms: u32,
    pub alsa_period_count: u32,
    pub alsa_io: u32,
    pub alsa_flags: u32,
    pub mixer_index: u32,
    pub oss_buffer_ms: u32,
    pub latency_ms: u32,
    pub android_test_file: u32,
}
#[repr(C)]
pub struct lux_request {
    pub ring_frames: u64,
    pub rate: u32,
    pub kind: u32,
    pub format: u32,
    pub reserved: u32,
}
#[repr(C)]
pub struct lux_opened {
    pub id: u64,
    pub buffer_frames: u64,
    pub period_frames: u64,
    pub latency_seconds: f64,
    pub kind: u32,
    pub format: u32,
    pub frame_bytes: u32,
    pub access: u32,
    pub direct: u32,
    pub physical_rate: u32,
    pub hardware_volume: u32,
    pub latency_frames: u32,
    pub latency_known: u32,
    pub reserved: u32,
}
#[repr(C)]
pub struct lux_ring_info {
    pub data: *mut u8,
    pub capacity: u64,
    pub write: *const AtomicU64,
    pub read: *const AtomicU64,
    pub frame_bytes: u32,
    pub reserved: u32,
}
#[repr(C)]
pub struct lux_state {
    pub presented: u64,
    pub delay: u64,
    pub time_ns: u64,
    pub silence: u64,
    pub silence_presented: u64,
    pub underruns: u64,
    pub latency_seconds: f64,
    pub lost: i32,
    pub known: u32,
    pub measured: u32,
    pub latency_frames: u32,
    pub latency_known: u32,
    pub reserved: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct lux_level {
    pub kind: u32,
    pub left: i32,
    pub right: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub muted: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct lux_volume {
    pub level: lux_level,
    pub left_gain: i32,
    pub right_gain: i32,
    pub minimum_centi_db: i32,
    pub maximum_centi_db: i32,
    pub reserved: u32,
}
#[repr(C)]
pub struct lux_support {
    pub rates: *const u32,
    pub rate_count: u32,
    pub kind: u32,
    pub format: u32,
    pub access: u32,
    pub range_min_hz: u32,
    pub range_max_hz: u32,
}
#[repr(C)]
pub struct lux_event {
    pub volume: *const lux_volume,
    pub function: *const c_char,
    pub message: *const c_char,
    pub output: u64,
    pub time_ns: i64,
    pub kind: u32,
    pub status: i32,
    pub level: u32,
    pub line: u32,
}
/// The opaque output handle.
pub struct lux_output(Output);

/// The opaque handle of an Opus decoder.
#[cfg(target_os = "android")]
pub struct lux_opus(crate::opus::Decoder);

/// The Android APIs the library needs, implemented by the application. Each callback that
/// replies returns 0 with its result in `reply`, or nonzero after calling `reply` with why it
/// failed. None of them runs on an audio thread. `lux_android_init` refuses a table with a NULL
/// member.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[repr(C)]
pub struct lux_android_callbacks {
    pub context: *mut c_void,
    /// The `JavaVM*` of the process.
    pub java_vm: *mut c_void,
    pub describe_system: Option<ReplyFn>,
    pub describe_devices: Option<ReplyFn>,
    pub min_buffer_size: Option<MinBufferSizeFn>,
    pub open_track: Option<OpenTrackFn>,
    pub probe_direct: Option<ProbeDirectFn>,
    pub set_bit_perfect_mixer: Option<SetBitPerfectMixerFn>,
    pub preferred_mixer: Option<PreferredMixerFn>,
    pub clear_mixer: Option<DeviceIdFn>,
    pub route_proxy: Option<RouteProxyFn>,
    pub audio_routes: Option<ReplyFn>,
    pub system_properties: Option<ReplyFn>,
    pub framework_members: Option<ReplyFn>,
    pub settings: Option<ReplyFn>,
    pub request_usb_permission: Option<RequestUsbPermissionFn>,
    pub open_usb_device: Option<OpenUsbDeviceFn>,
    pub close_usb_device: Option<DeviceIdFn>,
    pub outputs_changed: Option<NotifyFn>,
}

/// A callback that only replies.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type ReplyFn = unsafe extern "C" fn(*mut c_void, TextFn, *mut c_void) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type MinBufferSizeFn = unsafe extern "C" fn(*mut c_void, u32, i32, i32) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type OpenTrackFn = unsafe extern "C" fn(
    *mut c_void,
    i32,
    u32,
    i32,
    i32,
    i32,
    u32,
    *mut *mut c_void,
    TextFn,
    *mut c_void,
) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type ProbeDirectFn =
    unsafe extern "C" fn(*mut c_void, *mut c_void, TextFn, *mut c_void) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type SetBitPerfectMixerFn =
    unsafe extern "C" fn(*mut c_void, i32, u32, i32, i32, *mut u32, TextFn, *mut c_void) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type PreferredMixerFn =
    unsafe extern "C" fn(*mut c_void, i32, TextFn, *mut c_void) -> i32;
/// A callback that takes a device id or a descriptor and returns nothing.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type DeviceIdFn = unsafe extern "C" fn(*mut c_void, i32);
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type RouteProxyFn =
    unsafe extern "C" fn(*mut c_void, *mut c_void, i32, *mut u32, TextFn, *mut c_void) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type RequestUsbPermissionFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, TextFn, *mut c_void) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type OpenUsbDeviceFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, *mut i32, TextFn, *mut c_void) -> i32;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type NotifyFn = unsafe extern "C" fn(*mut c_void);

type DeviceFn = unsafe extern "C" fn(*mut c_void, u32, *const c_char, *const c_char, *const c_char);
type MixerFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, u32);
type QueryFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *const c_char,
    *const lux_support,
    usize,
    u32,
    f64,
    f64,
);
type EventFn = unsafe extern "C" fn(*mut c_void, *const lux_event);
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub(crate) type TextFn = unsafe extern "C" fn(*mut c_void, *const c_char);

thread_local! {
    // The expansion of `thread_local!` for Android hides the const initializer from clippy
    #[cfg_attr(target_os = "android", allow(clippy::missing_const_for_thread_local))]
    static LAST: RefCell<Option<Failure>> = const { RefCell::new(None) };
}

/// The status of `call`, recording its failure for `lux_last_error`. A panic of the call is
/// caught and recorded as a native failure.
fn finish(call: impl FnOnce() -> Result<(), Failure>) -> i32 {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call))
        .unwrap_or_else(|_| Err(Failure::new(status::NATIVE, 0, "the library panicked")));
    match result {
        Ok(()) => status::OK,
        Err(failure) => {
            let code = failure.status;
            LAST.with(|last| *last.borrow_mut() = Some(failure));
            code
        }
    }
}
fn invalid(message: &str) -> Failure {
    Failure::new(status::INVALID, 0, message)
}
/// A NUL-free C string of `text`.
fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}
/// The text of a nullable C string; `None` for NULL or an empty string.
///
/// # Safety
/// `text` is NULL or a NUL-terminated string.
unsafe fn text(text: *const c_char) -> Result<Option<String>, Failure> {
    if text.is_null() {
        return Ok(None);
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let text = unsafe { CStr::from_ptr(text) }
        .to_str()
        .map_err(|_| invalid("a string is not UTF-8"))?;
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

/// The configuration `config` describes.
///
/// # Safety
/// `config` points to a `lux_config` whose strings are NULL or NUL-terminated.
unsafe fn config(config: *const lux_config) -> Result<Config, Failure> {
    // SAFETY: the caller passes a valid configuration or NULL.
    let c = unsafe { config.as_ref() }.ok_or_else(|| invalid("no configuration"))?;
    let backend = Backend::from_code(c.backend).ok_or_else(|| invalid("unknown backend"))?;
    Ok(Config {
        backend,
        // SAFETY: as the caller of this function guarantees.
        device: unsafe { text(c.device) }?,
        access: match c.access {
            0 | 1 => Access::Shared,
            2 => Access::Exclusive,
            _ => return Err(invalid("unknown access")),
        },
        volume: match c.volume {
            0 => VolumeMode::Software,
            1 => VolumeMode::Hardware,
            2 => VolumeMode::Fixed,
            _ => return Err(invalid("unknown volume mode")),
        },
        pcm: match c.pcm_format {
            0 => None,
            code => Some(PcmFormat::from_code(code).ok_or_else(|| invalid("unknown PCM format"))?),
        },
        dsd: match c.dsd_format {
            0 => None,
            code => Some(DsdFormat::from_code(code).ok_or_else(|| invalid("unknown DSD format"))?),
        },
        priority: if c.priority == 0 { 45 } else { c.priority },
        alsa_buffer: match (c.alsa_buffer_frames, c.alsa_buffer_ms) {
            (0, 0) => AlsaBuffer::Milliseconds(40),
            (0, ms) => AlsaBuffer::Milliseconds(ms),
            (frames, _) => AlsaBuffer::Frames(frames),
        },
        alsa_period: match (c.alsa_period_frames, c.alsa_period_count) {
            (0, 0) => AlsaPeriod::Count(4),
            (0, count) => AlsaPeriod::Count(count),
            (frames, _) => AlsaPeriod::Frames(frames),
        },
        alsa_io: match c.alsa_io {
            0 => AlsaIo::Auto,
            1 => AlsaIo::Rw,
            2 => AlsaIo::Mmap,
            _ => return Err(invalid("unknown ALSA transfer method")),
        },
        alsa_double_open: c.alsa_flags & 1 != 0,
        alsa_pcm_bridge: c.alsa_flags & 2 != 0,
        // SAFETY: as the caller of this function guarantees.
        mixer: unsafe { text(c.mixer) }?.map(|name| Mixer {
            name,
            index: c.mixer_index,
        }),
        oss_buffer_ms: if c.oss_buffer_ms == 0 {
            40
        } else {
            c.oss_buffer_ms
        },
        latency: (c.latency_ms != 0).then(|| Duration::from_millis(u64::from(c.latency_ms))),
        android_test_file: c.android_test_file != 0,
    })
}

fn level(level: Option<HardwareLevel>) -> lux_level {
    match level {
        None => lux_level::default(),
        Some(HardwareLevel::Decibels { left, right, muted }) => lux_level {
            kind: 1,
            left: left.unwrap_or(i32::MIN),
            right: right.unwrap_or(i32::MIN),
            minimum: 0,
            maximum: 0,
            muted: u32::from(muted),
        },
        Some(HardwareLevel::Steps {
            left,
            right,
            minimum,
            maximum,
            muted,
        }) => lux_level {
            kind: 2,
            left,
            right,
            minimum,
            maximum,
            muted: u32::from(muted),
        },
    }
}
fn volume(followed: Followed) -> lux_volume {
    lux_volume {
        level: level(Some(followed.level)),
        left_gain: followed.left.raw(),
        right_gain: followed.right.raw(),
        minimum_centi_db: followed.minimum_centi_db,
        maximum_centi_db: followed.maximum_centi_db,
        reserved: 0,
    }
}
/// The latency fields of `lux_opened` and `lux_state`: seconds, frames and whether the seconds
/// are known.
fn latency(latency: Latency) -> (f64, u32, u32) {
    (
        latency.seconds.unwrap_or(0.0),
        latency.frames,
        u32::from(latency.seconds.is_some()),
    )
}
fn access_code(access: Option<Access>) -> u32 {
    match access {
        None => 0,
        Some(Access::Shared) => 1,
        Some(Access::Exclusive) => 2,
    }
}

/// Hands `event` to `callback`, with its strings alive for the call.
pub(crate) fn deliver(callback: Callback, event: &Event) {
    let mut raw = lux_event {
        volume: std::ptr::null(),
        function: std::ptr::null(),
        message: std::ptr::null(),
        output: 0,
        time_ns: 0,
        kind: 0,
        status: 0,
        level: 0,
        line: 0,
    };
    let message;
    let function;
    let followed;
    match event {
        Event::Lost {
            output,
            status,
            message: text,
        } => {
            message = c_string(text);
            raw.kind = 1;
            raw.output = *output;
            raw.status = *status;
            raw.message = message.as_ptr();
        }
        Event::Volume { followed: f } => {
            followed = volume(*f);
            raw.kind = 2;
            raw.volume = &followed;
        }
        Event::Log(record) => {
            message = c_string(record.message());
            function = c_string(
                record
                    .function
                    .strip_suffix("::f")
                    .unwrap_or(record.function),
            );
            raw.kind = 3;
            raw.level = record.level as u32;
            raw.line = record.line;
            raw.time_ns = record
                .time
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| {
                    i64::try_from(since.as_nanos()).unwrap_or(i64::MAX)
                });
            raw.function = function.as_ptr();
            raw.message = message.as_ptr();
        }
    }
    // SAFETY: the application installed a callback that takes this event and its context.
    unsafe { (callback.function)(callback.context, &raw) };
}

#[unsafe(no_mangle)]
pub extern "C" fn lux_abi_version() -> u32 {
    ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn lux_backends() -> u32 {
    let bits = output::backends()
        .iter()
        .fold(0, |bits, backend| bits | 1 << backend.code());
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    let bits = bits | crate::android::backend_bits();
    bits
}

#[unsafe(no_mangle)]
pub extern "C" fn lux_now_ns() -> u64 {
    crate::stream::now_ns()
}

/// # Safety
/// `message` points to `capacity` writable bytes or is NULL with `capacity` 0; `native` is
/// NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_last_error(
    message: *mut c_char,
    capacity: usize,
    native: *mut i32,
) -> usize {
    LAST.with(|last| {
        let last = last.borrow();
        let (text, code) = last
            .as_ref()
            .map_or(("", 0), |f| (f.message.as_str(), f.native));
        if !native.is_null() {
            // SAFETY: the caller passes a writable integer or NULL.
            unsafe { *native = code };
        }
        if !message.is_null() && capacity > 0 {
            let mut n = text.len().min(capacity - 1);
            while !text.is_char_boundary(n) {
                n -= 1;
            }
            // SAFETY: `message` holds `capacity` bytes and `n + 1 <= capacity`.
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), message.cast(), n);
                *message.add(n) = 0;
            }
        }
        text.len()
    })
}

/// # Safety
/// `callback` takes `context` on the service thread of the library until it is replaced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_set_event_callback(
    callback: Option<EventFn>,
    context: *mut c_void,
    level: u32,
) {
    let callback = callback.map(|function| Callback { function, context });
    // A panic does not leave the library.
    let _ = std::panic::catch_unwind(|| events::install(callback, Level::from_code(level)));
}

/// # Safety
/// `callback` takes `context` during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_devices(callback: Option<DeviceFn>, context: *mut c_void) -> i32 {
    finish(|| {
        let callback = callback.ok_or_else(|| invalid("no callback"))?;
        for device in output::devices()? {
            let id = c_string(&device.id);
            let name = c_string(&device.name);
            let description = device.description.as_deref().map(c_string);
            // SAFETY: the caller passes a callback that takes these strings and `context`.
            unsafe {
                callback(
                    context,
                    device.backend.code(),
                    id.as_ptr(),
                    name.as_ptr(),
                    description
                        .as_ref()
                        .map_or(std::ptr::null(), |d| d.as_ptr()),
                )
            };
        }
        Ok(())
    })
}

/// # Safety
/// `config` is a valid configuration; `callback` takes `context` during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_mixers(
    config: *const lux_config,
    callback: Option<MixerFn>,
    context: *mut c_void,
) -> i32 {
    finish(|| {
        let callback = callback.ok_or_else(|| invalid("no callback"))?;
        // SAFETY: as the caller guarantees.
        let config = unsafe { self::config(config) }?;
        for mixer in output::mixers(&config)? {
            let name = c_string(&mixer.name);
            let id = mixer.id.as_deref().map(c_string);
            // SAFETY: the caller passes a callback that takes these strings and `context`.
            unsafe {
                callback(
                    context,
                    name.as_ptr(),
                    id.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
                    mixer.index,
                )
            };
        }
        Ok(())
    })
}

/// # Safety
/// `config` is a valid configuration; `callback` takes `context` during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_query(
    config: *const lux_config,
    callback: Option<QueryFn>,
    context: *mut c_void,
) -> i32 {
    finish(|| {
        let callback = callback.ok_or_else(|| invalid("no callback"))?;
        // SAFETY: as the caller guarantees.
        let config = unsafe { self::config(config) }?;
        let query = output::query(&config)?;
        let c = &query.capabilities;
        let count = |rates: &[u32]| u32::try_from(rates.len()).unwrap_or(u32::MAX);
        let supports: Vec<lux_support> = c
            .pcm
            .iter()
            .map(|s| lux_support {
                rates: s.rates_hz.as_ptr(),
                rate_count: count(&s.rates_hz),
                kind: 1,
                format: s.sample.code(),
                access: access_code(s.access),
                range_min_hz: s.range.map_or(0, |r| r.min_hz),
                range_max_hz: s.range.map_or(0, |r| r.max_hz),
            })
            .chain(c.native_dsd.iter().map(|s| lux_support {
                rates: s.bit_rates_hz.as_ptr(),
                rate_count: count(&s.bit_rates_hz),
                kind: 2,
                format: s.word.code(),
                access: access_code(s.access),
                range_min_hz: 0,
                range_max_hz: 0,
            }))
            .chain(c.dop.iter().map(|s| lux_support {
                rates: s.bit_rates_hz.as_ptr(),
                rate_count: count(&s.bit_rates_hz),
                kind: 3,
                format: s.carrier.code(),
                access: access_code(s.access),
                range_min_hz: 0,
                range_max_hz: 0,
            }))
            .collect();
        let id = query.id.as_deref().map(c_string);
        let name = query.name.as_deref().map(c_string);
        // SAFETY: the caller passes a callback that takes these values and `context`.
        unsafe {
            callback(
                context,
                id.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
                name.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
                supports.as_ptr(),
                supports.len(),
                u32::from(query.hardware_volume),
                query.hardware_volume_min_db.unwrap_or(f64::NAN),
                query.hardware_volume_max_db.unwrap_or(f64::NAN),
            )
        };
        Ok(())
    })
}

/// # Safety
/// `config` and `request` are valid; `output` and `opened` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_open(
    config: *const lux_config,
    request: *const lux_request,
    output: *mut *mut lux_output,
    opened: *mut lux_opened,
) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let config = unsafe { self::config(config) }?;
        // SAFETY: as the caller guarantees.
        let r = unsafe { request.as_ref() }.ok_or_else(|| invalid("no request"))?;
        if output.is_null() || opened.is_null() || r.rate == 0 {
            return Err(invalid(
                "lux_open requires a rate, an output and its opened slot",
            ));
        }
        let request = Request {
            rate: r.rate,
            pcm: match r.kind {
                1 => true,
                2 => false,
                _ => return Err(invalid("unknown kind")),
            },
            representation: match (r.kind, r.format) {
                (1, 0) => None,
                (1, code) => Some(Representation::Pcm(
                    PcmFormat::from_code(code).ok_or_else(|| invalid("unknown PCM format"))?,
                )),
                (_, code) => Some(Representation::Dsd(
                    DsdFormat::from_code(code).ok_or_else(|| invalid("unknown DSD format"))?,
                )),
            },
            ring_frames: r.ring_frames,
        };
        let opened_output = output::open(config, request)?;
        let applied = opened_output.opened();
        let (kind, format) = match applied.representation {
            Representation::Pcm(f) => (1, f.code()),
            Representation::Dsd(f) => (2, f.code()),
        };
        let (latency_seconds, latency_frames, latency_known) = latency(applied.latency);
        // SAFETY: as the caller guarantees.
        unsafe {
            *opened = lux_opened {
                id: opened_output.shared().id(),
                buffer_frames: applied.buffer_frames,
                period_frames: applied.period_frames,
                latency_seconds,
                kind,
                format,
                frame_bytes: applied.representation.frame_bytes(),
                access: access_code(Some(applied.access)),
                direct: u32::from(applied.direct),
                physical_rate: applied.physical_rate.unwrap_or(0),
                hardware_volume: u32::from(applied.hardware_volume),
                latency_frames,
                latency_known,
                reserved: 0,
            };
            *output = Box::into_raw(Box::new(lux_output(opened_output)));
        }
        Ok(())
    })
}

/// The output behind `output`.
///
/// # Safety
/// `output` is NULL or a handle of `lux_open` not yet closed.
unsafe fn handle<'a>(output: *mut lux_output) -> Result<&'a Output, Failure> {
    // SAFETY: as the caller guarantees.
    unsafe { output.as_ref() }
        .map(|o| &o.0)
        .ok_or_else(|| invalid("no output"))
}

/// # Safety
/// `output` is an open handle; `ring` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_ring(output: *mut lux_output, ring: *mut lux_ring_info) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let output = unsafe { handle(output) }?;
        if ring.is_null() {
            return Err(invalid("no ring slot"));
        }
        let (data, capacity, frame_bytes, write, read) = output.shared().ring();
        // SAFETY: as the caller guarantees.
        unsafe {
            *ring = lux_ring_info {
                data,
                capacity,
                write,
                read,
                frame_bytes,
                reserved: 0,
            };
        }
        Ok(())
    })
}

/// # Safety
/// `output` is an open handle; `state` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_status(output: *mut lux_output, state: *mut lux_state) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let output = unsafe { handle(output) }?;
        if state.is_null() {
            return Err(invalid("no state slot"));
        }
        let s = output.shared().status();
        let (latency_seconds, latency_frames, latency_known) = latency(s.latency);
        // SAFETY: as the caller guarantees.
        unsafe {
            *state = lux_state {
                presented: s.position.presented.unwrap_or(0),
                delay: s.position.delay,
                time_ns: s.position.time,
                silence: s.silence,
                silence_presented: s.silence_presented,
                underruns: s.underruns,
                latency_seconds,
                lost: s.lost,
                known: u32::from(s.position.presented.is_some()),
                measured: u32::from(s.position.measured),
                latency_frames,
                latency_known,
                reserved: 0,
            };
        }
        Ok(())
    })
}

/// # Safety
/// `output` is an open handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_lost(output: *mut lux_output) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        unsafe { handle(output) }?
            .shared()
            .loss()
            .map_or(Ok(()), Err)
    })
}

/// # Safety
/// `output` is an open handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_flush(output: *mut lux_output) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        match unsafe { handle(output) }?.ask(Command::Flush) {
            Reply::Done(result) => result,
            _ => Err(invalid("unexpected reply")),
        }
    })
}

/// # Safety
/// `output` is an open handle; `drained` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_drained(output: *mut lux_output, drained: *mut u32) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let output = unsafe { handle(output) }?;
        if drained.is_null() {
            return Err(invalid("no drained slot"));
        }
        let answer = match output.ask(Command::Drained) {
            Reply::Drained(result) => result?,
            Reply::Done(result) => return result,
            _ => return Err(invalid("unexpected reply")),
        };
        // SAFETY: as the caller guarantees.
        unsafe { *drained = u32::from(answer) };
        Ok(())
    })
}

/// # Safety
/// `output` is an open handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_set_playing(output: *mut lux_output, playing: u32) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        unsafe { handle(output) }.map(|o| o.shared().set_playing(playing != 0))
    })
}

/// # Safety
/// `output` is an open handle; `level` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_set_volume(
    output: *mut lux_output,
    left_gain: i32,
    right_gain: i32,
    level: *mut lux_level,
) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let output = unsafe { handle(output) }?;
        let applied = match output.ask(Command::SetVolume(
            FixedGain::from_raw(left_gain),
            FixedGain::from_raw(right_gain),
        )) {
            Reply::Level(result) => result?,
            Reply::Done(result) => return result,
            _ => return Err(invalid("unexpected reply")),
        };
        if !level.is_null() {
            // SAFETY: as the caller guarantees.
            unsafe { *level = self::level(applied) };
        }
        Ok(())
    })
}

/// # Safety
/// `output` is an open handle; `volume` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_read_volume(output: *mut lux_output, volume: *mut lux_volume) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let output = unsafe { handle(output) }?;
        if volume.is_null() {
            return Err(invalid("no volume slot"));
        }
        let followed = match output.ask(Command::ReadVolume) {
            Reply::Followed(result) => result?,
            Reply::Done(result) => return result,
            _ => return Err(invalid("unexpected reply")),
        };
        // SAFETY: as the caller guarantees.
        unsafe { *volume = followed.map(self::volume).unwrap_or_default() };
        Ok(())
    })
}

/// # Safety
/// `volume` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_device_volume(volume: *mut lux_volume) -> i32 {
    finish(|| {
        if volume.is_null() {
            return Err(invalid("no volume slot"));
        }
        #[cfg(target_os = "linux")]
        let followed = output::alsa::control::CONTROL.current();
        #[cfg(not(target_os = "linux"))]
        let followed = None;
        let followed = followed.ok_or_else(|| {
            Failure::new(
                status::VOLUME,
                0,
                "no -V control is open, or it did not read back",
            )
        })?;
        // SAFETY: as the caller guarantees.
        unsafe { *volume = self::volume(followed) };
        Ok(())
    })
}

/// The failure of the system call `call`, with the error the system recorded for it.
#[cfg(unix)]
fn last_os_failure(call: &str) -> Failure {
    let error = std::io::Error::last_os_error();
    Failure::new(
        status::NATIVE,
        error.raw_os_error().unwrap_or(0),
        format!("{call}: {error}"),
    )
}

/// # Safety
/// `pipe_or_socket` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_fd_is_pipe_or_socket(fd: i32, pipe_or_socket: *mut u32) -> i32 {
    finish(|| {
        if pipe_or_socket.is_null() {
            return Err(invalid("no pipe_or_socket slot"));
        }
        #[cfg(unix)]
        {
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: fstat fills `stat` for an open descriptor or fails.
            if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
                return Err(last_os_failure("fstat"));
            }
            // SAFETY: fstat succeeded, so it filled `stat`.
            let kind = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
            // SAFETY: as the caller guarantees.
            unsafe { *pipe_or_socket = u32::from(matches!(kind, libc::S_IFIFO | libc::S_IFSOCK)) };
            Ok(())
        }
        #[cfg(not(unix))]
        Err(Failure::new(
            status::UNSUPPORTED,
            0,
            format!("descriptor {fd}: file descriptors exist on Unix only"),
        ))
    })
}

/// # Safety
/// `duplicate` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_fd_duplicate(fd: i32, duplicate: *mut i32) -> i32 {
    finish(|| {
        if duplicate.is_null() {
            return Err(invalid("no duplicate slot"));
        }
        #[cfg(unix)]
        {
            // SAFETY: F_DUPFD_CLOEXEC duplicates an open descriptor or fails.
            let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
            if copy < 0 {
                return Err(last_os_failure("fcntl F_DUPFD_CLOEXEC"));
            }
            // SAFETY: as the caller guarantees.
            unsafe { *duplicate = copy };
            Ok(())
        }
        #[cfg(not(unix))]
        Err(Failure::new(
            status::UNSUPPORTED,
            0,
            format!("descriptor {fd}: file descriptors exist on Unix only"),
        ))
    })
}

/// # Safety
/// `previous` is NULL or writable.
#[unsafe(no_mangle)]
#[cfg_attr(not(unix), allow(unused_variables))]
pub unsafe extern "C" fn lux_fd_set_nonblocking(
    fd: i32,
    nonblocking: u32,
    previous: *mut u32,
) -> i32 {
    finish(|| {
        #[cfg(unix)]
        {
            // SAFETY: F_GETFL reads the status flags of a descriptor or fails.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 {
                return Err(last_os_failure("fcntl F_GETFL"));
            }
            let wanted = if nonblocking != 0 {
                flags | libc::O_NONBLOCK
            } else {
                flags & !libc::O_NONBLOCK
            };
            // SAFETY: F_SETFL changes only the status flags of the descriptor, the others as
            // F_GETFL read them.
            if wanted != flags && unsafe { libc::fcntl(fd, libc::F_SETFL, wanted) } < 0 {
                return Err(last_os_failure("fcntl F_SETFL"));
            }
            if !previous.is_null() {
                // SAFETY: as the caller guarantees.
                unsafe { *previous = u32::from(flags & libc::O_NONBLOCK != 0) };
            }
            Ok(())
        }
        #[cfg(not(unix))]
        Err(Failure::new(
            status::UNSUPPORTED,
            0,
            format!("descriptor {fd}: file descriptors exist on Unix only"),
        ))
    })
}

/// # Safety
/// `output` is NULL or a handle of `lux_open` not yet closed; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_close(output: *mut lux_output) {
    if !output.is_null() {
        // SAFETY: as the caller guarantees, the handle came from `Box::into_raw` in `lux_open`.
        let output = unsafe { Box::from_raw(output) };
        // A panic does not leave the library; the handle is gone either way.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| output.0.close()));
    }
}

/// Hands `text` to `callback` for the duration of the call.
///
/// # Safety
/// `callback` takes `context`.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
unsafe fn reply(callback: Option<TextFn>, context: *mut c_void, text: &str) -> Result<(), Failure> {
    let callback = callback.ok_or_else(|| invalid("no callback"))?;
    let text = c_string(text);
    // SAFETY: as the caller guarantees.
    unsafe { callback(context, text.as_ptr()) };
    Ok(())
}

/// Starts the Android drivers on the callbacks of the application; a later call reads the
/// outputs again and keeps the callbacks of the first.
///
/// # Safety
/// `callbacks` points to a table whose functions stay valid for the life of the process.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_init(callbacks: *const lux_android_callbacks) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let table = unsafe { callbacks.as_ref() }.ok_or_else(|| invalid("no callbacks"))?;
        let callbacks =
            crate::android::Callbacks::of(table).map_err(|message| invalid(&message))?;
        crate::android::init(callbacks)
    })
}

/// # Safety
/// `callback` takes `context` during the call.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_outputs(
    callback: Option<TextFn>,
    context: *mut c_void,
) -> i32 {
    finish(|| {
        let outputs = crate::android::outputs()?;
        let json = serde_json::to_string(&outputs)
            .map_err(|e| Failure::new(status::NATIVE, 0, e.to_string()))?;
        // SAFETY: as the caller guarantees.
        unsafe { reply(callback, context, &json) }
    })
}

/// # Safety
/// `output_id` is NUL-terminated; `callback` takes `context` during the call.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_specs(
    output_id: *const c_char,
    callback: Option<TextFn>,
    context: *mut c_void,
) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let output_id = unsafe { text(output_id) }?.ok_or_else(|| invalid("no output"))?;
        let specs = crate::android::specs(&output_id)?;
        let json = serde_json::to_string(&specs)
            .map_err(|e| Failure::new(status::NATIVE, 0, e.to_string()))?;
        // SAFETY: as the caller guarantees.
        unsafe { reply(callback, context, &json) }
    })
}

/// # Safety
/// `json` is NUL-terminated.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_configure(json: *const c_char) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let json = unsafe { text(json) }?.ok_or_else(|| invalid("no configuration"))?;
        crate::android::configure(&json)
    })
}

/// # Safety
/// `output_id` is NUL-terminated.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_request_permission(output_id: *const c_char) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let output_id = unsafe { text(output_id) }?.ok_or_else(|| invalid("no output"))?;
        crate::android::request_permission(&output_id)
    })
}

#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub extern "C" fn lux_android_dump() -> i32 {
    finish(crate::android::dump)
}

/// # Safety
/// `callback` takes `context` during the call.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_version(
    callback: Option<TextFn>,
    context: *mut c_void,
) -> i32 {
    // SAFETY: as the caller guarantees.
    finish(|| unsafe { reply(callback, context, &crate::android::version()) })
}

/// # Safety
/// `output` is an open handle.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_set_mute(output: *mut lux_output, muted: u32) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        match unsafe { handle(output) }?.ask(Command::SetMute(muted != 0)) {
            Reply::Done(result) => result,
            _ => Err(invalid("unexpected reply")),
        }
    })
}

/// # Safety
/// `output` is an open handle.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_set_volume_db(output: *mut lux_output, db: f64) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        match unsafe { handle(output) }?.ask(Command::SetVolumeDb(db)) {
            Reply::Done(result) => result,
            _ => Err(invalid("unexpected reply")),
        }
    })
}

/// # Safety
/// `output` is an open handle; `callback` takes `context` during the call.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_android_verify(
    output: *mut lux_output,
    callback: Option<TextFn>,
    context: *mut c_void,
) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let json = match unsafe { handle(output) }?.ask(Command::Verify) {
            Reply::Text(result) => result?,
            Reply::Done(result) => return result,
            _ => return Err(invalid("unexpected reply")),
        };
        // SAFETY: as the caller guarantees.
        unsafe { reply(callback, context, &json) }
    })
}

/// Creates a stereo Opus decoder at 48 kHz and stores its handle in `decoder`.
///
/// # Safety
/// `decoder` is writable.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_opus_create(decoder: *mut *mut lux_opus) -> i32 {
    finish(|| {
        if decoder.is_null() {
            return Err(invalid("no decoder"));
        }
        let created = Box::into_raw(Box::new(lux_opus(crate::opus::Decoder::new()?)));
        // SAFETY: as the caller guarantees.
        unsafe { *decoder = created };
        Ok(())
    })
}

/// Decodes one Opus packet of `length` bytes into `pcm`, interleaved float of at most
/// `capacity` frames, and stores the frames decoded in `frames`.
///
/// # Safety
/// `decoder` is a handle of `lux_opus_create`; `packet` holds `length` bytes; `pcm` holds
/// `capacity` stereo frames; `frames` is writable.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_opus_decode(
    decoder: *mut lux_opus,
    packet: *const u8,
    length: usize,
    pcm: *mut f32,
    capacity: u32,
    frames: *mut u32,
) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let decoder = unsafe { decoder.as_mut() }.ok_or_else(|| invalid("no decoder"))?;
        if packet.is_null() || length == 0 || pcm.is_null() || frames.is_null() {
            return Err(invalid("no packet or no PCM buffer"));
        }
        // SAFETY: as the caller guarantees.
        let packet = unsafe { std::slice::from_raw_parts(packet, length) };
        // SAFETY: as the caller guarantees.
        let pcm = unsafe {
            std::slice::from_raw_parts_mut(pcm, capacity as usize * crate::opus::CHANNELS)
        };
        let decoded = decoder.0.decode(packet, pcm)?;
        // SAFETY: as the caller guarantees; the frames fit the capacity, a u32.
        unsafe { *frames = decoded as u32 };
        Ok(())
    })
}

/// Returns an Opus decoder to the start of a stream.
///
/// # Safety
/// `decoder` is a handle of `lux_opus_create`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_opus_reset(decoder: *mut lux_opus) -> i32 {
    finish(|| {
        // SAFETY: as the caller guarantees.
        let decoder = unsafe { decoder.as_mut() }.ok_or_else(|| invalid("no decoder"))?;
        decoder.0.reset()
    })
}

/// Destroys an Opus decoder; NULL does nothing.
///
/// # Safety
/// `decoder` is NULL or a handle of `lux_opus_create`, destroyed once.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lux_opus_destroy(decoder: *mut lux_opus) {
    if !decoder.is_null() {
        // SAFETY: as the caller guarantees, the handle came from `Box::into_raw`.
        drop(unsafe { Box::from_raw(decoder) });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        lux_close, lux_device_volume, lux_drained, lux_fd_duplicate, lux_fd_is_pipe_or_socket,
        lux_fd_set_nonblocking, lux_last_error, lux_lost, lux_output, lux_state, lux_status,
        lux_volume,
    };
    use crate::{
        format::{
            Access, FixedGain, Followed, HardwareLevel, PcmFormat, Representation, VolumeError,
        },
        stream::{Failure, Latency, Opened, Output, Request, Shared, Sink, status},
    };
    use std::{collections::VecDeque, sync::Arc, time::Duration};

    /// A device that answers the drained checks it is given, in order.
    struct Scripted {
        latency: Latency,
        answers: VecDeque<Result<bool, Failure>>,
    }
    impl Sink for Scripted {
        fn opened(&self) -> Opened {
            Opened {
                representation: Representation::Pcm(PcmFormat::S32Le),
                access: Access::Shared,
                direct: false,
                physical_rate: None,
                hardware_volume: false,
                buffer_frames: 4,
                period_frames: 4,
                latency: self.latency,
            }
        }
        fn start(&mut self, _: Arc<Shared>) -> Result<(), Failure> {
            Ok(())
        }
        fn turn(&mut self) -> Result<bool, Failure> {
            Ok(false)
        }
        fn idle(&self) -> Duration {
            Duration::from_millis(1)
        }
        fn flush(&mut self) -> Result<(), Failure> {
            Ok(())
        }
        fn drained(&mut self) -> Result<bool, Failure> {
            self.answers.pop_front().expect("a scripted answer")
        }
        fn set_volume(
            &mut self,
            _: FixedGain,
            _: FixedGain,
        ) -> Result<Option<HardwareLevel>, VolumeError> {
            Err(VolumeError::Unavailable)
        }
        fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
            Err(VolumeError::Unavailable)
        }
    }

    /// The handle `lux_open` would return for a `Scripted` device.
    fn scripted(
        latency: Latency,
        answers: impl IntoIterator<Item = Result<bool, Failure>>,
    ) -> *mut lux_output {
        let sink = Scripted {
            latency,
            answers: answers.into_iter().collect(),
        };
        let request = Request {
            rate: 48_000,
            pcm: true,
            representation: None,
            ring_frames: 0,
        };
        let output = Output::open(request, move || Ok(Box::new(sink) as Box<dyn Sink>)).unwrap();
        Box::into_raw(Box::new(lux_output(output)))
    }

    fn state(output: *mut lux_output) -> lux_state {
        // SAFETY: an all-zero lux_state is valid.
        let mut state: lux_state = unsafe { std::mem::zeroed() };
        // SAFETY: an open handle and a writable state.
        assert_eq!(unsafe { lux_status(output, &mut state) }, status::OK);
        state
    }

    #[test]
    fn lux_lost_answers_the_failure_that_lost_the_output() {
        let output = scripted(
            Latency::default(),
            [Err(Failure::new(status::LOST, -19, "the device is gone"))],
        );
        let mut drained = 0;
        let mut message = [0u8; 64];
        let mut native = 0;
        // SAFETY: an open handle, writable answers and a message buffer of its length.
        unsafe {
            assert_eq!(lux_lost(output), status::OK);
            assert_eq!(lux_drained(output, &mut drained), status::LOST);
            assert_eq!(state(output).lost, status::LOST);
            assert_eq!(lux_lost(output), status::LOST);
            let length = lux_last_error(message.as_mut_ptr().cast(), message.len(), &mut native);
            assert_eq!(&message[..length], b"the device is gone");
            assert_eq!(native, -19);
            assert_eq!(lux_drained(output, &mut drained), status::LOST);
            lux_close(output);
        }
    }

    #[test]
    fn lux_drained_asks_the_device_once_per_call_and_a_failure_loses_the_output() {
        let output = scripted(
            Latency::default(),
            [
                Ok(false),
                Ok(true),
                Err(Failure::new(status::COMPLETION, 0, "unknown completion")),
            ],
        );
        let mut drained = 7;
        // SAFETY: an open handle and a writable answer.
        unsafe {
            assert_eq!(lux_drained(output, &mut drained), status::OK);
            assert_eq!(drained, 0);
            assert_eq!(lux_drained(output, &mut drained), status::OK);
            assert_eq!(drained, 1);
            assert_eq!(lux_drained(output, &mut drained), status::COMPLETION);
            assert_eq!(state(output).lost, status::COMPLETION);
            assert_eq!(lux_drained(output, &mut drained), status::COMPLETION);
            assert_eq!(lux_drained(output, std::ptr::null_mut()), status::INVALID);
            lux_close(output);
        }
    }

    #[test]
    fn lux_status_reports_the_latency_the_device_reports_now() {
        let output = scripted(
            Latency {
                seconds: None,
                frames: 0,
            },
            [],
        );
        let opened = state(output);
        assert_eq!(
            (
                opened.latency_known,
                opened.latency_seconds,
                opened.latency_frames
            ),
            (0, 0.0, 0)
        );
        // SAFETY: the handle is open.
        let shared = unsafe { &(*output).0 }.shared().clone();
        shared.set_latency(Latency {
            seconds: Some(0.0125),
            frames: 0,
        });
        let changed = state(output);
        assert_eq!(
            (changed.latency_known, changed.latency_seconds),
            (1, 0.0125)
        );
        shared.set_latency(Latency {
            seconds: None,
            frames: 96,
        });
        let frames = state(output);
        assert_eq!(
            (
                frames.latency_known,
                frames.latency_seconds,
                frames.latency_frames
            ),
            (0, 0.0, 96)
        );
        // SAFETY: the handle is open.
        unsafe { lux_close(output) };
    }

    #[test]
    fn the_latency_at_the_open_is_the_first_one_reported() {
        let output = scripted(
            Latency {
                seconds: Some(0.004),
                frames: 0,
            },
            [],
        );
        let opened = state(output);
        assert_eq!((opened.latency_known, opened.latency_seconds), (1, 0.004));
        // SAFETY: the handle is open.
        unsafe { lux_close(output) };
    }

    #[test]
    fn lux_device_volume_is_unavailable_without_an_open_control() {
        let mut volume = lux_volume::default();
        // SAFETY: a writable volume.
        assert_eq!(unsafe { lux_device_volume(&mut volume) }, status::VOLUME);
        // SAFETY: NULL is refused before any write.
        assert_eq!(
            unsafe { lux_device_volume(std::ptr::null_mut()) },
            status::INVALID
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn descriptors_are_unsupported_off_unix() {
        let mut answer = 7;
        // SAFETY: a writable answer.
        unsafe {
            assert_eq!(
                lux_fd_is_pipe_or_socket(1, &mut answer),
                status::UNSUPPORTED
            );
            assert_eq!(
                lux_fd_set_nonblocking(1, 1, &mut answer),
                status::UNSUPPORTED
            );
            let mut duplicate = 7;
            assert_eq!(lux_fd_duplicate(1, &mut duplicate), status::UNSUPPORTED);
            assert_eq!(duplicate, 7);
        }
        assert_eq!(answer, 7);
    }

    #[cfg(unix)]
    #[test]
    fn pipes_and_sockets_are_told_from_other_descriptors() {
        use std::os::fd::AsRawFd;
        let is = |fd: i32| {
            let mut answer = 7;
            // SAFETY: a writable answer.
            let code = unsafe { lux_fd_is_pipe_or_socket(fd, &mut answer) };
            (code, answer)
        };
        let (reader, writer) = std::io::pipe().unwrap();
        assert_eq!(is(reader.as_raw_fd()), (status::OK, 1));
        assert_eq!(is(writer.as_raw_fd()), (status::OK, 1));
        let (left, _right) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(is(left.as_raw_fd()), (status::OK, 1));
        let null = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/null")
            .unwrap();
        assert_eq!(is(null.as_raw_fd()), (status::OK, 0));
        let file = std::fs::File::open(env!("CARGO_MANIFEST_PATH")).unwrap();
        assert_eq!(is(file.as_raw_fd()), (status::OK, 0));
        assert_eq!(is(-1).0, status::NATIVE);
        // SAFETY: NULL is refused before any call.
        assert_eq!(
            unsafe { lux_fd_is_pipe_or_socket(reader.as_raw_fd(), std::ptr::null_mut()) },
            status::INVALID
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_duplicate_shares_the_file_and_closes_on_exec() {
        use std::os::fd::AsRawFd;
        let (_reader, writer) = std::io::pipe().unwrap();
        let mut duplicate = -1;
        // SAFETY: an open descriptor and a writable answer.
        assert_eq!(
            unsafe { lux_fd_duplicate(writer.as_raw_fd(), &mut duplicate) },
            status::OK
        );
        assert!(duplicate >= 0 && duplicate != writer.as_raw_fd());
        // SAFETY: F_GETFD and F_GETFL on open descriptors; the duplicate is closed once.
        unsafe {
            assert_eq!(
                libc::fcntl(duplicate, libc::F_GETFD) & libc::FD_CLOEXEC,
                libc::FD_CLOEXEC
            );
            assert_eq!(
                libc::fcntl(duplicate, libc::F_GETFL),
                libc::fcntl(writer.as_raw_fd(), libc::F_GETFL)
            );
            libc::close(duplicate);
            assert_eq!(lux_fd_duplicate(-1, &mut duplicate), status::NATIVE);
            assert_eq!(lux_fd_duplicate(1, std::ptr::null_mut()), status::INVALID);
        }
    }

    #[cfg(unix)]
    #[test]
    fn nonblocking_is_set_and_cleared_keeping_the_other_flags() {
        use std::os::fd::AsRawFd;
        let (_reader, writer) = std::io::pipe().unwrap();
        let fd = writer.as_raw_fd();
        // SAFETY: F_GETFL on an open descriptor.
        let flags = || unsafe { libc::fcntl(fd, libc::F_GETFL) };
        let before = flags();
        let set = |nonblocking| {
            let mut previous = 7;
            // SAFETY: a writable previous state.
            let code = unsafe { lux_fd_set_nonblocking(fd, nonblocking, &mut previous) };
            (code, previous)
        };
        assert_eq!(set(1), (status::OK, 0));
        assert_eq!(flags(), before | libc::O_NONBLOCK);
        assert_eq!(set(1), (status::OK, 1));
        assert_eq!(set(0), (status::OK, 1));
        assert_eq!(flags(), before);
        assert_eq!(set(0), (status::OK, 0));
        // SAFETY: NULL takes no previous state.
        assert_eq!(
            unsafe { lux_fd_set_nonblocking(fd, 1, std::ptr::null_mut()) },
            status::OK
        );
        assert_eq!(flags() & libc::O_NONBLOCK, libc::O_NONBLOCK);
        // SAFETY: an invalid descriptor fails before any write.
        assert_eq!(
            unsafe { lux_fd_set_nonblocking(-1, 1, std::ptr::null_mut()) },
            status::NATIVE
        );
    }
}
