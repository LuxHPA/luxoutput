// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Unsafe boundary of the CoreAudio output over the shim (`native/coreaudio_shim.c`): device
//! queries, the IOProc stream with its render callback, and device volume. The callback
//! borrows the stream payload; the atomics of `Context` decide when it may.
#![allow(unsafe_code)]

use super::{
    coreaudio::Error,
    volume::{DbControl, HardwareVolumeOffer},
};
use crate::{
    events::{log_debug, log_error, log_warn},
    format::{Access, DsdFormat, FixedGain, HardwareLevel, PcmFormat, Representation, VolumeError},
    stream::Reader,
};
use std::{
    cell::UnsafeCell,
    ffi::{CStr, CString, c_char, c_int, c_void},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::Duration,
};

/// A dB volume control as the shim reports it.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Db {
    element: u32,
    mute: u32,
    minimum: f64,
    maximum: f64,
}
/// An `AudioStreamBasicDescription` as the shim reports it.
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct StreamFormat {
    rate: f64,
    format_id: u32,
    flags: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
}
/// Stream configuration as the shim opened it. The output reads what it reports; the rest
/// keeps the layout of the C struct.
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Opened {
    device: u32,
    maximum_frames: u32,
    volume_kind: u32,
    representation: u32,
    virtual_rate: f64,
    physical_rate: f64,
    latency: f64,
    volume: [Db; 2],
    virtual_format: StreamFormat,
    physical_format: StreamFormat,
}
type Render = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    usize,
    *mut c_void,
    usize,
    u32,
    u32,
    u64,
    u64,
) -> c_int;
unsafe extern "C" {
    fn player_ca_query(
        uid: *const c_char,
        actual_uid: *mut c_char,
        uid_capacity: usize,
        name: *mut c_char,
        name_capacity: usize,
    ) -> c_int;
    fn player_ca_devices(ids: *mut u32, capacity: usize, used: *mut usize) -> c_int;
    fn player_ca_device_text(
        device: u32,
        uid: *mut c_char,
        uid_capacity: usize,
        name: *mut c_char,
        name_capacity: usize,
    ) -> c_int;
    fn player_ca_now() -> u64;
    fn player_ca_open(
        uid: *const c_char,
        rate: u32,
        exclusive: u32,
        dop: u32,
        maximum: u32,
        render: Render,
        context: *mut c_void,
        handle: *mut *mut c_void,
        out: *mut Opened,
    ) -> c_int;
    fn player_ca_start(handle: *mut c_void) -> c_int;
    fn player_ca_close(handle: *mut c_void) -> c_int;
    fn player_ca_release(handle: *mut c_void) -> c_int;
    fn player_ca_poll(handle: *mut c_void) -> c_int;
    fn player_ca_latency(handle: *mut c_void) -> f64;
    fn player_ca_volume(
        device: u32,
        element: u32,
        db: f64,
        read_mute: c_int,
        actual: *mut f64,
        actual_mute: *mut u32,
        write_status: *mut i32,
    ) -> c_int;
}

/// Output devices as `(UID, name)`.
pub(super) fn devices() -> Result<Vec<(String, String)>, Error> {
    let mut ids = [0; 256];
    let mut used = 0;
    // SAFETY: bounded writable buffers, ABI reports the initialized prefix.
    let status = unsafe { player_ca_devices(ids.as_mut_ptr(), ids.len(), &mut used) };
    if status != 0 || used > ids.len() {
        return Err(Error::Native(status));
    }
    let mut result = Vec::new();
    for device in &ids[..used] {
        let mut uid = [0 as c_char; 1024];
        let mut name = [0 as c_char; 1024];
        // SAFETY: shim writes terminated strings on success, no callback resources.
        let status = unsafe {
            player_ca_device_text(
                *device,
                uid.as_mut_ptr(),
                uid.len(),
                name.as_mut_ptr(),
                name.len(),
            )
        };
        if status == 1 {
            continue;
        }
        if status != 0 {
            return Err(Error::Native(status));
        }
        // SAFETY: successful ABI guarantees termination within these buffers.
        let (uid, name) = unsafe { (CStr::from_ptr(uid.as_ptr()), CStr::from_ptr(name.as_ptr())) };
        result.push((
            uid.to_str().map_err(|_| Error::InvalidInput)?.to_owned(),
            name.to_str().map_err(|_| Error::InvalidInput)?.to_owned(),
        ));
    }
    Ok(result)
}

/// UID and name of the device `uid` names, or of the default device, read without changing
/// the device.
pub(super) fn query(uid: Option<&str>) -> Result<(String, String), Error> {
    let target = c_uid(uid)?;
    let mut actual = [0 as c_char; 1024];
    let mut name = [0 as c_char; 1024];
    // SAFETY: fixed, writable ABI buffers with their capacities and a valid optional
    // CString; the shim keeps no pointer.
    let status = unsafe {
        player_ca_query(
            target.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            actual.as_mut_ptr(),
            actual.len(),
            name.as_mut_ptr(),
            name.len(),
        )
    };
    if status != 0 {
        return Err(Error::Native(status));
    }
    // SAFETY: on success the shim wrote terminated UTF-8 strings in these buffers.
    let (actual, name) = unsafe {
        (
            CStr::from_ptr(actual.as_ptr()),
            CStr::from_ptr(name.as_ptr()),
        )
    };
    Ok((
        actual.to_string_lossy().into_owned(),
        name.to_string_lossy().into_owned(),
    ))
}

/// Nanoseconds on the host clock of the render callback timestamps.
pub(super) fn now_ns() -> u64 {
    // SAFETY: numerical monotonic hardware time; no handle or property access.
    unsafe { player_ca_now() }
}
fn c_uid(uid: Option<&str>) -> Result<Option<CString>, Error> {
    uid.map(|s| CString::new(s.as_bytes()).map_err(|_| Error::InvalidInput))
        .transpose()
}
fn volume(out: Opened) -> HardwareVolumeOffer {
    let control = |d: Db| DbControl {
        element: d.element,
        minimum: d.minimum,
        maximum: d.maximum,
        mute: d.mute != 0,
    };
    match out.volume_kind {
        1 => HardwareVolumeOffer::DbMaster {
            control: control(out.volume[0]),
        },
        2 => HardwareVolumeOffer::DbStereo {
            left: control(out.volume[0]),
            right: control(out.volume[1]),
        },
        _ => HardwareVolumeOffer::Unavailable,
    }
}
/// `PLAYER_CA_RECONFIGURED`: poll saw the device configuration change.
const RECONFIGURED: c_int = 1;
/// `PLAYER_CA_LATENCY`: poll saw the latency change; the stream goes on.
const LATENCY: c_int = 2;
/// `PLAYER_CA_OTHER_RATE`: open found the device at another nominal rate.
const OTHER_RATE: c_int = -3;
// Bits of `Context::gate`: admission closed, payload claimed by a callback, and one ENTRY
// unit per callback inside `render`.
const CLOSED: usize = 1;
const CLAIMED: usize = 2;
const ENTRY: usize = 4;
/// A completion the callback cannot place: the duration of its frames and the latency is
/// not a valid time, or their end overflows the host clock.
const UNKNOWN: u64 = u64::MAX;

/// What the render callback holds.
struct Payload {
    /// The ring, from `Stream::start`.
    reader: Option<Reader>,
    rate: u32,
    maximum_frames: u32,
    /// The host clock at `origin_ns` of the library clock, to convert the callback
    /// timestamps.
    origin_host: u64,
    origin_ns: u64,
    /// Device frames handed to the device since the open or the last flush.
    accepted: u64,
    /// One callback of interleaved frames, to split them for a planar device.
    scratch: Vec<u8>,
    panic: Option<Box<dyn std::any::Any + Send>>,
}
/// State shared by the owner and the render callback.
struct Context {
    gate: AtomicUsize,
    fatal: AtomicUsize,
    /// Output latency in seconds, as `f64` bits: read at open and again when the device
    /// reports a change.
    latency: AtomicU64,
    /// Host time by which the frames the callback took from the ring have played;
    /// [`UNKNOWN`] once a callback could not place it, for the rest of the stream.
    completion: AtomicU64,
    payload: UnsafeCell<Payload>,
}
// SAFETY: payload mutable access exists only under CLAIMED, or on the owner after CLOSED +
// successful native cleanup + zero C/Rust entries. The static C generation gate authorizes
// the pointer before this allocation is read.
unsafe impl Sync for Context {}

unsafe extern "C" fn render(
    context: *mut c_void,
    a: *mut c_void,
    an: usize,
    b: *mut c_void,
    bn: usize,
    channels: u32,
    frames: u32,
    host_now: u64,
    host_output: u64,
) -> c_int {
    // SAFETY: C acquired a generation-qualified static registry entry before reading this
    // pointer, and retains it across this whole call. Unregister is not assumed to be a
    // barrier for callbacks selected but not yet entered. At most 65535 C entries exist, so
    // this nested Rust count cannot overflow. Synthetic callers must independently retain
    // the allocation for the call.
    let context = unsafe { &*context.cast::<Context>() };
    let state = context.gate.fetch_add(ENTRY, Ordering::AcqRel) + ENTRY;
    struct EntryGuard<'a>(&'a AtomicUsize, bool);
    impl Drop for EntryGuard<'_> {
        fn drop(&mut self) {
            if self.1 {
                self.0.fetch_and(!CLAIMED, Ordering::Release);
            }
            self.0.fetch_sub(ENTRY, Ordering::Release);
        }
    }
    let mut guard = EntryGuard(&context.gate, false);
    if state & CLOSED != 0 {
        return 0;
    }
    if context.fatal.load(Ordering::Acquire) != 0 {
        return -1;
    }
    if state & CLAIMED != 0
        || context
            .gate
            .compare_exchange(state, state | CLAIMED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        context.fatal.store(1, Ordering::Release);
        return -1;
    }
    guard.1 = true;
    // SAFETY: no mutable reference was formed before the exclusive atomic claim.
    let payload = unsafe { &mut *context.payload.get() };
    // A panic is caught before the C boundary and fails the stream for good; its payload
    // waits in `Payload::panic`, dropped with the stream off the real-time thread.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if a.is_null() || frames == 0 || frames > payload.maximum_frames {
            return Err(Error::InvalidInput);
        }
        let need = usize::try_from(frames)
            .ok()
            .and_then(|n| n.checked_mul(4))
            .ok_or(Error::InvalidInput)?;
        let interleaved = channels == 2 && b.is_null() && an >= need * 2;
        let planar = channels == 1
            && !b.is_null()
            && an >= need
            && bn >= need
            && ((a as usize)
                .checked_add(need)
                .is_some_and(|end| end <= b as usize)
                || (b as usize)
                    .checked_add(need)
                    .is_some_and(|end| end <= a as usize));
        if !interleaved && !planar {
            return Err(Error::InvalidInput);
        }
        let reader = payload.reader.as_mut().ok_or(Error::InvalidInput)?;
        if reader.serve_flush() {
            payload.accepted = 0;
        }
        let latency = f64::from_bits(context.latency.load(Ordering::Acquire));
        let timed = host_output >= host_now && host_output != 0;
        let rate = f64::from(payload.rate);
        let delay = if timed {
            Some(((host_output - host_now) as f64 / 1e9 + latency) * rate)
                .filter(|d| d.is_finite() && *d >= 0.0 && *d <= u64::MAX as f64)
                .map(|d| d.ceil() as u64)
        } else {
            None
        };
        let time = host_now
            .checked_sub(payload.origin_host)
            .map(|elapsed| payload.origin_ns.saturating_add(elapsed));
        reader.publish(crate::stream::Position {
            presented: delay
                .filter(|_| time.is_some())
                .map(|delay| payload.accepted.saturating_sub(delay)),
            measured: false,
            delay: delay.unwrap_or(0),
            time: time.unwrap_or(0),
        });
        // Frames taken from the ring now have played once this callback's buffer and the
        // device latency have; without a valid output timestamp they leave now. A completion
        // that cannot be placed stays unknown: UNKNOWN is above every deadline.
        if reader.available() > 0 {
            let duration = (f64::from(frames) / rate + latency) * 1e9;
            let base = if timed { host_output } else { host_now };
            let deadline = (duration.is_finite() && duration >= 0.0 && duration <= u64::MAX as f64)
                .then(|| base.checked_add(duration.ceil() as u64))
                .flatten();
            context
                .completion
                .fetch_max(deadline.unwrap_or(UNKNOWN), Ordering::AcqRel);
        }
        let bytes = if interleaved {
            // SAFETY: shim validated native buffer; exact checked writable extent.
            unsafe { std::slice::from_raw_parts_mut(a.cast::<u8>(), need * 2) }
        } else {
            &mut payload.scratch[..need * 2]
        };
        let taken = reader.read(bytes);
        let taken_bytes = usize::try_from(taken).map_err(|_| Error::InvalidInput)? * 8;
        if taken_bytes < bytes.len() {
            reader.silence(&mut bytes[taken_bytes..]);
        }
        if planar {
            // SAFETY: both extents validated and proven disjoint before slices.
            let (left, right) = unsafe {
                (
                    std::slice::from_raw_parts_mut(a.cast::<u8>(), need),
                    std::slice::from_raw_parts_mut(b.cast::<u8>(), need),
                )
            };
            for ((frame, l), r) in payload.scratch[..need * 2]
                .as_chunks::<8>()
                .0
                .iter()
                .zip(left.as_chunks_mut::<4>().0)
                .zip(right.as_chunks_mut::<4>().0)
            {
                l.copy_from_slice(&frame[..4]);
                r.copy_from_slice(&frame[4..]);
            }
        }
        payload.accepted = payload.accepted.saturating_add(u64::from(frames));
        Ok(())
    }));
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(_)) => {
            context.fatal.store(1, Ordering::Release);
            -1
        }
        Err(panic) => {
            payload.panic = Some(panic);
            context.fatal.store(1, Ordering::Release);
            -1
        }
    }
}

/// What a stream opened, as the owner keeps it.
#[derive(Clone, Copy, Debug)]
pub(super) struct StreamOpened {
    pub(super) representation: Representation,
    pub(super) device: u32,
    pub(super) maximum_frames: u32,
    pub(super) physical_rate: f64,
    /// Output latency in seconds, when the device reports a valid one.
    pub(super) latency: Option<f64>,
    pub(super) volume: HardwareVolumeOffer,
}

/// An IOProc stream with its callback context.
pub(super) struct Stream {
    handle: *mut c_void,
    context: Box<Context>,
}
impl Stream {
    /// Opens the stream at `rate`, for DoP when `dop`. The stream comes back on failure
    /// too, so that dropping it releases what was opened.
    pub(super) fn open(
        uid: Option<&str>,
        rate: u32,
        dop: bool,
        access: Access,
        maximum_frames: u32,
    ) -> (Self, Result<StreamOpened, Error>) {
        let mut stream = Self {
            handle: std::ptr::null_mut(),
            context: Box::new(Context {
                gate: AtomicUsize::new(CLOSED),
                fatal: AtomicUsize::new(0),
                latency: AtomicU64::new(0),
                // Nothing taken yet, so nothing left to drain.
                completion: AtomicU64::new(now_ns()),
                payload: UnsafeCell::new(Payload {
                    reader: None,
                    rate,
                    maximum_frames,
                    origin_host: now_ns(),
                    origin_ns: crate::stream::now_ns(),
                    accepted: 0,
                    scratch: vec![0; maximum_frames as usize * 8],
                    panic: None,
                }),
            }),
        };
        let result = (|| {
            let target = c_uid(uid)?;
            let mut out = Opened::default();
            // SAFETY: stable Context, no native start, owner-local handle/output.
            let status = unsafe {
                player_ca_open(
                    target.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                    rate,
                    u32::from(access == Access::Exclusive),
                    u32::from(dop),
                    maximum_frames,
                    render,
                    (&*stream.context as *const Context).cast_mut().cast(),
                    &mut stream.handle,
                    &mut out,
                )
            };
            if status != 0 {
                // -2 with no handle is the shim's busy result; other failures may leave a
                // handle for close to release.
                if status == -2 && stream.handle.is_null() {
                    return Err(Error::Busy);
                }
                if status == OTHER_RATE {
                    return Err(Error::NominalRate(out.physical_rate.round() as u32));
                }
                return Err(Error::Native(status));
            }
            if out.maximum_frames == 0 || out.maximum_frames > maximum_frames {
                return Err(Error::InvalidInput);
            }
            let representation = match out.representation {
                0 => Representation::Pcm(PcmFormat::S32Le),
                1 => Representation::Dsd(DsdFormat::DopS32LeftLe),
                2 => Representation::Dsd(DsdFormat::Dop24In32Le),
                _ => return Err(Error::InvalidInput),
            };
            let latency = (out.latency.is_finite() && out.latency >= 0.0).then_some(out.latency);
            stream
                .context
                .latency
                .store(latency.unwrap_or(0.0).to_bits(), Ordering::Release);
            Ok(StreamOpened {
                representation,
                device: out.device,
                maximum_frames: out.maximum_frames,
                physical_rate: out.physical_rate,
                latency,
                volume: volume(out),
            })
        })();
        (stream, result)
    }
    /// Installs the ring, opens callback admission and starts the device.
    pub(super) fn start(&mut self, reader: Reader) -> Result<(), Error> {
        // SAFETY: admission remains CLOSED and this stream has never started.
        unsafe {
            (*self.context.payload.get()).reader = Some(reader);
        }
        // Clear only CLOSED: entries already counted in the gate must stay.
        self.context.gate.fetch_and(!CLOSED, Ordering::AcqRel);
        // SAFETY: payload installed before admission/Start (which may callback synchronously).
        let status = unsafe { player_ca_start(self.handle) };
        if status == 0 {
            Ok(())
        } else {
            Err(Error::Native(status))
        }
    }
    /// Checks for native and callback faults, and reads the latency again when the device
    /// reports a change; returns the new latency in seconds when it is valid.
    pub(super) fn poll(&mut self) -> Result<Option<f64>, Error> {
        // SAFETY: live owner-local handle. C checks the static fault high-water before
        // native flags, even when an IOProc return status was ignored.
        let mut status = unsafe { player_ca_poll(self.handle) };
        let mut changed = None;
        if status == LATENCY {
            // SAFETY: live owner-local handle of an open stream.
            let latency = unsafe { player_ca_latency(self.handle) };
            if latency.is_finite() && latency >= 0.0 {
                self.context
                    .latency
                    .store(latency.to_bits(), Ordering::Release);
                log_debug!("latency {} ms", (latency * 1000.0) as u32);
                changed = Some(latency);
            }
            status = 0;
        }
        if status == RECONFIGURED {
            Err(Error::Reconfigured)
        } else if status != 0 {
            Err(Error::Native(status))
        } else if self.context.fatal.load(Ordering::Acquire) != 0 {
            Err(Error::Callback)
        } else {
            Ok(changed)
        }
    }
    /// Whether the frames the callback took from the ring have played; fails with
    /// `CompletionUnavailable` once a callback could not place them.
    pub(super) fn completed(&self) -> Result<bool, Error> {
        match self.context.completion.load(Ordering::Acquire) {
            UNKNOWN => Err(Error::CompletionUnavailable),
            completion => Ok(now_ns() >= completion),
        }
    }
    /// Closes admission, stops and releases the native stream. Fails with
    /// `QuiescenceBlocked` while a callback or the native cleanup is still running.
    fn close(&mut self) -> Result<(), Error> {
        self.context.gate.fetch_or(CLOSED, Ordering::AcqRel);
        if !self.handle.is_null() {
            // SAFETY: C closes its registry before Stop/unregister. Successful cleanup does
            // not yet free the C handle or release the static slot.
            let status = unsafe { player_ca_close(self.handle) };
            if status != 0 {
                return Err(Error::QuiescenceBlocked(status));
            }
        }
        if self.context.gate.load(Ordering::Acquire) != CLOSED {
            return Err(Error::QuiescenceBlocked(-1));
        }
        if !self.handle.is_null() {
            // SAFETY: native cleanup succeeded, registry is CLOSED/drained and the Rust gate
            // is CLOSED with no claim/entries. No future native callback can read this
            // allocation, even after a new registration.
            let status = unsafe { player_ca_release(self.handle) };
            if status != 0 {
                return Err(Error::QuiescenceBlocked(status));
            }
            self.handle = std::ptr::null_mut();
        }
        Ok(())
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        // Wait until the native side has let go, even while unwinding: until then the
        // callback may still borrow the ring and its storage.
        let mut reported = false;
        while let Err(error) = self.close() {
            if !reported {
                log_warn!("{error}; waiting for the stream to stop");
                reported = true;
            }
            std::thread::park_timeout(Duration::from_millis(100));
        }
    }
}

/// Applies the gains to the controls of `offer`, checks the readback and returns it, with
/// the mute the device actually holds.
pub(super) fn set_device_volume(
    device: u32,
    offer: HardwareVolumeOffer,
    left: FixedGain,
    right: FixedGain,
) -> Result<Option<HardwareLevel>, VolumeError> {
    let settings = offer.preflight(left, right)?;
    let controls = match offer {
        HardwareVolumeOffer::DbStereo { left, right } => [left, right],
        HardwareVolumeOffer::DbMaster { control } => [control; 2],
        HardwareVolumeOffer::Unavailable => return Err(VolumeError::Unavailable),
    };
    let mut levels = [f64::NEG_INFINITY; 2];
    let mut muted = false;
    for (index, setting) in settings.into_iter().enumerate() {
        let Some(setting) = setting else {
            continue;
        };
        let mut db = 0.0;
        let mut mute = 0;
        let mut write_status = 0;
        // SAFETY: plain property calls on a device ID with initialized out parameters; both
        // controls passed preflight.
        let status = unsafe {
            player_ca_volume(
                device,
                setting.element,
                setting.decibels,
                i32::from(setting.mute),
                &mut db,
                &mut mute,
                &mut write_status,
            )
        };
        if status != 0 {
            return Err(VolumeError::Native);
        }
        if write_status != 0 {
            log_error!(
                "volume {:?} dB on element {}: OSStatus {write_status}; level read back",
                setting.decibels,
                setting.element
            );
        } else {
            controls[index].validate_readback(db)?;
            if setting.decibels == f64::NEG_INFINITY && db != f64::NEG_INFINITY {
                return Err(VolumeError::Readback);
            }
        }
        levels[index] = db;
        muted |= setting.mute && mute != 0;
    }
    // A master control holds one level for both channels.
    if settings[1].is_none() {
        levels[1] = levels[0];
    }
    Ok(Some(HardwareLevel::decibels(levels[0], levels[1], muted)))
}

#[cfg(test)]
mod tests {
    use super::{CLAIMED, CLOSED, Context, Error, Payload, Stream, now_ns, render};
    use crate::{
        format::{PcmFormat, Representation},
        stream::{Reader, Shared},
    };
    use std::{
        cell::UnsafeCell,
        ffi::c_void,
        sync::{
            Arc,
            atomic::{AtomicU64, AtomicUsize, Ordering},
        },
    };

    /// A stream with no native handle, its admission open and a ring of 16 S32 frames.
    fn synthetic_stream() -> (Stream, Arc<Shared>) {
        let shared = Shared::new(Representation::Pcm(PcmFormat::S32Le), 16).unwrap();
        let stream = Stream {
            handle: std::ptr::null_mut(),
            context: Box::new(Context {
                gate: AtomicUsize::new(0),
                fatal: AtomicUsize::new(0),
                latency: AtomicU64::new(0),
                completion: AtomicU64::new(0),
                payload: UnsafeCell::new(Payload {
                    reader: Some(Reader::new(shared.clone())),
                    rate: 48_000,
                    maximum_frames: 8,
                    origin_host: now_ns(),
                    origin_ns: crate::stream::now_ns(),
                    accepted: 0,
                    scratch: vec![0; 64],
                    panic: None,
                }),
            }),
        };
        (stream, shared)
    }

    /// Writes `frames` frames of the bytes `1..=8` each into the ring.
    fn fill(shared: &Shared, frames: u64) {
        let (data, capacity, frame, write, _) = shared.ring();
        // SAFETY: the test writes frames the reader has not been given, within the ring.
        unsafe {
            let start = (*write).load(Ordering::Relaxed);
            for n in start..start + frames {
                let at = data.add(((n % capacity) * u64::from(frame)) as usize);
                std::ptr::copy_nonoverlapping([1u8, 2, 3, 4, 5, 6, 7, 8].as_ptr(), at, 8);
            }
            (*write).store(start + frames, Ordering::Release);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn call(
        stream: &mut Stream,
        a: *mut c_void,
        an: usize,
        b: *mut c_void,
        bn: usize,
        channels: u32,
        frames: u32,
        host_now: u64,
        host_output: u64,
    ) -> i32 {
        // SAFETY: the context outlives the call and no native callback runs.
        unsafe {
            render(
                (&mut *stream.context as *mut Context).cast::<c_void>(),
                a,
                an,
                b,
                bn,
                channels,
                frames,
                host_now,
                host_output,
            )
        }
    }

    #[test]
    fn render_gate_refuses_overlapping_callbacks_and_admits_none_once_closed() {
        let (mut stream, shared) = synthetic_stream();
        fill(&shared, 2);
        // A second callback while one holds the payload fails the stream without touching it.
        stream.context.gate.fetch_or(CLAIMED, Ordering::AcqRel);
        let mut bytes = [0u8; 16];
        let pointer = bytes.as_mut_ptr().cast();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                0,
                0
            ),
            -1
        );
        assert_eq!(stream.context.fatal.load(Ordering::Acquire), 1);
        assert_eq!(shared.queued(), 2);
        // Once closed, callbacks return without entering, failed or not.
        stream.context.gate.store(CLOSED, Ordering::Release);
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                0,
                0
            ),
            0
        );
        assert_eq!(stream.context.gate.load(Ordering::Acquire), CLOSED);
        assert_eq!(shared.queued(), 2);
    }

    #[test]
    fn render_takes_the_ring_interleaved_or_planar_and_fills_the_rest_with_silence() {
        let (mut stream, shared) = synthetic_stream();
        fill(&shared, 1);
        let mut interleaved = [0xffu8; 16];
        let host = now_ns();
        let pointer = interleaved.as_mut_ptr().cast();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                host + 1
            ),
            0
        );
        assert_eq!(
            interleaved,
            [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 0, 0, 0, 0]
        );

        fill(&shared, 2);
        let mut planar = [0xffu8; 16];
        let (left, right) = planar.split_at_mut(8);
        let host = now_ns();
        assert_eq!(
            call(
                &mut stream,
                left.as_mut_ptr().cast(),
                8,
                right.as_mut_ptr().cast(),
                8,
                1,
                2,
                host,
                host + 1,
            ),
            0
        );
        assert_eq!(planar, [1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7, 8, 5, 6, 7, 8]);
        let status = shared.status();
        assert_eq!(status.silence, 1);
        // Two frames accepted before the second callback, one device frame of delay.
        assert_eq!(status.position.presented, Some(1));
        assert_eq!(status.position.delay, 1);
        assert!(!status.position.measured);
    }

    #[test]
    fn render_refuses_bad_buffers_without_touching_the_ring() {
        let host = now_ns();
        // A buffer short of two interleaved frames.
        let (mut stream, shared) = synthetic_stream();
        fill(&shared, 2);
        let mut short = [0u8; 15];
        let pointer = short.as_mut_ptr().cast();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                15,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                0
            ),
            -1
        );
        assert_eq!(
            (
                stream.context.fatal.load(Ordering::Acquire),
                shared.queued()
            ),
            (1, 2)
        );
        // Planar channels that overlap.
        let (mut stream, shared) = synthetic_stream();
        fill(&shared, 2);
        let mut overlapping = [0u8; 8];
        let pointer = overlapping.as_mut_ptr().cast();
        assert_eq!(call(&mut stream, pointer, 8, pointer, 8, 1, 2, host, 0), -1);
        assert_eq!(
            (
                stream.context.fatal.load(Ordering::Acquire),
                shared.queued()
            ),
            (1, 2)
        );
        // More frames than the stream opened for.
        let (mut stream, shared) = synthetic_stream();
        fill(&shared, 2);
        let mut bounded = [0u8; 128];
        let pointer = bounded.as_mut_ptr().cast();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                128,
                std::ptr::null_mut(),
                0,
                2,
                9,
                host,
                0
            ),
            -1
        );
        assert_eq!(
            (
                stream.context.fatal.load(Ordering::Acquire),
                shared.queued()
            ),
            (1, 2)
        );
    }

    #[test]
    fn completion_covers_the_callback_and_the_latency_only_while_the_ring_has_frames() {
        let (mut stream, shared) = synthetic_stream();
        stream
            .context
            .latency
            .store(0.001_f64.to_bits(), Ordering::Release);
        let mut bytes = [0u8; 16];
        let pointer = bytes.as_mut_ptr().cast();
        // Silence only: nothing to wait for.
        let host = now_ns();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                host + 1_000_000
            ),
            0
        );
        assert_eq!(stream.context.completion.load(Ordering::Acquire), 0);
        // Frames taken: their callback and the latency, from the output time.
        fill(&shared, 2);
        let host = now_ns();
        let output = host + 1_000_000;
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                output
            ),
            0
        );
        let pre = ((2.0 / 48_000.0 + 0.001) * 1e9_f64).ceil() as u64;
        assert_eq!(
            stream.context.completion.load(Ordering::Acquire),
            output + pre
        );
        // Without an output timestamp the frames leave at the callback time.
        fill(&shared, 2);
        stream
            .context
            .latency
            .store(0.0_f64.to_bits(), Ordering::Release);
        let later = output + pre + 1;
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                later,
                0
            ),
            0
        );
        let drain = (2e9 / 48_000.0_f64).ceil() as u64;
        assert_eq!(
            stream.context.completion.load(Ordering::Acquire),
            later + drain
        );
    }

    #[test]
    fn a_completion_the_callback_cannot_place_stays_unknown() {
        let (mut stream, shared) = synthetic_stream();
        let mut bytes = [0u8; 16];
        let pointer = bytes.as_mut_ptr().cast();
        assert_eq!(stream.completed(), Ok(true));
        // A latency whose sum with the callback is no valid time leaves the end unknown.
        stream
            .context
            .latency
            .store(f64::MAX.to_bits(), Ordering::Release);
        fill(&shared, 2);
        let host = now_ns();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                host
            ),
            0
        );
        assert_eq!(stream.completed(), Err(Error::CompletionUnavailable));
        // A later callback that places its frames leaves the completion unknown.
        stream
            .context
            .latency
            .store(0.001_f64.to_bits(), Ordering::Release);
        fill(&shared, 2);
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                host
            ),
            0
        );
        assert_eq!(stream.completed(), Err(Error::CompletionUnavailable));
    }

    #[test]
    fn a_completion_past_the_host_clock_is_unknown() {
        let (mut stream, shared) = synthetic_stream();
        let mut bytes = [0u8; 16];
        let pointer = bytes.as_mut_ptr().cast();
        fill(&shared, 2);
        let output = u64::MAX - 1;
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                output - 1,
                output
            ),
            0
        );
        assert_eq!(stream.completed(), Err(Error::CompletionUnavailable));
    }

    #[test]
    fn a_flush_served_by_the_callback_starts_the_position_again() {
        let (mut stream, shared) = synthetic_stream();
        fill(&shared, 4);
        let mut bytes = [0u8; 16];
        let pointer = bytes.as_mut_ptr().cast();
        let host = now_ns();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                host
            ),
            0
        );
        let request = shared.request_flush();
        assert_eq!(
            call(
                &mut stream,
                pointer,
                16,
                std::ptr::null_mut(),
                0,
                2,
                2,
                host,
                host
            ),
            0
        );
        assert!(shared.flushed(request));
        assert_eq!(shared.queued(), 0);
        assert_eq!(bytes, [0; 16]);
        assert_eq!(shared.status().position.presented, Some(0));
    }
}
