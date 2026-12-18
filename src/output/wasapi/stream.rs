// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! An open WASAPI stream as its owner thread drives it: each turn writes the frames of the
//! ring into the render buffer, silence when the ring is empty, and publishes the position
//! read from the stream clock.
use super::{Error, device, sys};
use crate::{
    format::{Access, FixedGain, Followed, HardwareLevel, VolumeError},
    stream::{
        Failure, Latency, Opened, Position, Reader, Request, Shared, Sink, VolumeMode, now_ns,
    },
};
use std::{sync::Arc, time::Duration};

/// Most frames written in one turn.
const MAXIMUM_FRAMES: u32 = 2048;
/// Longest wait after a turn that wrote nothing.
const OWNER_POLL: Duration = Duration::from_millis(10);

pub(super) struct Wasapi {
    // The session is declared before the apartment: its COM interfaces are released while
    // the apartment is still entered.
    session: sys::Session,
    apartment: sys::Apartment,
    volume: VolumeMode,
    reader: Option<Reader>,
    /// Frames written since the start or the last flush.
    submitted: u64,
    /// Frames of silence written since the last frame of content.
    silence: u64,
}
impl Wasapi {
    pub(super) fn open(config: &crate::stream::Config, request: Request) -> Result<Self, Error> {
        let config = device::Config::new(config)?;
        let apartment = sys::Apartment::new()?;
        let session = device::open(&apartment, &config, request.rate, request.representation)?;
        Ok(Self {
            session,
            apartment,
            volume: config.volume,
            reader: None,
            submitted: 0,
            silence: 0,
        })
    }
    /// Fills the free part of the render buffer from the ring, with silence after the
    /// frames it holds; returns whether there was room.
    fn write(&mut self) -> Result<bool, Error> {
        let available = self
            .session
            .opened
            .buffer_frames
            .checked_sub(self.session.padding()?)
            .ok_or(Error::InvalidInput)?
            .min(MAXIMUM_FRAMES);
        if available == 0 {
            return Ok(false);
        }
        let reader = self.reader.as_mut().ok_or(Error::InvalidInput)?;
        let frame = self.session.opened.representation.frame_bytes() as usize;
        let mut taken = 0;
        self.session.write(available, |bytes| {
            taken = reader.read(bytes);
            let content = usize::try_from(taken).map_err(|_| Error::InvalidInput)? * frame;
            if content < bytes.len() {
                reader.silence(&mut bytes[content..]);
            }
            Ok(())
        })?;
        let written = u64::from(available);
        self.silence = if taken > 0 {
            written - taken
        } else {
            self.silence + written
        };
        self.submitted += written;
        Ok(true)
    }
}
impl Sink for Wasapi {
    fn opened(&self) -> Opened {
        let opened = self.session.opened;
        Opened {
            representation: opened.representation,
            access: opened.access,
            direct: false,
            // Exclusive streams run the device at the initialized format; shared ones go
            // through the audio engine.
            physical_rate: (opened.access == Access::Exclusive).then_some(opened.rate),
            hardware_volume: self.volume == VolumeMode::Hardware,
            buffer_frames: u64::from(opened.buffer_frames),
            period_frames: u64::from(opened.period_frames),
            latency: Latency::default(),
        }
    }
    fn start(&mut self, shared: Arc<Shared>) -> Result<(), Failure> {
        self.reader = Some(Reader::new(shared));
        // The first write primes the buffer before the stream starts.
        self.write()?;
        self.session.start()?;
        Ok(())
    }
    fn turn(&mut self) -> Result<bool, Failure> {
        let written = self.write()?;
        let opened = self.session.opened;
        // The position the stream clock reads, mapped onto the library clock: the QPC stamp
        // of IAudioClock is in 100 ns units, the position in its own frequency.
        let sample = self.session.clock()?;
        let qpc = sys::qpc_100ns()?;
        let now = now_ns();
        let measured = sample.and_then(|(position, frequency, stamp)| {
            // `age` is measured from the QPC read after the position, so it is subtracted
            // from the library clock read after it too.
            let age = qpc.checked_sub(stamp)?.checked_mul(100)?;
            let frames = u64::try_from(
                u128::from(position).checked_mul(u128::from(opened.rate))? / u128::from(frequency),
            )
            .ok()?;
            (frames <= self.submitted).then_some((now.checked_sub(age)?, frames))
        });
        let position = match measured {
            Some((time, frames)) => Position {
                presented: Some(frames),
                measured: true,
                delay: self.submitted - frames,
                time,
            },
            None => Position {
                presented: None,
                measured: false,
                delay: u64::from(self.session.padding()?),
                time: now,
            },
        };
        if let Some(reader) = self.reader.as_mut() {
            reader.publish(position);
        }
        if !written {
            // Exclusive mode has no audio event and polls at half the buffer duration.
            let poll = if opened.access == Access::Exclusive {
                OWNER_POLL.min(Duration::from_nanos(
                    u64::from(opened.buffer_frames) * 1_000_000_000 / u64::from(opened.rate) / 2,
                ))
            } else {
                OWNER_POLL
            };
            self.apartment.wait(self.session.audio(), poll)?;
        }
        Ok(written)
    }
    fn idle(&self) -> Duration {
        // The turn itself waits for the device.
        Duration::ZERO
    }
    fn flush(&mut self) -> Result<(), Failure> {
        // Stopping and resetting drops the native queue and restarts the stream clock.
        self.session.reset()?;
        if let Some(reader) = self.reader.as_mut() {
            reader.flush();
        }
        self.submitted = 0;
        self.silence = 0;
        self.write()?;
        self.session.start()?;
        Ok(())
    }
    fn drained(&mut self) -> Result<bool, Failure> {
        // The content has been read when the ring is empty and the padding does not exceed
        // the silence queued after it. In exclusive mode the device may hold back a last
        // partial packet: the silence written after the content pushes it out.
        Ok(self.reader.as_ref().is_none_or(|r| r.available() == 0)
            && u64::from(self.session.padding()?) <= self.silence)
    }
    fn set_volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<Option<HardwareLevel>, VolumeError> {
        if self.volume != VolumeMode::Hardware {
            return Err(VolumeError::Unavailable);
        }
        self.session.volume(left, right)
    }
    fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
        Err(VolumeError::Unavailable)
    }
}
