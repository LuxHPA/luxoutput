// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Safe wrappers over the ALSA shim (`native/alsa_shim.c`): owned PCM and mixer
//! handles, device listing and the library log hook. Every call is synchronous
//! and no native pointer leaves these types.
#![allow(unsafe_code)]
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::NonNull,
    sync::atomic::{AtomicU64, Ordering},
};

/// Configuration read back by `player_alsa_open`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Opened {
    pub(crate) rate: u32,
    pub(crate) format: u32,
    pub(crate) mmap: u32,
    pub(crate) hardware: u32,
    pub(crate) buffer: u64,
    pub(crate) period: u64,
    pub(crate) card: i32,
    pub(crate) device: u32,
    pub(crate) subdevice: u32,
}
/// Samples of [`query`], in the order of `query_formats` in the shim.
pub(crate) const QUERY_FORMATS: usize = 13;
/// Outcome of `player_alsa_query`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Query {
    pub(crate) hardware: u32,
    pub(crate) card: i32,
    pub(crate) card_name: [u8; 128],
    pub(crate) pcm_name: [u8; 128],
    pub(crate) rates: [u32; QUERY_FORMATS],
    pub(crate) rate_min: [u32; QUERY_FORMATS],
    pub(crate) rate_max: [u32; QUERY_FORMATS],
}
/// Range of a mixer control: raw steps, and dB in hundredths when `db` is set.
/// `stereo` is set when the two channels are independent.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MixerInfo {
    pub(crate) raw_min: i64,
    pub(crate) raw_max: i64,
    pub(crate) db_min: i64,
    pub(crate) db_max: i64,
    pub(crate) db: u32,
    pub(crate) stereo: u32,
}
/// The levels a channel of a mixer control may take: hundredths of a dB when it has a dB scale,
/// otherwise one raw step.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Levels {
    pub(crate) lowest: i64,
    pub(crate) highest: i64,
}
unsafe extern "C" {
    fn player_alsa_open(
        name: *const c_char,
        rate: u32,
        format: u32,
        io: u32,
        exclusive: u32,
        buffer_time: u32,
        buffer_value: u64,
        period_count: u32,
        period_value: u64,
        result: *mut *mut c_void,
        opened: *mut Opened,
    ) -> i32;
    fn player_alsa_close(pcm: *mut c_void);
    fn player_alsa_avail(pcm: *mut c_void) -> i64;
    fn player_alsa_prepare(pcm: *mut c_void) -> i32;
    fn player_alsa_resume(pcm: *mut c_void) -> i32;
    fn player_alsa_start(pcm: *mut c_void) -> i32;
    fn player_alsa_lock_memory() -> i32;
    fn player_alsa_priority(priority: u32) -> i32;
    fn player_alsa_state(pcm: *mut c_void) -> i32;
    fn player_alsa_status(pcm: *mut c_void, delay: *mut i64) -> i32;
    fn player_alsa_write(pcm: *mut c_void, bytes: *const u8, frames: u64) -> i64;
    fn player_alsa_begin(pcm: *mut c_void, requested: u64, frames: *mut u64) -> i32;
    fn player_alsa_mmap_write(pcm: *mut c_void, bytes: *const u8, frames: u64, width: u32) -> i64;
    fn player_alsa_cancel_map(pcm: *mut c_void);
    fn player_mixer_open(
        device: *const c_char,
        name: *const c_char,
        index: u32,
        result: *mut *mut c_void,
        info: *mut MixerInfo,
    ) -> i32;
    fn player_mixer_close(mixer: *mut c_void);
    fn player_mixer_get(mixer: *mut c_void, level: *mut i64, raw: *mut i64, mute: *mut i32) -> i32;
    fn player_mixer_set(
        mixer: *mut c_void,
        left: Levels,
        right: Levels,
        level: *mut i64,
        raw: *mut i64,
        actual_mute: *mut i32,
        write_error: *mut i32,
    ) -> i32;
    fn player_mixer_events(mixer: *mut c_void) -> i32;
    fn player_alsa_log(sink: Option<extern "C" fn(i32, *const c_char)>);
    fn snd_strerror(errnum: i32) -> *const c_char;
    fn player_alsa_query(
        name: *const c_char,
        pcm_rates: *const u32,
        pcm_count: u32,
        dsd_rates: *const u32,
        dsd_count: u32,
        out: *mut Query,
    ) -> i32;
    fn player_alsa_list(
        emit: extern "C" fn(*mut c_void, *const c_char, *const c_char, u32) -> i32,
        context: *mut c_void,
        mixer: *const c_char,
    ) -> i32;
}
fn checked(code: i32) -> Result<(), i32> {
    if code < 0 { Err(code) } else { Ok(()) }
}
fn cstring(s: &str) -> Result<CString, i32> {
    CString::new(s).map_err(|_| -libc::EINVAL)
}

/// An open playback PCM.
pub(crate) struct Pcm {
    pointer: NonNull<c_void>,
    pub(crate) observed: Opened,
}
// SAFETY: PCM has one owner, synchronous calls, no callbacks; never Sync.
unsafe impl Send for Pcm {}
impl Pcm {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open(
        name: &str,
        rate: u32,
        format: u32,
        io: u32,
        exclusive: bool,
        buffer_time: bool,
        buffer_value: u64,
        period_count: bool,
        period_value: u64,
    ) -> Result<Self, i32> {
        let name = cstring(name)?;
        let mut pointer = std::ptr::null_mut();
        let mut observed = Opened::default();
        // SAFETY: valid C string, initialized POD out parameters; C cleans failure.
        checked(unsafe {
            player_alsa_open(
                name.as_ptr(),
                rate,
                format,
                io,
                u32::from(exclusive),
                u32::from(buffer_time),
                buffer_value,
                u32::from(period_count),
                period_value,
                &mut pointer,
                &mut observed,
            )
        })?;
        Ok(Self {
            pointer: NonNull::new(pointer).ok_or(-libc::EIO)?,
            observed,
        })
    }
    pub(crate) fn avail(&mut self) -> Result<u64, i32> {
        // SAFETY: exclusive live handle, no area access in progress.
        let n = unsafe { player_alsa_avail(self.pointer.as_ptr()) };
        if n < 0 {
            Err(i32::try_from(n).unwrap_or(-libc::EIO))
        } else {
            Ok(n as u64)
        }
    }
    pub(crate) fn state(&mut self) -> i32 {
        // SAFETY: exclusive live handle.
        unsafe { player_alsa_state(self.pointer.as_ptr()) }
    }
    pub(crate) fn prepare(&mut self) -> Result<(), i32> {
        // SAFETY: exclusive live handle; C has no retained Rust storage.
        checked(unsafe { player_alsa_prepare(self.pointer.as_ptr()) })
    }
    pub(crate) fn resume(&mut self) -> Result<(), i32> {
        // SAFETY: exclusive live nonblocking handle.
        checked(unsafe { player_alsa_resume(self.pointer.as_ptr()) })
    }
    pub(crate) fn start(&mut self) -> Result<(), i32> {
        // SAFETY: exclusive live handle.
        checked(unsafe { player_alsa_start(self.pointer.as_ptr()) })
    }
    /// Frames queued ahead of the DAC; `-EAGAIN` unless running.
    pub(crate) fn delay(&mut self) -> Result<u64, i32> {
        let mut delay = 0;
        // SAFETY: initialized out parameter, exclusive live handle.
        checked(unsafe { player_alsa_status(self.pointer.as_ptr(), &mut delay) })?;
        u64::try_from(delay).map_err(|_| -libc::ERANGE)
    }
    /// Maps up to `requested` frames of the mmap area and returns how many are mapped.
    pub(crate) fn begin(&mut self, requested: u64) -> Result<u64, i32> {
        let mut frames = 0;
        // SAFETY: exclusive handle, C tracks the sole mapping; no memory borrowed.
        checked(unsafe { player_alsa_begin(self.pointer.as_ptr(), requested, &mut frames) })?;
        if frames > requested {
            self.cancel_map();
            return Err(-libc::EIO);
        }
        Ok(frames)
    }
    /// Releases a mapped area without committing any frame.
    pub(crate) fn cancel_map(&mut self) {
        // SAFETY: zero commit releases any outstanding area without accepting data.
        unsafe { player_alsa_cancel_map(self.pointer.as_ptr()) }
    }
    /// Writes `frames` interleaved stereo frames of `width`-byte samples, through
    /// the mapped area when the PCM uses mmap; returns the frames accepted.
    pub(crate) fn write(&mut self, bytes: &[u8], frames: u64, width: u32) -> Result<u64, i32> {
        let length = frames
            .checked_mul(u64::from(width))
            .and_then(|n| n.checked_mul(2))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(-libc::EINVAL)?;
        if !(1..=4).contains(&width) || length > bytes.len() {
            return Err(-libc::EINVAL);
        }
        // SAFETY: slice covers all frames, remains borrowed through synchronous
        // ALSA call. mmap layout/range is checked by the header-compiled shim.
        let n = unsafe {
            if self.observed.mmap != 0 {
                player_alsa_mmap_write(self.pointer.as_ptr(), bytes.as_ptr(), frames, width)
            } else {
                player_alsa_write(self.pointer.as_ptr(), bytes.as_ptr(), frames)
            }
        };
        if n < 0 {
            Err(i32::try_from(n).unwrap_or(-libc::EIO))
        } else if n as u64 > frames {
            Err(-libc::EIO)
        } else {
            Ok(n as u64)
        }
    }
}
/// R2's snd_strerror text for a negative ALSA or errno code; static, no allocation.
pub(crate) fn strerror(code: i32) -> &'static str {
    // SAFETY: snd_strerror returns a static NUL-terminated string for any code.
    let text = unsafe { snd_strerror(code) };
    if text.is_null() {
        return "";
    }
    // SAFETY: non-null static string, never freed.
    unsafe { CStr::from_ptr(text) }.to_str().unwrap_or_default()
}
/// Locks the process memory and stops the allocator from trimming or mapping it.
pub(crate) fn lock_memory() -> Result<(), i32> {
    // SAFETY: process-wide settings only; failure reported.
    checked(unsafe { player_alsa_lock_memory() })
}
/// Moves the calling thread to `SCHED_FIFO` at `priority`.
pub(crate) fn priority(priority: u32) -> Result<(), i32> {
    // SAFETY: changes only the calling owner thread; permission failure reported.
    checked(unsafe { player_alsa_priority(priority) })
}
impl Drop for Pcm {
    fn drop(&mut self) {
        // SAFETY: sole owning handle; no outstanding synchronous borrow/callback.
        unsafe { player_alsa_close(self.pointer.as_ptr()) }
    }
}
/// An open simple mixer control.
pub(crate) struct Mixer {
    pointer: NonNull<c_void>,
    pub(crate) info: MixerInfo,
}
// SAFETY: one thread at a time uses a mixer: `VolumeControl` keeps it under its
// mutex, a listing keeps it local; the shim's control callback runs only inside
// `events`, on the thread that holds it.
unsafe impl Send for Mixer {}
impl Mixer {
    pub(crate) fn open(device: &str, name: &str, index: u32) -> Result<Self, i32> {
        let device = cstring(device)?;
        let name = cstring(name)?;
        let mut pointer = std::ptr::null_mut();
        let mut info = MixerInfo::default();
        // SAFETY: valid strings/POD out parameters; C owns and cleans its handles.
        checked(unsafe {
            player_mixer_open(
                device.as_ptr(),
                name.as_ptr(),
                index,
                &mut pointer,
                &mut info,
            )
        })?;
        Ok(Self {
            pointer: NonNull::new(pointer).ok_or(-libc::EIO)?,
            info,
        })
    }
    /// The levels, the raw steps and whether the switch is off: levels in
    /// hundredths of a dB on a control with a dB scale, raw steps otherwise.
    pub(crate) fn get(&mut self) -> Result<Readback, i32> {
        let mut readback = Readback::default();
        let mut mute = 0;
        // SAFETY: exclusive live mixer, two-element initialized readback arrays.
        checked(unsafe {
            player_mixer_get(
                self.pointer.as_ptr(),
                readback.level.as_mut_ptr(),
                readback.raw.as_mut_ptr(),
                &mut mute,
            )
        })?;
        readback.muted = mute != 0;
        Ok(readback)
    }
    /// Writes the levels, turns the switch on and reads them back as [`Mixer::get`].
    /// Returns the readback, or its first native error, and the first native
    /// error of the write, which does not stop the readback.
    pub(crate) fn set(&mut self, values: [Levels; 2]) -> (Result<Readback, i32>, Result<(), i32>) {
        let mut readback = Readback::default();
        let mut actual_mute = 0;
        let mut write_error = 0;
        // SAFETY: exclusive live mixer, two-element initialized readback arrays.
        let read = checked(unsafe {
            player_mixer_set(
                self.pointer.as_ptr(),
                values[0],
                values[1],
                readback.level.as_mut_ptr(),
                readback.raw.as_mut_ptr(),
                &mut actual_mute,
                &mut write_error,
            )
        });
        readback.muted = actual_mute != 0;
        (read.map(|()| readback), checked(write_error))
    }
    /// Handles the events queued on the mixer without waiting; returns whether
    /// there were any.
    pub(crate) fn events(&mut self) -> Result<bool, i32> {
        // SAFETY: exclusive live mixer; the shim polls with a zero timeout.
        let code = unsafe { player_mixer_events(self.pointer.as_ptr()) };
        checked(code).map(|()| code > 0)
    }
}
/// What a mixer control holds: per channel the level, in hundredths of a dB on
/// a control with a dB scale and in raw steps otherwise, and the raw steps;
/// `muted` when its switch is off.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Readback {
    pub(crate) level: [i64; 2],
    pub(crate) raw: [i64; 2],
    pub(crate) muted: bool,
}
impl Drop for Mixer {
    fn drop(&mut self) {
        // SAFETY: sole handle; synchronous calls ended before destruction.
        unsafe { player_mixer_close(self.pointer.as_ptr()) }
    }
}
/// What PCM `name` takes in stereo: per sample of [`QUERY_FORMATS`], the
/// mask of the `pcm_rates` (PCM) or `dsd_rates` (DSD bit rates) that open, and
/// its rate range. At most 32 rates per list.
pub(crate) fn query(name: &str, pcm_rates: &[u32], dsd_rates: &[u32]) -> Result<Query, i32> {
    let name = cstring(name)?;
    let pcm_count = u32::try_from(pcm_rates.len()).map_err(|_| -libc::EINVAL)?;
    let dsd_count = u32::try_from(dsd_rates.len()).map_err(|_| -libc::EINVAL)?;
    let mut out = Query {
        hardware: 0,
        card: -1,
        card_name: [0; 128],
        pcm_name: [0; 128],
        rates: [0; QUERY_FORMATS],
        rate_min: [0; QUERY_FORMATS],
        rate_max: [0; QUERY_FORMATS],
    };
    // SAFETY: valid C string and rate slices with their lengths, a writable
    // out struct of the shim's layout; the call keeps no pointer.
    checked(unsafe {
        player_alsa_query(
            name.as_ptr(),
            pcm_rates.as_ptr(),
            pcm_count,
            dsd_rates.as_ptr(),
            dsd_count,
            &mut out,
        )
    })?;
    Ok(out)
}
/// The text of a NUL-terminated buffer the shim filled.
pub(crate) fn text(buffer: &[u8]) -> String {
    CStr::from_bytes_until_nul(buffer)
        .map(|text| text.to_string_lossy().into_owned())
        .unwrap_or_default()
}
/// `(name, description, index)` rows: the playback PCMs, or with `mixer` the
/// playback volume controls of that device. More than 1024 rows fail with `-EOVERFLOW`.
pub(crate) fn list(mixer: Option<&str>) -> Result<Vec<(String, String, u32)>, i32> {
    extern "C" fn emit(
        context: *mut c_void,
        name: *const c_char,
        desc: *const c_char,
        index: u32,
    ) -> i32 {
        // SAFETY: C invokes synchronously with valid NUL strings; context points
        // to the exclusively borrowed Vec for this call only. Never retained.
        let rows = unsafe { &mut *context.cast::<Vec<(String, String, u32)>>() };
        if rows.len() == 1024 {
            return 1;
        }
        let name = unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned();
        let desc = unsafe { CStr::from_ptr(desc) }
            .to_string_lossy()
            .into_owned();
        rows.push((name, desc, index));
        0
    }
    let mixer = mixer.map(cstring).transpose()?;
    let mut rows = Vec::new();
    // SAFETY: callback and context live through this synchronous invocation.
    checked(unsafe {
        player_alsa_list(
            emit,
            (&mut rows as *mut Vec<(String, String, u32)>).cast(),
            mixer.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
        )
    })?;
    Ok(rows)
}

/// Period of the repeats of an ALSA library message: the message goes to the log, its repeats
/// within the period are counted and summed up once it ends or another message comes.
const ALSA_PERIOD_NS: u64 = 10_000_000_000;
/// When the last ALSA message went to the log, on [`crate::stream::now_ns`].
static ALSA_LOGGED: AtomicU64 = AtomicU64::new(0);
/// The FNV-1a hash of the text of the last ALSA message in the log.
static ALSA_TEXT: AtomicU64 = AtomicU64::new(0);
/// The repeats of the last ALSA message counted since it went to the log.
static ALSA_SUPPRESSED: AtomicU64 = AtomicU64::new(0);

extern "C" fn alsa_log(err: i32, message: *const c_char) {
    use crate::events::{Event, Level, Record};
    let level = if err == 0 { Level::Info } else { Level::Debug };
    if message.is_null() || !crate::events::enabled(level) {
        return;
    }
    // SAFETY: the shim passes a NUL-terminated buffer that lives for this call.
    let message = unsafe { CStr::from_ptr(message) }.to_bytes();
    let text = message
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let now = crate::stream::now_ns();
    if text == ALSA_TEXT.load(Ordering::Relaxed)
        && now.saturating_sub(ALSA_LOGGED.load(Ordering::Relaxed)) < ALSA_PERIOD_NS
    {
        ALSA_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    report_suppressed(true);
    ALSA_TEXT.store(text, Ordering::Relaxed);
    ALSA_LOGGED.store(now, Ordering::Relaxed);
    // The shim writes R2's "ALSA function:line" origin into the message.
    let mut record = Record::new(level, "", 0);
    for chunk in message.utf8_chunks() {
        let _ = std::fmt::Write::write_str(&mut record, chunk.valid());
    }
    crate::events::send(Event::Log(record));
}
/// Sums up the repeats of the last ALSA message, once its period has ended or, with `now`, at
/// once. Called by the owner thread at every turn, at the close and before another message: one
/// load while there are none.
pub(crate) fn report_suppressed(now: bool) {
    if ALSA_SUPPRESSED.load(Ordering::Relaxed) == 0
        || !now
            && crate::stream::now_ns().saturating_sub(ALSA_LOGGED.load(Ordering::Relaxed))
                < ALSA_PERIOD_NS
    {
        return;
    }
    let suppressed = ALSA_SUPPRESSED.swap(0, Ordering::Relaxed);
    if suppressed > 0 {
        crate::events::log_info!("{suppressed} more of the last ALSA message");
    }
}

/// Routes the ALSA library messages to the log of the library, once for the process.
pub(crate) fn route_log() {
    static ROUTED: std::sync::Once = std::sync::Once::new();
    // SAFETY: a static callback that reads only its call arguments.
    ROUTED.call_once(|| unsafe { player_alsa_log(Some(alsa_log)) });
}
