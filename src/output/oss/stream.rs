// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! One playback turn on `/dev/dsp`: take the ring, or silence when it is empty, write it and
//! publish the position.
use super::{
    Error,
    device::{Device, HardwareVolume},
};
use crate::{
    format::{FixedGain, Followed, HardwareLevel, VolumeError},
    stream::{Failure, Opened, Position, Reader, Shared, Sink, now_ns},
};
use std::{sync::Arc, time::Duration};

/// Most frames written in one turn.
const MAXIMUM_FRAMES: u64 = 2048;
/// Wait after a turn that did no work.
const OWNER_POLL: Duration = Duration::from_millis(10);

pub(super) struct Stream {
    device: Device,
    rate: u32,
    /// The unit's hardware volume, opened with the stream in hardware mode.
    hardware: Option<HardwareVolume>,
    /// The ring, from `start`.
    reader: Option<Reader>,
    bytes: Vec<u8>,
    /// The bytes of `bytes` taken from the ring or silence that the device has not accepted
    /// yet.
    pending: std::ops::Range<usize>,
    stride: u64,
    /// Frames the device accepted since the open or the last flush.
    written: u64,
    /// A drain is under way: no silence is written meanwhile.
    draining: bool,
}
impl Stream {
    pub(super) fn new(
        device: Device,
        rate: u32,
        hardware: Option<HardwareVolume>,
    ) -> Result<Self, Error> {
        let stride = u64::from(device.opened.representation.frame_bytes());
        let n = usize::try_from(MAXIMUM_FRAMES * stride).map_err(|_| Error::InvalidInput)?;
        Ok(Self {
            device,
            rate,
            hardware,
            reader: None,
            bytes: vec![0; n],
            pending: 0..0,
            stride,
            written: 0,
            draining: false,
        })
    }
    /// As in R2 and ALSA: played = written - delay. GETODELAY counts the channel's software
    /// buffer only, without the hardware buffer or USB in flight.
    fn position(&self) -> Position {
        let delay = self
            .device
            .dsp
            .delay()
            .ok()
            .map(|bytes| bytes / self.stride)
            .filter(|delay| *delay <= self.written);
        Position {
            presented: delay.map(|delay| self.written - delay),
            measured: false,
            delay: delay.unwrap_or(0),
            time: now_ns(),
        }
    }
    fn publish(&mut self) {
        let position = self.position();
        if let Some(reader) = self.reader.as_mut() {
            reader.publish(position);
        }
    }
}
impl Sink for Stream {
    fn opened(&self) -> Opened {
        self.device.opened
    }
    fn start(&mut self, shared: Arc<Shared>) -> Result<(), Failure> {
        self.reader = Some(Reader::new(shared));
        Ok(())
    }
    fn turn(&mut self) -> Result<bool, Failure> {
        let Some(reader) = self.reader.as_mut() else {
            return Ok(false);
        };
        if self.pending.is_empty() {
            let free = self.device.dsp.space().map_err(Error::Native)?.bytes;
            let avail = u64::try_from(free).map_err(|_| Error::InvalidInput)? / self.stride;
            if avail < self.device.opened.period_frames {
                self.publish();
                return Ok(false);
            }
            let frames = avail.min(MAXIMUM_FRAMES);
            let length = usize::try_from(frames * self.stride).map_err(|_| Error::InvalidInput)?;
            let taken = usize::try_from(reader.read(&mut self.bytes[..length]) * self.stride)
                .map_err(|_| Error::InvalidInput)?;
            self.pending = 0..taken;
            if taken < length && !self.draining {
                reader.silence(&mut self.bytes[taken..length]);
                self.pending = 0..length;
            }
        }
        // GETOSPACE guaranteed the space: the write accepts everything or whole frames.
        let written = match self.device.dsp.write(&self.bytes[self.pending.clone()]) {
            Ok(n) => n,
            Err(e) if e == libc::EAGAIN || e == libc::EINTR => 0,
            Err(e) => return Err(Error::Native(e).into()),
        };
        if !(written as u64).is_multiple_of(self.stride) {
            return Err(Error::PartialFrame.into());
        }
        self.pending.start += written;
        let n = written as u64 / self.stride;
        self.written += n;
        self.publish();
        Ok(n != 0)
    }
    fn idle(&self) -> Duration {
        OWNER_POLL
    }
    /// HALT discards the queue; a drain under way ends with it.
    fn flush(&mut self) -> Result<(), Failure> {
        self.device.dsp.halt().map_err(Error::Native)?;
        if let Some(reader) = self.reader.as_mut() {
            reader.flush();
        }
        self.pending = 0..0;
        self.written = 0;
        self.draining = false;
        Ok(())
    }
    /// Polls until the ring is empty and at most two owner turns of audio remain queued, then
    /// lets SYNC block for the rest. HALT would cut the hardware buffer.
    fn drained(&mut self) -> Result<bool, Failure> {
        self.draining = true;
        if !self.pending.is_empty() || self.reader.as_ref().is_some_and(|r| r.available() > 0) {
            return Ok(false);
        }
        let window = u128::from(self.rate) * 2 * OWNER_POLL.as_micros() / 1_000_000;
        if u128::from(self.device.dsp.delay().map_err(Error::Native)?)
            > window * u128::from(self.stride)
        {
            return Ok(false);
        }
        self.device.dsp.sync().map_err(Error::Native)?;
        self.draining = false;
        Ok(true)
    }
    fn set_volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<Option<HardwareLevel>, VolumeError> {
        match self.hardware.as_ref() {
            Some(hardware) => hardware.apply(left, right).map(Some),
            None => Err(VolumeError::Unavailable),
        }
    }
    fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
        Err(VolumeError::Unavailable)
    }
}
