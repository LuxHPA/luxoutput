// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! One turn of the owner thread on the PCM: take what the ring holds, or silence, and write
//! it (or map it with mmap); then publish the position from the PCM delay.
use super::{
    Error,
    control::CONTROL,
    device::{self, Device, Played},
    sys,
};
use crate::{
    events::{log_debug, log_error, log_info},
    format::{Access, FixedGain, Followed, HardwareLevel, VolumeError},
    stream::{
        Config, Failure, Latency, Opened, Position, Reader, Shared, Sink, VolumeMode, now_ns,
    },
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// Most frames written in one turn.
const MAXIMUM_FRAMES: u64 = 2048;
/// Wait after a turn that did no work.
const OWNER_POLL: Duration = Duration::from_millis(10);
/// XRUN or suspend recoveries allowed between two successful writes.
const RECOVERY_ATTEMPTS: u32 = 10;
/// Period of the summary of the XRUN after the first.
const XRUN_SUMMARY_NS: u64 = 10_000_000_000;

/// What the stream closed after a drain played, for the PCM/DSD bridge of the next open.
pub(super) static PREVIOUS: Mutex<Option<Played>> = Mutex::new(None);

pub(super) struct Stream {
    pub(super) device: Device,
    name: String,
    access: Access,
    volume: VolumeMode,
    priority: u32,
    /// The ring, from `start`.
    reader: Option<Reader>,
    /// Frames taken from the ring, or silence, for the device.
    bytes: Vec<u8>,
    /// Frames of `bytes` from `offset` the device has not taken yet.
    pending: u64,
    offset: u64,
    /// Frames written since the start or the last flush.
    submitted: u64,
    /// Frames of `submitted` and `pending` up to the last one of content, before the silence.
    content: u64,
    retries: u32,
    /// The content of the ring has played: the close is for a format change.
    drained: bool,
    /// XRUN since the open, and those already in the log.
    xruns: u64,
    xruns_logged: u64,
    /// When the XRUN not yet in the log are summed up, on [`now_ns`].
    xrun_summary: Option<u64>,
}
impl Stream {
    pub(super) fn new(device: Device, config: &Config) -> Result<Self, Error> {
        let n = usize::try_from(
            MAXIMUM_FRAMES
                .checked_mul(u64::from(device.opened.representation.frame_bytes()))
                .ok_or(Error::InvalidInput)?,
        )
        .map_err(|_| Error::InvalidInput)?;
        Ok(Self {
            device,
            name: device::device_name(config).to_owned(),
            access: config.access,
            volume: config.volume,
            priority: config.priority,
            reader: None,
            bytes: vec![0; n],
            pending: 0,
            offset: 0,
            submitted: 0,
            content: 0,
            retries: 0,
            drained: false,
            xruns: 0,
            xruns_logged: 0,
            xrun_summary: None,
        })
    }
    /// Counts the frames written from zero again: the position is unknown until the device
    /// has presented one of them.
    fn restart(&mut self) {
        // The frames of `pending` are still to write
        self.content = self.content.saturating_sub(self.submitted);
        self.submitted = 0;
        if let Some(reader) = self.reader.as_mut() {
            reader.restart();
            reader.publish(Position::default());
        }
    }
    fn recover(&mut self, code: i32) -> Result<(), Error> {
        let busy = |e: i32| [-libc::EAGAIN, -libc::EINTR].contains(&e);
        if busy(code) {
            return Ok(());
        }
        if code == -libc::ESTRPIPE {
            // As snd_pcm_recover: the resume is tried again while the device is still
            // waking, outside the budget, and a device that cannot resume is prepared.
            match self.device.pcm.resume() {
                Ok(()) => return Ok(()),
                Err(e) if busy(e) => return Ok(()),
                Err(e) => log_info!("SUSPEND resume failed: {}", sys::strerror(e)),
            }
        }
        // One recovery per turn; a successful write resets the budget.
        self.retries = self
            .retries
            .checked_add(1)
            .ok_or(Error::RecoveryExhausted)?;
        if self.retries > RECOVERY_ATTEMPTS {
            return Err(Error::RecoveryExhausted);
        }
        // As R2: snd_pcm_recover handles only XRUN and SUSPEND; any other error is logged
        // and playback goes on, while a vanished device closes.
        if code == -libc::ENODEV {
            return Err(Error::Native(code));
        }
        if code != -libc::EPIPE && code != -libc::ESTRPIPE {
            log_error!("recover failed: {}", sys::strerror(code));
            return Ok(());
        }
        let cause = if code == -libc::EPIPE {
            // The first XRUN goes to the log, the next ones in a summary every 10 s.
            self.xruns += 1;
            if self.xruns == 1 {
                self.xruns_logged = 1;
                log_info!("XRUN");
            } else if self.xrun_summary.is_none() {
                self.xrun_summary = Some(now_ns().saturating_add(XRUN_SUMMARY_NS));
            }
            "XRUN"
        } else {
            "SUSPEND"
        };
        match self.device.pcm.prepare() {
            Ok(()) => self.restart(),
            Err(e) if e == -libc::ENODEV => return Err(Error::Native(e)),
            Err(e) => log_error!("{cause} recover failed: {}", sys::strerror(e)),
        }
        Ok(())
    }
    /// One bounded turn: writes what the device takes, the ring first and silence after it.
    fn step(&mut self) -> Result<bool, Error> {
        if self.reader.is_none() {
            return Ok(false);
        }
        let opened = self.device.opened;
        let state = self.device.pcm.state();
        if state < 0 {
            self.recover(state)?;
            return Ok(false);
        }
        let avail = match self.device.pcm.avail() {
            Ok(n) => n.min(opened.buffer_frames),
            Err(e) => {
                self.recover(e)?;
                return Ok(false);
            }
        };
        if avail < opened.period_frames {
            if state == 0
                && self.submitted > 0
                && let Err(e) = self.device.pcm.start()
            {
                self.recover(e)?;
            }
            return Ok(false);
        }
        let mut frames = avail.min(MAXIMUM_FRAMES);
        if opened.mmap {
            frames = match self.device.pcm.begin(frames) {
                Ok(n) => n,
                Err(e) => {
                    self.recover(e)?;
                    return Ok(false);
                }
            };
        }
        if frames == 0 {
            self.device.pcm.cancel_map();
            return Ok(false);
        }
        let frame = u64::from(opened.representation.frame_bytes());
        if self.pending == 0
            && let Some(reader) = self.reader.as_mut()
        {
            let bytes = &mut self.bytes[..(frames * frame) as usize];
            let taken = reader.read(bytes);
            if taken < frames {
                reader.silence(&mut bytes[(taken * frame) as usize..]);
            }
            if taken > 0 {
                self.drained = false;
                self.content = self.submitted + taken;
            }
            (self.pending, self.offset) = (frames, 0);
        }
        let frames = frames.min(self.pending);
        let written = self.device.pcm.write(
            &self.bytes[(self.offset * frame) as usize..],
            frames,
            opened.representation.sample_bytes(),
        );
        // Release the mmap area whatever the write outcome.
        self.device.pcm.cancel_map();
        let n = match written {
            Ok(n) => n,
            Err(e) => {
                self.recover(e)?;
                return Ok(false);
            }
        };
        self.pending -= n;
        self.offset += n;
        self.submitted += n;
        if n > 0 {
            self.retries = 0;
        }
        // As in R2: played = written - delay on any PCM, hw or plugin. If the delay is
        // missing, the last position stands.
        if let Ok(delay) = self.device.pcm.delay()
            && delay <= self.submitted
            && let Some(reader) = self.reader.as_mut()
        {
            reader.publish(Position {
                presented: Some(self.submitted - delay),
                measured: false,
                delay,
                time: now_ns(),
            });
        }
        Ok(n > 0)
    }
}
impl Sink for Stream {
    fn opened(&self) -> Opened {
        let o = self.device.opened;
        Opened {
            representation: o.representation,
            access: self.access,
            direct: o.hardware,
            physical_rate: o.hardware.then_some(o.rate),
            hardware_volume: self.volume == VolumeMode::Hardware,
            buffer_frames: o.buffer_frames,
            period_frames: o.period_frames,
            latency: Latency::default(),
        }
    }
    fn start(&mut self, shared: Arc<Shared>) -> Result<(), Failure> {
        match sys::lock_memory() {
            Ok(()) => log_info!("memory locked"),
            Err(e) => log_info!("unable to lock memory: {}", sys::strerror(e)),
        }
        match sys::priority(self.priority) {
            Ok(()) => log_debug!("set output sched fifo rt: {}", self.priority),
            Err(e) => log_debug!("unable to set output sched fifo: {}", sys::strerror(e)),
        }
        self.reader = Some(Reader::new(shared));
        Ok(())
    }
    fn turn(&mut self) -> Result<bool, Failure> {
        if self.xrun_summary.is_some_and(|at| now_ns() >= at) {
            self.xrun_summary = None;
            log_info!("{} more XRUN", self.xruns - self.xruns_logged);
            self.xruns_logged = self.xruns;
        }
        sys::report_suppressed(false);
        self.step().map_err(|error| {
            if error == Error::Native(-libc::ENODEV) {
                log_info!("Device {} no longer available", self.name);
            }
            Failure::from(error)
        })
    }
    fn idle(&self) -> Duration {
        OWNER_POLL
    }
    fn flush(&mut self) -> Result<(), Failure> {
        // As R2, the frames the device holds play out; the ring and what was taken from it
        // go.
        if let Some(reader) = self.reader.as_mut() {
            reader.flush();
        }
        self.pending = 0;
        self.restart();
        self.content = 0;
        Ok(())
    }
    fn drained(&mut self) -> Result<bool, Failure> {
        // The close drops what the device still holds: only the silence after the content may
        // go. Without a delay the content of a running PCM is still to play, and a PCM that ran
        // dry restarts the count at its next turn.
        self.drained = self.reader.as_ref().is_none_or(|r| r.available() == 0)
            && (self.content == 0
                || self
                    .device
                    .pcm
                    .delay()
                    .is_ok_and(|delay| self.content.saturating_add(delay) <= self.submitted));
        Ok(self.drained)
    }
    fn set_volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<Option<HardwareLevel>, VolumeError> {
        // As R2: the samples stay at unity gain and a mixer failure is logged without
        // stopping playback.
        if self.volume == VolumeMode::Hardware {
            Ok(CONTROL.apply(left, right))
        } else {
            Err(VolumeError::Unavailable)
        }
    }
    fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
        if self.volume == VolumeMode::Hardware {
            Ok(CONTROL.current())
        } else {
            Err(VolumeError::Unavailable)
        }
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        if self.xruns > 1 {
            log_info!("{} XRUN since the open", self.xruns);
        }
        sys::report_suppressed(true);
        // The PCM and the mixer close with the stream.
        *PREVIOUS.lock().unwrap_or_else(|e| e.into_inner()) = self
            .drained
            .then(|| Played::of(self.device.opened.rate, self.device.opened.representation));
    }
}
