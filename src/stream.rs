// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! An open output: the ring the application fills and the audio thread empties, the position
//! and counters the application reads, and the owner thread that holds the device, serves the
//! requests of the application and, for the outputs that write the device themselves, moves
//! the ring to the device.
#![allow(unsafe_code)]

use crate::{
    events::{self, Event},
    format::{
        Access, DOP_MARKERS, DsdFormat, FixedGain, Followed, HardwareLevel, PcmFormat,
        Representation, VolumeError,
    },
};
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering, fence},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// `lux_status` codes of the C interface.
pub mod status {
    pub const OK: i32 = 0;
    pub const INVALID: i32 = -1;
    pub const BUSY: i32 = -2;
    pub const REFUSED: i32 = -3;
    pub const LOST: i32 = -4;
    pub const UNSUPPORTED: i32 = -5;
    pub const NATIVE: i32 = -6;
    pub const TIMEOUT: i32 = -7;
    pub const VOLUME: i32 = -8;
    pub const COMPLETION: i32 = -9;
}

/// Nanoseconds on the monotonic clock of the library, which every position carries.
pub fn now_ns() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    u64::try_from(BASE.get_or_init(Instant::now).elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Why a call failed: its `lux_status` code, the native code of the system when there is one,
/// and the message for the user.
#[derive(Clone, Debug)]
pub struct Failure {
    pub status: i32,
    pub native: i32,
    pub message: String,
}
impl Failure {
    pub fn new(status: i32, native: i32, message: impl Into<String>) -> Self {
        Self {
            status,
            native,
            message: message.into(),
        }
    }
}
impl From<VolumeError> for Failure {
    fn from(error: VolumeError) -> Self {
        Self::new(
            if error == VolumeError::Unavailable {
                status::VOLUME
            } else {
                status::NATIVE
            },
            0,
            format!("hardware volume: {error:?}"),
        )
    }
}

/// The native output a configuration selects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    Alsa,
    CoreAudio,
    Oss,
    Wasapi,
    Asio,
    /// The LuxDroid USB driver: user-space USB Audio Class over usbfs.
    AndroidUsb,
    /// The built-in DAC on the native `AudioTrack`.
    AndroidBuiltInDac,
    /// `AudioTrack` with the bit-perfect mixer attributes of Android 14 and newer.
    AndroidBitPerfect,
    /// A direct `AudioTrack` with offload.
    AndroidDirectOffload,
    /// A direct `AudioTrack` with HW A/V sync.
    AndroidDirectHwAvSync,
    /// A direct OpenSL ES player.
    AndroidDirectOpenSl,
    /// AAudio in exclusive mode.
    AndroidAAudioExclusive,
    /// AAudio in shared mode.
    AndroidAAudioShared,
    /// `AudioTrack` through the mixer.
    AndroidAudioTrack,
    /// OpenSL ES through the mixer.
    AndroidOpenSl,
}
impl Backend {
    /// The backend of `lux_backend` code `code`.
    pub fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::Alsa,
            2 => Self::CoreAudio,
            3 => Self::Oss,
            4 => Self::Wasapi,
            5 => Self::Asio,
            6 => Self::AndroidUsb,
            7 => Self::AndroidBuiltInDac,
            8 => Self::AndroidBitPerfect,
            9 => Self::AndroidDirectOffload,
            10 => Self::AndroidDirectHwAvSync,
            11 => Self::AndroidDirectOpenSl,
            12 => Self::AndroidAAudioExclusive,
            13 => Self::AndroidAAudioShared,
            14 => Self::AndroidAudioTrack,
            15 => Self::AndroidOpenSl,
            _ => return None,
        })
    }
    /// The `lux_backend` code.
    pub fn code(self) -> u32 {
        match self {
            Self::Alsa => 1,
            Self::CoreAudio => 2,
            Self::Oss => 3,
            Self::Wasapi => 4,
            Self::Asio => 5,
            Self::AndroidUsb => 6,
            Self::AndroidBuiltInDac => 7,
            Self::AndroidBitPerfect => 8,
            Self::AndroidDirectOffload => 9,
            Self::AndroidDirectHwAvSync => 10,
            Self::AndroidDirectOpenSl => 11,
            Self::AndroidAAudioExclusive => 12,
            Self::AndroidAAudioShared => 13,
            Self::AndroidAudioTrack => 14,
            Self::AndroidOpenSl => 15,
        }
    }
    /// The name `-l` shows.
    pub fn name(self) -> &'static str {
        match self {
            Self::Alsa => "alsa",
            Self::CoreAudio => "coreaudio",
            Self::Oss => "oss",
            Self::Wasapi => "wasapi",
            Self::Asio => "asio",
            Self::AndroidUsb => "android-usb",
            Self::AndroidBuiltInDac => "android-built-in-dac",
            Self::AndroidBitPerfect => "android-bit-perfect",
            Self::AndroidDirectOffload => "android-direct-offload",
            Self::AndroidDirectHwAvSync => "android-direct-hw-av-sync",
            Self::AndroidDirectOpenSl => "android-direct-opensl",
            Self::AndroidAAudioExclusive => "android-aaudio-exclusive",
            Self::AndroidAAudioShared => "android-aaudio-shared",
            Self::AndroidAudioTrack => "android-audio-track",
            Self::AndroidOpenSl => "android-opensl",
        }
    }
}

/// Who applies the volume: the player on the samples, the device control, or nobody.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VolumeMode {
    #[default]
    Software,
    Hardware,
    Fixed,
}

/// ALSA buffer: a time in ms or a size in frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlsaBuffer {
    Milliseconds(u32),
    Frames(u64),
}
/// ALSA period: a count per buffer or a size in frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlsaPeriod {
    Count(u32),
    Frames(u64),
}
/// ALSA transfer method.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AlsaIo {
    /// Memory-mapped, then read/write.
    #[default]
    Auto,
    Rw,
    Mmap,
}
/// The ALSA control of `-V`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mixer {
    pub name: String,
    pub index: u32,
}

/// What `lux_config` selects: the device and the backend parameters of `-a`, `-D`, `-V`,
/// `-g` and `-p`.
#[derive(Clone, Debug)]
pub struct Config {
    pub backend: Backend,
    /// The full ID of the device, `None` for the system default.
    pub device: Option<String>,
    pub access: Access,
    pub volume: VolumeMode,
    /// `None` tries the PCM formats of the backend in its order.
    pub pcm: Option<PcmFormat>,
    /// The DSD storage of `-D`; `None` without `-D`.
    pub dsd: Option<DsdFormat>,
    /// Real-time priority of the ALSA output thread.
    pub priority: u32,
    pub alsa_buffer: AlsaBuffer,
    pub alsa_period: AlsaPeriod,
    pub alsa_io: AlsaIo,
    /// Opens the device twice before playing.
    pub alsa_double_open: bool,
    /// Opens PCM at 44.1 kHz on a native DSD transition.
    pub alsa_pcm_bridge: bool,
    /// The ALSA control of `-V`; with ASIO, `name` is the WASAPI endpoint of the same DAC.
    pub mixer: Option<Mixer>,
    /// OSS buffer in ms, as four fragments.
    pub oss_buffer_ms: u32,
    /// WASAPI latency on top of one device period, or ASIO latency; `None` for the default.
    pub latency: Option<Duration>,
    /// A USB DAC of Android plays a test file: its hardware volume starts from the lowest
    /// step, and the close puts its playback path back as found.
    pub android_test_file: bool,
}

/// What `lux_open` asks for: the frame rate, the representation (`Pcm(None)` lets the backend
/// try its PCM formats in order) and the ring capacity in frames, zero for the device buffer.
#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub rate: u32,
    pub pcm: bool,
    pub representation: Option<Representation>,
    pub ring_frames: u64,
}

/// The output latency a device reports beyond its buffer: CoreAudio counts it in seconds,
/// ASIO in frames of the ring; the other backends keep the default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Latency {
    /// CoreAudio: seconds, `None` while the device reports no valid one.
    pub seconds: Option<f64>,
    /// ASIO: frames of the ring.
    pub frames: u32,
}

/// What an open applied.
#[derive(Clone, Copy, Debug)]
pub struct Opened {
    pub representation: Representation,
    pub access: Access,
    /// The opened device is the hardware itself, with no plugin or system mixer in between;
    /// false when that is not known.
    pub direct: bool,
    pub physical_rate: Option<u32>,
    /// `lux_set_volume` drives a hardware control.
    pub hardware_volume: bool,
    pub buffer_frames: u64,
    pub period_frames: u64,
    /// The latency the device reported at the open.
    pub latency: Latency,
}

/// The device behind an open output, as its owner thread drives it.
pub trait Sink {
    /// What the open applied.
    fn opened(&self) -> Opened;
    /// Starts moving the ring to the device; called once, before the first turn.
    fn start(&mut self, shared: Arc<Shared>) -> Result<(), Failure>;
    /// One bounded turn of the owner; returns whether it did work. A failure loses the output.
    fn turn(&mut self) -> Result<bool, Failure>;
    /// Wait after a turn that did no work.
    fn idle(&self) -> Duration;
    /// Drops the frames the device has not taken yet: the ring, and the device buffer where
    /// the backend drops it.
    fn flush(&mut self) -> Result<(), Failure>;
    /// Whether what the ring held has left it as a format change needs: the ring is empty
    /// and the device played or read it. The first
    /// call starts the drain, which lasts until the output drains, a flush or the close. A
    /// failure loses the output.
    fn drained(&mut self) -> Result<bool, Failure>;
    /// Sets the hardware volume and returns the level the control holds, when it reads back.
    fn set_volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<Option<HardwareLevel>, VolumeError>;
    /// What the player adopts for the level the control holds now.
    fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError>;
    /// Mutes or unmutes the hardware control of the device, for the backends that drive one.
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    fn set_mute(&mut self, _muted: bool) -> Result<(), Failure> {
        Err(Failure::new(
            status::VOLUME,
            0,
            "the backend has no hardware mute",
        ))
    }
    /// Sets the hardware volume of the device in dB, for the backends that drive a control with
    /// a dB scale.
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    fn set_volume_db(&mut self, _db: f64) -> Result<(), Failure> {
        Err(Failure::new(
            status::VOLUME,
            0,
            "the backend has no hardware volume in dB",
        ))
    }
    /// What the backend verified of the path to the device, as JSON, for the backends that
    /// verify it.
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    fn verify(&mut self) -> Result<String, Failure> {
        Err(Failure::new(
            status::UNSUPPORTED,
            0,
            "the backend verifies nothing",
        ))
    }
}

/// The two indices of the ring, each on its own cache line.
#[repr(C, align(64))]
struct Index(AtomicU64);

/// The state an open output shares between the application, the owner thread and the audio
/// thread.
pub struct Shared {
    /// The identity of the output in its events.
    id: u64,
    data: *mut u8,
    bytes: usize,
    capacity: u64,
    representation: Representation,
    /// Frames the application wrote in total.
    write: Index,
    /// Frames the audio thread took in total.
    read: Index,
    playing: AtomicBool,
    flush_requested: AtomicU64,
    flush_done: AtomicU64,
    sequence: AtomicU64,
    presented: AtomicU64,
    measured: AtomicBool,
    known: AtomicBool,
    delay: AtomicU64,
    time: AtomicU64,
    silence_presented: AtomicU64,
    silence: AtomicU64,
    underruns: AtomicU64,
    /// Times the device ran dry on its own, on the backends that count it.
    device_underruns: AtomicU64,
    lost: AtomicI32,
    /// The failure that lost the output, which every later command answers.
    loss: Mutex<Option<Failure>>,
    /// [`Latency::seconds`] as `f64` bits, [`UNKNOWN_SECONDS`] for `None`.
    latency_seconds: AtomicU64,
    latency_frames: AtomicU32,
}
/// The bits of a latency in seconds the device has not reported: a NaN, outside the valid
/// latencies, which are finite and at least zero.
const UNKNOWN_SECONDS: u64 = u64::MAX;
// SAFETY: `data` is a heap block owned by `Shared` and freed on drop. The application writes
// only the frames between `read + capacity` and `write`, which the audio thread does not read,
// and publishes them with a release store of `write`; the audio thread reads only the frames
// between `read` and `write`, after an acquire load of `write`.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}
impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` as a boxed slice of `bytes` bytes.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.data, self.bytes)) });
    }
}

/// A position the owner or the audio thread publishes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Position {
    /// Device frames presented since the open or the last flush, silence included, except the
    /// one that primes the buffers of an ASIO driver.
    pub presented: Option<u64>,
    /// Read from the device clock rather than estimated from what was queued.
    pub measured: bool,
    /// Device frames between the frame the audio thread takes now and its presentation.
    pub delay: u64,
    /// When the position was taken, on [`now_ns`].
    pub time: u64,
}
/// What `lux_status` reads.
#[derive(Clone, Copy, Debug)]
pub struct Status {
    pub position: Position,
    /// Frames of the library's silence among the presented ones, published with the position.
    pub silence_presented: u64,
    pub silence: u64,
    /// Times the ring ran empty while the player played, and the device ran dry.
    pub underruns: u64,
    /// Those of `underruns` where the device ran dry.
    pub device_underruns: u64,
    pub lost: i32,
    /// The latency the device reports now.
    pub latency: Latency,
}

impl Shared {
    /// A ring of `capacity` frames stored as `representation`.
    pub fn new(representation: Representation, capacity: u64) -> Result<Arc<Self>, Failure> {
        let bytes = capacity
            .checked_mul(u64::from(representation.frame_bytes()))
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| Failure::new(status::INVALID, 0, "ring capacity out of range"))?;
        let data = Box::into_raw(vec![0u8; bytes].into_boxed_slice()).cast::<u8>();
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Ok(Arc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            data,
            bytes,
            capacity,
            representation,
            write: Index(AtomicU64::new(0)),
            read: Index(AtomicU64::new(0)),
            playing: AtomicBool::new(false),
            flush_requested: AtomicU64::new(0),
            flush_done: AtomicU64::new(0),
            sequence: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            measured: AtomicBool::new(false),
            known: AtomicBool::new(false),
            delay: AtomicU64::new(0),
            time: AtomicU64::new(0),
            silence_presented: AtomicU64::new(0),
            silence: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            device_underruns: AtomicU64::new(0),
            lost: AtomicI32::new(status::OK),
            loss: Mutex::new(None),
            latency_seconds: AtomicU64::new(UNKNOWN_SECONDS),
            latency_frames: AtomicU32::new(0),
        }))
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    /// The ring as `lux_ring` hands it out: data, capacity in frames, bytes per frame and the
    /// write and read indices.
    pub fn ring(&self) -> (*mut u8, u64, u32, *const AtomicU64, *const AtomicU64) {
        (
            self.data,
            self.capacity,
            self.representation.frame_bytes(),
            &self.write.0,
            &self.read.0,
        )
    }
    /// Writes `bytes`, whole frames there is room for, as the application does.
    #[cfg(test)]
    pub(crate) fn write(&self, bytes: &[u8]) {
        let (data, capacity, frame, write, _) = self.ring();
        // SAFETY: frames the reader has not been given, within the ring.
        unsafe {
            let start = (*write).load(Ordering::Relaxed);
            for (i, byte) in bytes.iter().enumerate() {
                let index = ((start * u64::from(frame) + i as u64) % (capacity * u64::from(frame)))
                    as usize;
                *data.add(index) = *byte;
            }
            (*write).store(
                start + bytes.len() as u64 / u64::from(frame),
                Ordering::Release,
            );
        }
    }
    /// Frames the ring holds now.
    pub fn queued(&self) -> u64 {
        self.write
            .0
            .load(Ordering::Acquire)
            .saturating_sub(self.read.0.load(Ordering::Acquire))
            .min(self.capacity)
    }
    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
    }
    /// Publishes the latency the device reports now.
    pub fn set_latency(&self, latency: Latency) {
        self.latency_seconds.store(
            latency.seconds.map_or(UNKNOWN_SECONDS, f64::to_bits),
            Ordering::Release,
        );
        self.latency_frames.store(latency.frames, Ordering::Release);
    }
    /// Publishes `position` with the frames of silence presented by then; one writer at a
    /// time, the [`Reader`].
    fn publish(&self, position: Position, silence_presented: u64) {
        let sequence = self.sequence.load(Ordering::Relaxed);
        self.sequence
            .store(sequence.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.known
            .store(position.presented.is_some(), Ordering::Relaxed);
        self.presented
            .store(position.presented.unwrap_or(0), Ordering::Relaxed);
        self.measured.store(position.measured, Ordering::Relaxed);
        self.delay.store(position.delay, Ordering::Relaxed);
        self.time.store(position.time, Ordering::Relaxed);
        self.silence_presented
            .store(silence_presented, Ordering::Relaxed);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::Release);
    }
    /// The latest position and the counters.
    pub fn status(&self) -> Status {
        let (position, silence_presented) = loop {
            let before = self.sequence.load(Ordering::Acquire);
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let position = Position {
                presented: self
                    .known
                    .load(Ordering::Relaxed)
                    .then(|| self.presented.load(Ordering::Relaxed)),
                measured: self.measured.load(Ordering::Relaxed),
                delay: self.delay.load(Ordering::Relaxed),
                time: self.time.load(Ordering::Relaxed),
            };
            let silence_presented = self.silence_presented.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.sequence.load(Ordering::Relaxed) == before {
                break (position, silence_presented);
            }
        };
        let device_underruns = self.device_underruns.load(Ordering::Acquire);
        Status {
            position,
            silence_presented,
            silence: self.silence.load(Ordering::Acquire),
            underruns: self.underruns.load(Ordering::Acquire) + device_underruns,
            device_underruns,
            lost: self.lost.load(Ordering::Acquire),
            latency: Latency {
                seconds: match self.latency_seconds.load(Ordering::Acquire) {
                    UNKNOWN_SECONDS => None,
                    bits => Some(f64::from_bits(bits)),
                },
                frames: self.latency_frames.load(Ordering::Acquire),
            },
        }
    }
    /// The device ran dry `count` times since the open. A lower count, as from a device that no
    /// longer reports it, leaves the highest one.
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    pub(crate) fn device_ran_dry(&self, count: u64) {
        self.device_underruns.fetch_max(count, Ordering::AcqRel);
    }
    /// The failure that lost the output, once it is lost.
    pub fn loss(&self) -> Option<Failure> {
        self.loss.lock().map_or(None, |loss| loss.clone())
    }
    /// Asks the audio thread to drop the ring; returns the request to wait for.
    pub fn request_flush(&self) -> u64 {
        self.flush_requested.fetch_add(1, Ordering::AcqRel) + 1
    }
    /// Whether the audio thread served flush request `request`.
    pub fn flushed(&self, request: u64) -> bool {
        self.flush_done.load(Ordering::Acquire) >= request
    }
}

/// Runs of silence the [`Reader`] keeps until the device presents them.
const SILENCE_RUNS: usize = 64;

/// The audio thread's side of the ring: it takes the frames the application wrote and writes
/// silence when there are none, continuing the DoP markers and counting the underruns. It
/// publishes the positions, counting the silence among the presented frames.
pub struct Reader {
    shared: Arc<Shared>,
    /// The DoP marker of the next frame of silence.
    marker: u8,
    /// The last frames handed out were silence.
    silent: bool,
    /// Frames handed to the device since the open or the last flush, silence included.
    handed: u64,
    /// The runs of silence not yet presented, as (first frame, frames), oldest first from
    /// `first_run`.
    runs: [(u64, u64); SILENCE_RUNS],
    first_run: usize,
    run_count: usize,
    /// Frames of the runs already presented and dropped from `runs`.
    presented_runs: u64,
}
impl Reader {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            marker: DOP_MARKERS[0],
            silent: true,
            handed: 0,
            runs: [(0, 0); SILENCE_RUNS],
            first_run: 0,
            run_count: 0,
            presented_runs: 0,
        }
    }
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }
    /// Frames the ring holds now.
    pub fn available(&self) -> u64 {
        self.shared.queued()
    }
    /// The next frames to read, up to `max_frames`, as their byte offset in the ring and their
    /// length in bytes: one contiguous span, which stops at the end of the ring.
    pub fn readable(&self, max_frames: u64) -> Option<(usize, usize)> {
        let shared = &*self.shared;
        let frame = u64::from(shared.representation.frame_bytes());
        let read = shared.read.0.load(Ordering::Relaxed);
        let write = shared.write.0.load(Ordering::Acquire);
        let first = read % shared.capacity;
        let frames = write
            .saturating_sub(read)
            .min(shared.capacity - first)
            .min(max_frames);
        (frames > 0).then(|| ((first * frame) as usize, (frames * frame) as usize))
    }
    /// Hands the next `frames` frames to the device, frames [`Reader::readable`] offered: the
    /// application may write over them from here.
    pub fn consume(&mut self, frames: u64) {
        if frames == 0 {
            return;
        }
        let shared = &*self.shared;
        let read = shared.read.0.load(Ordering::Relaxed);
        if let Representation::Dsd(format) = shared.representation
            && let Some(offset) = format.marker_offset()
        {
            let frame = u64::from(shared.representation.frame_bytes());
            let at = ((read + frames - 1) % shared.capacity * frame) as usize + offset;
            // SAFETY: a byte of the last frame consumed, which lies between `read` and `write`
            // and which the application does not write until `read` moves past it.
            let last = unsafe { *shared.data.add(at) };
            self.marker = if last == DOP_MARKERS[0] {
                DOP_MARKERS[1]
            } else {
                DOP_MARKERS[0]
            };
        }
        shared.read.0.store(read + frames, Ordering::Release);
        self.silent = false;
        self.handed += frames;
    }
    /// Copies up to `bytes.len()` bytes of whole frames from the ring into `bytes` and returns
    /// the frames copied.
    pub fn read(&mut self, bytes: &mut [u8]) -> u64 {
        let frame = self.shared.representation.frame_bytes() as usize;
        let mut copied = 0;
        while let Some((offset, length)) = self.readable(((bytes.len() - copied) / frame) as u64) {
            // SAFETY: the span lies within the ring and between `read` and `write`, which the
            // application does not write until `read` moves past it; `bytes` holds `length`
            // more bytes from `copied`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.shared.data.add(offset),
                    bytes.as_mut_ptr().add(copied),
                    length,
                );
            }
            self.consume((length / frame) as u64);
            copied += length;
        }
        (copied / frame) as u64
    }
    /// Writes silence over all of `bytes`, whole frames, and returns the frames written. Silence
    /// after content while the player plays is an underrun.
    pub fn silence(&mut self, bytes: &mut [u8]) -> u64 {
        let shared = &*self.shared;
        let frames = bytes.len() as u64 / u64::from(shared.representation.frame_bytes());
        self.marker = shared.representation.silence(bytes, self.marker);
        if !self.silent && shared.playing.load(Ordering::Acquire) {
            shared.underruns.fetch_add(1, Ordering::AcqRel);
        }
        self.silent = true;
        shared.silence.fetch_add(frames, Ordering::AcqRel);
        if frames > 0 {
            let last = (self.first_run + self.run_count + SILENCE_RUNS - 1) % SILENCE_RUNS;
            if self.run_count > 0 && self.runs[last].0 + self.runs[last].1 == self.handed {
                self.runs[last].1 += frames;
            } else {
                if self.run_count == SILENCE_RUNS {
                    // More runs than the device holds: the oldest counts as presented.
                    self.presented_runs += self.runs[self.first_run].1;
                    self.first_run = (self.first_run + 1) % SILENCE_RUNS;
                    self.run_count -= 1;
                }
                self.runs[(self.first_run + self.run_count) % SILENCE_RUNS] = (self.handed, frames);
                self.run_count += 1;
            }
            self.handed += frames;
        }
        frames
    }
    /// The frame the next silence starts from in a silence whose DoP markers start with the
    /// first one: 0 or 1.
    pub fn silence_phase(&self) -> usize {
        usize::from(self.marker != DOP_MARKERS[0])
    }
    /// Publishes `position`, with the frames of silence among those it presented.
    pub fn publish(&mut self, position: Position) {
        let silence = match position.presented {
            Some(presented) => {
                while self.run_count > 0 {
                    let (start, frames) = self.runs[self.first_run];
                    if start + frames > presented {
                        break;
                    }
                    self.presented_runs += frames;
                    self.first_run = (self.first_run + 1) % SILENCE_RUNS;
                    self.run_count -= 1;
                }
                self.presented_runs
                    + (0..self.run_count)
                        .map(|index| {
                            let (start, frames) =
                                self.runs[(self.first_run + index) % SILENCE_RUNS];
                            presented.saturating_sub(start).min(frames)
                        })
                        .sum::<u64>()
            }
            None => self.presented_runs,
        };
        self.shared.publish(position, silence);
    }
    /// Counts the frames handed to the device from zero again, as a device that dropped what it
    /// queued does.
    pub fn restart(&mut self) {
        self.handed = 0;
        self.first_run = 0;
        self.run_count = 0;
        self.presented_runs = 0;
    }
    /// Drops what the ring holds and starts the counters again.
    pub fn flush(&mut self) {
        let shared = &*self.shared;
        shared
            .read
            .0
            .store(shared.write.0.load(Ordering::Acquire), Ordering::Release);
        shared.silence.store(0, Ordering::Release);
        self.marker = DOP_MARKERS[0];
        self.silent = true;
        self.restart();
    }
    /// Serves a flush the application asked of a callback output; returns whether it did.
    pub fn serve_flush(&mut self) -> bool {
        let requested = self.shared.flush_requested.load(Ordering::Acquire);
        if self.shared.flush_done.load(Ordering::Acquire) >= requested {
            return false;
        }
        self.flush();
        self.shared.flush_done.store(requested, Ordering::Release);
        true
    }
}

/// What the application asks of the owner thread.
pub enum Command {
    Flush,
    Drained,
    SetVolume(FixedGain, FixedGain),
    ReadVolume,
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    SetMute(bool),
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    SetVolumeDb(f64),
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    Verify,
    Close,
}
/// The owner's answer.
pub enum Reply {
    Done(Result<(), Failure>),
    Drained(Result<bool, Failure>),
    Level(Result<Option<HardwareLevel>, Failure>),
    Followed(Result<Option<Followed>, Failure>),
    #[cfg(any(
        target_os = "android",
        all(test, any(target_os = "linux", target_os = "macos"))
    ))]
    Text(Result<String, Failure>),
}

/// An open output as the application holds it.
pub struct Output {
    shared: Arc<Shared>,
    opened: Opened,
    commands: Sender<(Command, SyncSender<Reply>)>,
    owner: Option<JoinHandle<()>>,
}
impl Output {
    /// Opens the device as `request` asks on a new owner thread, which runs `open` and then
    /// drives the device until [`Output::close`].
    pub fn open(
        request: Request,
        open: impl FnOnce() -> Result<Box<dyn Sink>, Failure> + Send + 'static,
    ) -> Result<Self, Failure> {
        let (opened_tx, opened_rx) =
            mpsc::sync_channel::<Result<(Arc<Shared>, Opened), Failure>>(1);
        let (commands, receiver) = mpsc::channel();
        let owner = std::thread::Builder::new()
            .name("luxoutput".into())
            .spawn(move || {
                let started = open().and_then(|mut sink| {
                    let opened = sink.opened();
                    let capacity = if request.ring_frames == 0 {
                        opened.buffer_frames
                    } else {
                        request.ring_frames
                    };
                    let shared = Shared::new(opened.representation, capacity)?;
                    shared.set_latency(opened.latency);
                    sink.start(shared.clone())?;
                    Ok((sink, shared, opened))
                });
                match started {
                    Ok((sink, shared, opened)) => {
                        let _ = opened_tx.send(Ok((shared.clone(), opened)));
                        // A panic of the device loses the output, which then answers until
                        // the close.
                        let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            serve(Some(sink), &shared, &receiver)
                        }));
                        if served.is_err() {
                            if shared.lost.load(Ordering::Acquire) == status::OK {
                                announce_lost(
                                    &shared,
                                    &Failure::new(status::NATIVE, 0, "the output thread panicked"),
                                );
                            }
                            serve(None, &shared, &receiver);
                        }
                    }
                    Err(failure) => {
                        let _ = opened_tx.send(Err(failure));
                    }
                }
            })
            .map_err(|e| Failure::new(status::NATIVE, 0, format!("output thread: {e}")))?;
        match opened_rx.recv() {
            Ok(Ok((shared, opened))) => Ok(Self {
                shared,
                opened,
                commands,
                owner: Some(owner),
            }),
            Ok(Err(failure)) => {
                let _ = owner.join();
                Err(failure)
            }
            Err(_) => {
                let _ = owner.join();
                Err(Failure::new(status::NATIVE, 0, "the output thread failed"))
            }
        }
    }
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }
    pub fn opened(&self) -> Opened {
        self.opened
    }
    /// Sends `command` to the owner and waits for its reply.
    pub fn ask(&self, command: Command) -> Reply {
        let (reply, answer) = mpsc::sync_channel(1);
        if self.commands.send((command, reply)).is_ok() {
            if let Some(owner) = &self.owner {
                owner.thread().unpark();
            }
            if let Ok(reply) = answer.recv() {
                return reply;
            }
        }
        Reply::Done(Err(Failure::new(
            status::LOST,
            0,
            "the output thread has ended",
        )))
    }
    /// Closes the device and ends the owner thread.
    pub fn close(mut self) {
        let _ = self.ask(Command::Close);
        if let Some(owner) = self.owner.take() {
            let _ = owner.join();
        }
    }
}

/// Marks the output of `shared` lost by `failure` and sends the event that says why.
fn announce_lost(shared: &Shared, failure: &Failure) {
    crate::events::log_info!("output lost: {}", failure.message);
    if let Ok(mut loss) = shared.loss.lock() {
        *loss = Some(failure.clone());
    }
    shared.lost.store(failure.status, Ordering::Release);
    events::send(Event::Lost {
        output: shared.id,
        status: failure.status,
        message: failure.message.clone(),
    });
}

/// The owner loop: serves the commands and runs the turns of `sink` until [`Command::Close`].
/// A failed turn loses the output: an event says why, the device closes, and every later
/// command answers that the output is lost, as it does without a sink.
fn serve(
    mut sink: Option<Box<dyn Sink>>,
    shared: &Arc<Shared>,
    commands: &Receiver<(Command, SyncSender<Reply>)>,
) {
    let lost = |sink: &mut Option<Box<dyn Sink>>, failure: Failure| -> Failure {
        // The close can take long on a device that is gone: the application knows before it.
        if let Some(sink) = sink.take() {
            announce_lost(shared, &failure);
            drop(sink);
        }
        failure
    };
    let gone = || {
        shared
            .loss()
            .unwrap_or_else(|| Failure::new(status::LOST, 0, "the output is lost"))
    };
    loop {
        while let Ok((command, reply)) = commands.try_recv() {
            let answer = match command {
                Command::Close => {
                    drop(sink.take());
                    let _ = reply.send(Reply::Done(Ok(())));
                    return;
                }
                Command::Flush => Reply::Done(match sink.as_mut().map(|s| s.flush()) {
                    Some(Ok(())) => Ok(()),
                    Some(Err(failure)) => Err(lost(&mut sink, failure)),
                    None => Err(gone()),
                }),
                Command::Drained => Reply::Drained(match sink.as_mut().map(|s| s.drained()) {
                    Some(Ok(drained)) => Ok(drained),
                    Some(Err(failure)) => Err(lost(&mut sink, failure)),
                    None => Err(gone()),
                }),
                Command::SetVolume(left, right) => Reply::Level(match sink.as_mut() {
                    Some(s) => s.set_volume(left, right).map_err(Failure::from),
                    None => Err(gone()),
                }),
                Command::ReadVolume => Reply::Followed(match sink.as_mut() {
                    Some(s) => s.read_volume().map_err(Failure::from),
                    None => Err(gone()),
                }),
                #[cfg(any(
                    target_os = "android",
                    all(test, any(target_os = "linux", target_os = "macos"))
                ))]
                Command::SetMute(muted) => Reply::Done(match sink.as_mut() {
                    Some(s) => s.set_mute(muted),
                    None => Err(gone()),
                }),
                #[cfg(any(
                    target_os = "android",
                    all(test, any(target_os = "linux", target_os = "macos"))
                ))]
                Command::SetVolumeDb(db) => Reply::Done(match sink.as_mut() {
                    Some(s) => s.set_volume_db(db),
                    None => Err(gone()),
                }),
                #[cfg(any(
                    target_os = "android",
                    all(test, any(target_os = "linux", target_os = "macos"))
                ))]
                Command::Verify => Reply::Text(match sink.as_mut() {
                    Some(s) => s.verify(),
                    None => Err(gone()),
                }),
            };
            let _ = reply.send(answer);
        }
        let worked = match sink.as_mut().map(|s| s.turn()) {
            Some(Ok(worked)) => worked,
            Some(Err(failure)) => {
                lost(&mut sink, failure);
                true
            }
            None => false,
        };
        if !worked {
            std::thread::park_timeout(
                sink.as_ref()
                    .map_or(Duration::from_millis(10), |s| s.idle()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Failure, FixedGain, Followed, HardwareLevel, Opened, Output, Position, Reader, Request,
        Shared, Sink, VolumeError, status,
    };
    use crate::format::{Access, DsdFormat, PcmFormat, Representation};
    use std::{
        sync::{Arc, mpsc},
        time::Duration,
    };

    /// A device whose turn fails and whose close lasts until the application knows the loss.
    struct Unplugged {
        known: mpsc::Receiver<()>,
        closed: mpsc::Sender<bool>,
    }
    impl Sink for Unplugged {
        fn opened(&self) -> Opened {
            Opened {
                representation: Representation::Pcm(PcmFormat::S32Le),
                access: Access::Shared,
                direct: false,
                physical_rate: None,
                hardware_volume: false,
                buffer_frames: 16,
                period_frames: 4,
                latency: Default::default(),
            }
        }
        fn start(&mut self, _shared: Arc<Shared>) -> Result<(), Failure> {
            Ok(())
        }
        fn turn(&mut self) -> Result<bool, Failure> {
            Err(Failure::new(status::LOST, 0, "unplugged"))
        }
        fn idle(&self) -> Duration {
            Duration::ZERO
        }
        fn flush(&mut self) -> Result<(), Failure> {
            Ok(())
        }
        fn drained(&mut self) -> Result<bool, Failure> {
            Ok(true)
        }
        fn set_volume(
            &mut self,
            _left: FixedGain,
            _right: FixedGain,
        ) -> Result<Option<HardwareLevel>, VolumeError> {
            Err(VolumeError::Unavailable)
        }
        fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
            Err(VolumeError::Unavailable)
        }
    }
    impl Drop for Unplugged {
        fn drop(&mut self) {
            let known = self.known.recv_timeout(Duration::from_secs(1)).is_ok();
            let _ = self.closed.send(known);
        }
    }

    #[test]
    fn the_application_knows_a_lost_output_before_the_device_closes() {
        let (tell, known) = mpsc::channel();
        let (closed, close) = mpsc::channel();
        let request = Request {
            rate: 48_000,
            pcm: true,
            representation: None,
            ring_frames: 0,
        };
        let output = Output::open(request, move || Ok(Box::new(Unplugged { known, closed })));
        let output = output.unwrap();
        while output.shared().loss().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        tell.send(()).unwrap();
        assert!(close.recv().unwrap(), "the loss came after the close");
        output.close();
    }

    #[test]
    fn frames_wrap_around_the_ring_in_order() {
        let shared = Shared::new(Representation::Pcm(PcmFormat::S16Le), 4).unwrap();
        let mut reader = Reader::new(shared.clone());
        shared.write(&[1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3]);
        let mut out = [0u8; 8];
        assert_eq!(reader.read(&mut out), 2);
        shared.write(&[4, 4, 4, 4, 5, 5, 5, 5]);
        let mut out = [0u8; 16];
        assert_eq!(reader.read(&mut out), 3);
        assert_eq!(&out[..12], &[3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5]);
        assert_eq!(reader.available(), 0);
    }

    #[test]
    fn the_silence_presented_counts_the_runs_the_position_has_passed() {
        let shared = Shared::new(Representation::Pcm(PcmFormat::S32Le), 16).unwrap();
        let mut reader = Reader::new(shared.clone());
        let mut out = [0u8; 32];
        let at = |presented| Position {
            presented: Some(presented),
            ..Position::default()
        };
        // Handed out: 4 of silence, 2 of content, 2 + 2 of silence in one run, 2 of content.
        reader.silence(&mut out);
        shared.write(&[1; 16]);
        reader.read(&mut out[..16]);
        reader.silence(&mut out[..16]);
        reader.silence(&mut out[..16]);
        reader.read(&mut out[..16]);
        for (presented, silence) in [(0, 0), (3, 3), (6, 4), (7, 5), (10, 8), (12, 8)] {
            reader.publish(at(presented));
            assert_eq!(shared.status().silence_presented, silence, "at {presented}");
        }
        assert_eq!(shared.status().silence, 8);
        // An unknown position keeps the runs already passed; a restart counts again from zero.
        reader.publish(Position::default());
        assert_eq!(shared.status().silence_presented, 8);
        reader.restart();
        reader.silence(&mut out[..8]);
        reader.publish(at(1));
        assert_eq!(shared.status().silence_presented, 1);
    }

    #[test]
    fn silence_after_content_while_playing_is_an_underrun() {
        let shared = Shared::new(Representation::Pcm(PcmFormat::S32Le), 8).unwrap();
        let mut reader = Reader::new(shared.clone());
        let mut out = [0u8; 16];
        reader.silence(&mut out);
        shared.set_playing(true);
        reader.silence(&mut out);
        shared.write(&[7; 8]);
        reader.read(&mut out[..8]);
        reader.silence(&mut out);
        reader.silence(&mut out);
        let status = shared.status();
        assert_eq!(status.underruns, 1);
        assert_eq!(status.silence, 8);
    }

    #[test]
    fn dop_silence_continues_from_the_last_frame_read() {
        let shared = Shared::new(Representation::Dsd(DsdFormat::DopS32LeftLe), 8).unwrap();
        let mut reader = Reader::new(shared.clone());
        shared.write(&[0, 1, 2, 0x05, 0, 1, 2, 0x05]);
        let mut out = [0u8; 8];
        reader.read(&mut out);
        let mut silence = [0u8; 8];
        reader.silence(&mut silence);
        assert_eq!(silence[3], 0xfa);
    }

    #[test]
    fn a_flush_served_by_the_reader_empties_the_ring() {
        let shared = Shared::new(Representation::Pcm(PcmFormat::S16Le), 4).unwrap();
        let mut reader = Reader::new(shared.clone());
        shared.write(&[1; 8]);
        let request = shared.request_flush();
        assert!(!shared.flushed(request));
        assert!(reader.serve_flush());
        assert!(shared.flushed(request) && reader.available() == 0);
        assert!(!reader.serve_flush());
    }
}
