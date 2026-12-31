// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! An open ASIO driver: the state of its buffer callback, which empties the ring into the
//! driver buffers and turns the ASIO time info into positions, and the sink its owner
//! thread drives.
use super::{
    Error,
    device::{Binding, Config, OpenedOutput},
    sys,
};
use crate::{
    format::{
        Access, BitstreamMode, FixedGain, Followed, HardwareLevel, Representation, VolumeError,
    },
    output::wasapi::{self, EndpointVolume, Signal},
    stream::{Failure, Latency, Opened, Position, Reader, Request, Shared, Sink, now_ns, status},
};
use std::{
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Callbacks after a start or a resync whose time the SDK says to ignore: the
/// driver may take more data before the streaming is steady.
const SETTLING_CALLBACKS: u32 = 2;
/// Longest wait between owner turns.
const OWNER_POLL: Duration = Duration::from_millis(10);
/// How long a flush waits for the buffer callback to drop the ring.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
/// A completion the callback cannot place: the driver gave no position.
const UNKNOWN: u64 = u64::MAX;
/// Driver buffers the ring holds: the application refills it a driver buffer at a time,
/// with three more queued for the callback meanwhile.
const RING_BUFFERS: u64 = 4;

/// What the callback tells the owner about the frames it took from the ring.
pub(super) struct Progress {
    /// Driver position, in ring frames, by which the frames taken have played; [`UNKNOWN`]
    /// when the driver gave no position.
    completion: AtomicU64,
    /// The latest valid driver position, in ring frames.
    position: AtomicU64,
}

/// Everything the callback touches. The driver borrows it from its open to its release.
pub(super) struct CallbackState {
    pub(super) opened: Option<OpenedOutput>,
    pub(super) reader: Option<Reader>,
    progress: Arc<Progress>,
    /// One buffer of interleaved frames, split into the two channel buffers.
    scratch: Vec<u8>,
    /// Ring frames handed to the driver since the start or the last flush.
    accepted: u64,
    anchor: Option<(u64, u64)>,
    priming: Option<(u64, u64)>,
    settling: u32,
    last_time: Option<u64>,
}
impl CallbackState {
    pub(super) fn new(progress: Arc<Progress>) -> Self {
        Self {
            opened: None,
            reader: None,
            progress,
            scratch: Vec::new(),
            accepted: 0,
            anchor: None,
            priming: None,
            settling: SETTLING_CALLBACKS,
            last_time: None,
        }
    }
    /// Takes what the driver opened, before any callback.
    pub(super) fn opened(&mut self, opened: OpenedOutput) {
        self.scratch =
            vec![0; opened.buffer_frames as usize * opened.representation.frame_bytes() as usize];
        self.opened = Some(opened);
    }
    pub(super) fn render(
        &mut self,
        left: &mut [u8],
        right: &mut [u8],
        time: sys::Time,
    ) -> Result<(), Error> {
        let o = self.opened.ok_or(Error::InvalidInput)?;
        let reader = self.reader.as_mut().ok_or(Error::InvalidInput)?;
        let width = o.representation.sample_bytes() as usize;
        let bytes = &mut self.scratch[..];
        if time.priming != 0 {
            if time.flags & sys::POSITION_VALID == sys::POSITION_VALID {
                self.priming = Some((time.sample_position, time.system_ns));
            }
            reader.silence(bytes);
        } else {
            if time.resync != 0 {
                // The driver's timestamps are no longer valid: the position anchors again.
                self.anchor = None;
                self.priming = None;
                self.settling = SETTLING_CALLBACKS;
            }
            if reader.serve_flush() {
                self.accepted = 0;
                self.anchor = None;
            }
            if self.accepted == 0 {
                // Presented frames count from here: the silence that primed the buffers is
                // outside them.
                reader.restart();
            }
            let tick = sys::tick_ms();
            let now = now_ns();
            // Positions count driver samples, DSD bits for native DSD; the latency
            // counts bytes for native DSD. A ring frame of native DSD is 32 bits.
            let (divisor, latency) = if o.binding.native_dsd() {
                (32, u64::from(time.output_latency / 4))
            } else {
                (1, u64::from(time.output_latency))
            };
            // ASIO system time on Windows comes from timeGetTime, in milliseconds
            // that wrap at 32 bits.
            let age = tick.wrapping_sub((time.system_ns / 1_000_000) as u32);
            let position = (time.flags & sys::POSITION_VALID == sys::POSITION_VALID
                && self.priming.is_none_or(|(p, _)| time.sample_position > p))
            .then_some(time.sample_position / divisor);
            // The presentation anchors only once the streaming is steady.
            if self.settling == 0
                && let Some(p) = position
                && self.anchor.is_none()
            {
                self.anchor = Some((p, self.accepted));
            }
            self.settling = self.settling.saturating_sub(1);
            // Place the timeGetTime stamp on the library clock, relative to the later
            // clock sample. A repeated stamp gives no presentation.
            let stamp = now
                .checked_sub(u64::from(age) * 1_000_000)
                .filter(|at| self.last_time.is_none_or(|last| *at > last));
            let presented = position
                .zip(self.anchor)
                .and_then(|(p, (a, accepted))| p.checked_sub(a)?.checked_add(accepted))
                .and_then(|n| n.checked_sub(latency))
                .filter(|n| *n <= self.accepted && stamp.is_some());
            let time = presented.and(stamp).unwrap_or(now);
            self.last_time = Some(time);
            reader.publish(Position {
                presented,
                measured: false,
                delay: presented.map_or(latency, |n| self.accepted - n),
                time,
            });
            if let Some(p) = position {
                self.progress.position.store(p, Ordering::Release);
            }
            // With a position, the end of the frames taken moves to where this buffer
            // plays. Without one, the end becomes unknown.
            if reader.available() > 0 {
                let frontier = position
                    .and_then(|p| p.checked_add(u64::from(o.buffer_frames)))
                    .and_then(|n| n.checked_add(latency));
                let previous = self.progress.completion.load(Ordering::Acquire);
                self.progress.completion.store(
                    match frontier {
                        Some(end) if previous != UNKNOWN => previous.max(end),
                        Some(end) => end,
                        None => UNKNOWN,
                    },
                    Ordering::Release,
                );
            }
            let frame = o.representation.frame_bytes() as usize;
            let taken = usize::try_from(reader.read(bytes)).map_err(|_| Error::InvalidInput)?;
            if taken * frame < bytes.len() {
                reader.silence(&mut bytes[taken * frame..]);
            }
            self.accepted += u64::from(o.buffer_frames);
        }
        for ((frame, l), r) in bytes
            .chunks_exact(width * 2)
            .zip(left.chunks_exact_mut(width))
            .zip(right.chunks_exact_mut(width))
        {
            l.copy_from_slice(&frame[..width]);
            r.copy_from_slice(&frame[width..]);
        }
        Ok(())
    }
}

/// An open driver as its owner thread drives it.
pub(super) struct Asio {
    // The endpoint volume is declared before the driver context, which holds the
    // apartment: its COM interface is released while the apartment is still entered.
    volume: Option<EndpointVolume>,
    native: sys::Native,
    opened: OpenedOutput,
    access: Access,
    progress: Arc<Progress>,
    shared: Option<Arc<Shared>>,
}
impl Asio {
    pub(super) fn open(config: &crate::stream::Config, request: Request) -> Result<Self, Failure> {
        let access = config.access;
        let config = Config::new(config)?;
        let binding = match request.representation {
            Some(Representation::Dsd(format)) => Binding::Dsd {
                mode: if format.mode() == BitstreamMode::Dop {
                    BitstreamMode::Dop
                } else {
                    BitstreamMode::Native32
                },
                rate: request.rate,
            },
            _ => Binding::Pcm(request.rate),
        };
        // Held here as well: on a failed open the volume endpoint, declared later, is
        // released while the apartment is still entered.
        let apartment = Rc::new(sys::Apartment::new()?);
        // A volume endpoint that vanished or no longer qualifies fails the open.
        let volume = config
            .volume_endpoint
            .as_deref()
            .map(|selector| {
                let id = wasapi::resolve_volume_endpoint(selector)?;
                EndpointVolume::open(&wasapi::Target::Id(id))
            })
            .transpose()
            .map_err(Error::from)?;
        let progress = Arc::new(Progress {
            completion: AtomicU64::new(0),
            position: AtomicU64::new(0),
        });
        let (native, opened) = sys::Native::open(
            apartment.clone(),
            Signal::new().map_err(Error::from)?,
            &config,
            binding,
            progress.clone(),
        );
        let opened = opened?;
        if let Some(Representation::Pcm(format)) = request.representation
            && opened.representation != Representation::Pcm(format)
        {
            return Err(Failure::new(
                status::REFUSED,
                0,
                format!(
                    "ASIO: the driver takes {:?}, not {format:?}",
                    opened.representation
                ),
            ));
        }
        Ok(Self {
            volume,
            native,
            opened,
            access,
            progress,
            shared: None,
        })
    }
    /// Checks the driver for faults and publishes the output latency it reports when it
    /// changes.
    fn poll(&mut self) -> Result<(), Failure> {
        let unit = if self.opened.binding.native_dsd() {
            4
        } else {
            1
        };
        let latency = self.native.poll()? / unit;
        if latency != self.opened.output_latency_frames {
            self.opened.output_latency_frames = latency;
            if let Some(shared) = &self.shared {
                shared.set_latency(Latency {
                    seconds: None,
                    frames: latency,
                });
            }
        }
        Ok(())
    }
}
impl Sink for Asio {
    fn opened(&self) -> Opened {
        let period = u64::from(self.opened.buffer_frames);
        Opened {
            representation: self.opened.representation,
            access: self.access,
            direct: false,
            physical_rate: None,
            hardware_volume: self.volume.is_some(),
            buffer_frames: RING_BUFFERS * period,
            period_frames: period,
            latency: Latency {
                seconds: None,
                frames: self.opened.output_latency_frames,
            },
        }
    }
    fn start(&mut self, shared: Arc<Shared>) -> Result<(), Failure> {
        self.native.install(Reader::new(shared.clone()));
        self.shared = Some(shared);
        self.native.start()?;
        Ok(())
    }
    fn turn(&mut self) -> Result<bool, Failure> {
        self.poll()?;
        // The driver may post messages to the window of the apartment.
        self.native.wait(OWNER_POLL);
        Ok(false)
    }
    fn idle(&self) -> Duration {
        // The turn itself waits.
        Duration::ZERO
    }
    fn flush(&mut self) -> Result<(), Failure> {
        let Some(shared) = self.shared.clone() else {
            return Ok(());
        };
        let request = shared.request_flush();
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        while !shared.flushed(request) {
            self.poll()?;
            if Instant::now() >= deadline {
                return Err(Failure::new(
                    status::TIMEOUT,
                    0,
                    "ASIO: the buffer callback did not run",
                ));
            }
            self.native.wait(Duration::from_millis(1));
        }
        Ok(())
    }
    fn drained(&mut self) -> Result<bool, Failure> {
        self.poll()?;
        if self.shared.as_ref().is_some_and(|s| s.queued() > 0) {
            return Ok(false);
        }
        match self.progress.completion.load(Ordering::Acquire) {
            UNKNOWN => Err(Error::CompletionUnavailable.into()),
            completion => Ok(self.progress.position.load(Ordering::Acquire) >= completion),
        }
    }
    fn set_volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<Option<HardwareLevel>, VolumeError> {
        self.volume
            .as_ref()
            .ok_or(VolumeError::Unavailable)?
            .apply(left, right)
    }
    fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
        Err(VolumeError::Unavailable)
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::{CallbackState, Progress, UNKNOWN};
    use crate::{
        format::{BitstreamMode, DsdFormat, PcmFormat, Representation},
        output::asio::{
            device::{Binding, OpenedOutput},
            sys::{POSITION_VALID, Time},
        },
        stream::{Reader, Shared},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    fn state(binding: Binding, representation: Representation) -> (CallbackState, Arc<Shared>) {
        let shared = Shared::new(representation, 64).unwrap();
        let mut state = CallbackState::new(Arc::new(Progress {
            completion: AtomicU64::new(0),
            position: AtomicU64::new(0),
        }));
        state.opened(OpenedOutput {
            binding,
            representation,
            buffer_frames: 4,
            output_latency_frames: 0,
        });
        state.reader = Some(Reader::new(shared.clone()));
        (state, shared)
    }

    fn time(position: u64, priming: u32) -> Time {
        Time {
            sample_position: position,
            system_ns: 0,
            flags: POSITION_VALID,
            priming,
            output_latency: 0,
            resync: 0,
        }
    }

    #[test]
    fn priming_writes_silence_and_leaves_the_ring() {
        let (mut state, shared) =
            state(Binding::Pcm(48_000), Representation::Pcm(PcmFormat::S16Le));
        shared.write(&[1; 8]);
        let (mut left, mut right) = ([9u8; 8], [9u8; 8]);
        state.render(&mut left, &mut right, time(0, 1)).unwrap();
        assert_eq!((left, right), ([0; 8], [0; 8]));
        assert_eq!(shared.queued(), 2);
    }

    /// The first content after a start plays with no silence before it.
    #[test]
    fn the_priming_silence_is_outside_the_frames_presented() {
        let (mut state, shared) =
            state(Binding::Pcm(48_000), Representation::Pcm(PcmFormat::S16Le));
        shared.write(&[1; 256]);
        let (mut left, mut right) = ([0u8; 8], [0u8; 8]);
        let mut primings = [1, 1].into_iter().chain(std::iter::repeat(0));
        while shared.status().position.presented.is_none() {
            // The driver stamps each buffer with the time it runs at.
            std::thread::sleep(std::time::Duration::from_millis(2));
            let mut time = time(state.accepted, primings.next().unwrap());
            time.system_ns = u64::from(crate::output::asio::sys::tick_ms()) * 1_000_000;
            state.render(&mut left, &mut right, time).unwrap();
        }
        assert_eq!(shared.status().silence_presented, 0);
    }

    #[test]
    fn ring_frames_split_into_the_channel_buffers_then_silence() {
        let (mut state, shared) =
            state(Binding::Pcm(48_000), Representation::Pcm(PcmFormat::S16Le));
        shared.write(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let (mut left, mut right) = ([9u8; 8], [9u8; 8]);
        state.render(&mut left, &mut right, time(0, 0)).unwrap();
        assert_eq!(left, [1, 2, 5, 6, 0, 0, 0, 0]);
        assert_eq!(right, [3, 4, 7, 8, 0, 0, 0, 0]);
        assert_eq!(shared.queued(), 0);
    }

    #[test]
    fn a_short_read_while_playing_is_one_underrun() {
        let (mut state, shared) =
            state(Binding::Pcm(48_000), Representation::Pcm(PcmFormat::S16Le));
        shared.set_playing(true);
        let (mut left, mut right) = ([0u8; 8], [0u8; 8]);
        state.render(&mut left, &mut right, time(0, 1)).unwrap();
        state.render(&mut left, &mut right, time(0, 0)).unwrap();
        assert_eq!(shared.status().underruns, 0);
        shared.write(&[1; 8]);
        state.render(&mut left, &mut right, time(4, 0)).unwrap();
        state.render(&mut left, &mut right, time(8, 0)).unwrap();
        assert_eq!(shared.status().underruns, 1);
        shared.write(&[1; 16]);
        state.render(&mut left, &mut right, time(12, 0)).unwrap();
        shared.request_flush();
        state.render(&mut left, &mut right, time(16, 0)).unwrap();
        assert_eq!(shared.status().underruns, 1);
    }

    #[test]
    fn native_dsd_silence_follows_the_bit_order() {
        let (mut state, _shared) = state(
            Binding::Dsd {
                mode: BitstreamMode::Native32,
                rate: 88_200,
            },
            Representation::Dsd(DsdFormat::U32BeLsb),
        );
        let (mut left, mut right) = ([0u8; 16], [0u8; 16]);
        state.render(&mut left, &mut right, time(0, 0)).unwrap();
        assert_eq!((left, right), ([0x96; 16], [0x96; 16]));
    }

    #[test]
    fn completion_moves_to_where_the_frames_taken_play() {
        let (mut state, shared) =
            state(Binding::Pcm(48_000), Representation::Pcm(PcmFormat::S16Le));
        shared.write(&[1; 16]);
        let (mut left, mut right) = ([0u8; 8], [0u8; 8]);
        state.render(&mut left, &mut right, time(100, 0)).unwrap();
        assert_eq!(state.progress.completion.load(Ordering::Acquire), 104);
        assert_eq!(state.progress.position.load(Ordering::Acquire), 100);
        state.render(&mut left, &mut right, time(104, 0)).unwrap();
        assert_eq!(state.progress.completion.load(Ordering::Acquire), 104);
        assert_eq!(state.progress.position.load(Ordering::Acquire), 104);
    }

    #[test]
    fn content_without_a_driver_position_has_no_completion() {
        let (mut state, shared) =
            state(Binding::Pcm(48_000), Representation::Pcm(PcmFormat::S16Le));
        shared.write(&[1; 8]);
        let (mut left, mut right) = ([0u8; 8], [0u8; 8]);
        let mut unplaced = time(0, 0);
        unplaced.flags = 0;
        state.render(&mut left, &mut right, unplaced).unwrap();
        assert_eq!(state.progress.completion.load(Ordering::Acquire), UNKNOWN);
    }
}
