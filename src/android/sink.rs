// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sink of an output on a driver of Android. The owner thread opens the
//! driver, starts it once the ring holds enough audio, polls it and hands
//! what it played to the audio side, which takes the frames of the ring
//! through a [`Feed`] and publishes the position.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::android::output::usb::HardwareVolume;
use crate::android::output::{Driver, Granted, Stream, StreamPoll};
use crate::android::verify::Certainty;
use crate::android::{LiveFormat, LiveTarget, lock, volume};
use crate::format::{
    Access, DOP_MARKERS, FixedGain, Followed, HardwareLevel, Representation, VolumeError,
    VolumeWrite,
};
use crate::output::volume::{DbControl, HardwareVolumeOffer};
use crate::stream::{
    Config, Failure, Latency, Opened, Position, Reader, Shared, Sink, VolumeMode, now_ns, status,
};

/// Audio the ring holds between the player and the driver.
pub(crate) const RING: Duration = Duration::from_millis(200);
/// Audio the player writes at once.
const PERIOD: Duration = Duration::from_millis(20);
/// The driver starts once the ring is half full, or this long after the
/// first frames reach the ring, so that a short track starts too.
const START_AFTER: Duration = Duration::from_millis(50);
/// The driver is asked for its progress at most this often.
const POLL_PERIOD: Duration = Duration::from_millis(20);
/// How long a flush waits for the audio side of the driver to take it.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
/// Bytes of the silence a feed holds for a track, about 20 ms at 192 kHz
/// 32-bit stereo; a track writes more in several pieces.
const SILENCE_BYTES: usize = 32 * 1024;

/// What the owner thread and the audio side of a driver share about the
/// progress of the device.
#[derive(Default)]
pub(crate) struct Progress {
    /// Frames of the feed the device played, silence included, and when, as
    /// [`now_ns`]; nothing until the driver reports.
    played: Mutex<Option<(u64, u64)>>,
    /// Frames the feed handed to the device since the open, silence included.
    handed: AtomicU64,
}

/// The audio side of an output: the frames of the ring a driver plays, and
/// silence where the ring has none. It serves the flushes and publishes the
/// position each time the driver takes frames, without allocating.
pub(crate) struct Feed {
    reader: Reader,
    frame_bytes: usize,
    /// An even number of frames of silence, which a track writes from: DoP
    /// frames with their two markers in turn.
    silence: Arc<[u8]>,
    /// Where the reader writes the silence a track took, to count it.
    scratch: Box<[u8]>,
    progress: Arc<Progress>,
    handed: u64,
    /// `handed` when the last flush was served: the frames the device
    /// presents after it count from there.
    handed_at_flush: u64,
}

impl Feed {
    pub(crate) fn new(
        shared: Arc<Shared>,
        representation: Representation,
        progress: Arc<Progress>,
    ) -> Self {
        let frame_bytes = representation.frame_bytes() as usize;
        let pair = 2 * frame_bytes;
        let mut silence = vec![0; SILENCE_BYTES / pair * pair].into_boxed_slice();
        representation.silence(&mut silence, DOP_MARKERS[0]);
        let scratch = silence.clone();
        Self {
            reader: Reader::new(shared),
            frame_bytes,
            silence: silence.into(),
            scratch,
            progress,
            handed: 0,
            handed_at_flush: 0,
        }
    }

    pub(crate) fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// The ring of the output, with its counters.
    pub(crate) fn shared(&self) -> &Arc<Shared> {
        self.reader.shared()
    }

    /// The silence a track writes from.
    pub(crate) fn silence(&self) -> Arc<[u8]> {
        self.silence.clone()
    }

    /// Serves a flush the application asked for, and publishes the position
    /// of the device from what it last reported.
    fn serve(&mut self) {
        if self.reader.serve_flush() {
            self.handed_at_flush = self.handed;
        }
        let reported = match self.progress.played.try_lock() {
            Ok(played) => *played,
            Err(_) => None,
        };
        if let Some((played, time)) = reported {
            self.reader.publish(Position {
                presented: Some(played.saturating_sub(self.handed_at_flush)),
                measured: false,
                delay: self.handed.saturating_sub(played),
                time,
            });
        }
    }

    fn hand(&mut self, frames: u64) {
        self.handed += frames;
        self.progress.handed.store(self.handed, Ordering::Release);
    }

    /// Fills all of `out` with the next frames of the ring, and silence
    /// where it has none.
    pub(crate) fn read(&mut self, out: &mut [u8]) {
        self.serve();
        let frames = self.reader.read(out);
        let taken = frames as usize * self.frame_bytes;
        let silence = if taken < out.len() {
            self.reader.silence(&mut out[taken..])
        } else {
            0
        };
        self.hand(frames + silence);
    }

    /// The next bytes of the ring, up to `max_bytes` of whole frames, as
    /// their offset in the ring and their length; nothing when it is empty.
    pub(crate) fn readable(&mut self, max_bytes: usize) -> Option<(usize, usize)> {
        self.serve();
        self.reader.readable((max_bytes / self.frame_bytes) as u64)
    }

    /// The device took `bytes` of what [`Feed::readable`] offered.
    pub(crate) fn consume(&mut self, bytes: usize) {
        let frames = (bytes / self.frame_bytes) as u64;
        self.reader.consume(frames);
        self.hand(frames);
    }

    /// The next bytes of the silence, up to `max_bytes` of whole frames, as
    /// their offset in it and their length: they continue the DoP markers.
    pub(crate) fn silent(&self, max_bytes: usize) -> (usize, usize) {
        let offset = self.reader.silence_phase() * self.frame_bytes;
        let length = max_bytes.min(self.silence.len() - offset);
        (offset, length / self.frame_bytes * self.frame_bytes)
    }

    /// The device took `frames` of the silence.
    pub(crate) fn pad(&mut self, frames: u64) {
        let mut left = frames as usize * self.frame_bytes;
        while left > 0 {
            let bytes = left.min(self.scratch.len());
            // The reader counts the silence as the ring's; the bytes it writes
            // stay in the scratch.
            self.reader.silence(&mut self.scratch[..bytes]);
            left -= bytes;
        }
        self.hand(frames);
    }
}

/// An output on a driver. The driver plays from the ring once it is half
/// full, or [`START_AFTER`] after the first frames reach it, and stops when
/// the sink drops.
pub(crate) struct AndroidSink {
    target: LiveTarget,
    rate: u32,
    format: LiveFormat,
    representation: Representation,
    ring_frames: u64,
    /// `lux_set_volume` drives the control of a USB DAC.
    drives_volume: bool,
    /// A USB DAC plays a test file.
    test_file: bool,
    driver: Option<Box<dyn Stream>>,
    shared: Option<Arc<Shared>>,
    /// The audio side, until the driver starts with it.
    feed: Option<Feed>,
    progress: Arc<Progress>,
    started: bool,
    /// When the first frames reached the ring, until the driver starts.
    first_write: Option<Instant>,
    /// The certainty last logged.
    certainty: Option<Certainty>,
    /// The hardware volume of a USB DAC that has one, when `lux_set_volume`
    /// drives it.
    hardware_volume: Option<HardwareVolume>,
    polled_at: Option<Instant>,
    poll: StreamPoll,
    failure_logged: bool,
    /// The frames handed when the drain started, which the device plays
    /// before the output is drained.
    drain_target: Option<u64>,
}

impl AndroidSink {
    /// A sink of `target` that the driver of `config` opens.
    pub(crate) fn new(
        config: &Config,
        target: LiveTarget,
        rate: u32,
        format: LiveFormat,
        representation: Representation,
        ring_frames: u64,
        hardware_volume: Option<HardwareVolume>,
    ) -> Self {
        let drives_volume = config.volume == VolumeMode::Hardware;
        Self {
            target,
            rate,
            format,
            representation,
            ring_frames,
            drives_volume,
            test_file: config.android_test_file,
            driver: None,
            shared: None,
            feed: None,
            progress: Arc::default(),
            started: false,
            first_write: None,
            certainty: None,
            hardware_volume: hardware_volume.filter(|_| drives_volume),
            polled_at: None,
            poll: StreamPoll::default(),
            failure_logged: false,
            drain_target: None,
        }
    }

    /// Opens the driver, if it is not open, and logs what it granted.
    pub(crate) fn open_driver(&mut self) -> Result<(), Failure> {
        if self.driver.is_some() {
            return Ok(());
        }
        let name = self.target.output.driver.name();
        match crate::android::open_live(
            &self.target,
            self.rate,
            self.format,
            self.drives_volume,
            self.test_file,
        ) {
            Ok(opened) => {
                log::info!("{name} opened at {} Hz as {:?}", self.rate, self.format);
                self.log_granted(&opened.granted, "granted");
                self.driver = Some(opened.stream);
                Ok(())
            }
            Err(error) => {
                log::info!(
                    "{name} refused {} Hz as {:?}: {error}",
                    self.rate,
                    self.format
                );
                Err(Failure::new(status::REFUSED, 0, error))
            }
        }
    }

    fn log_granted(&mut self, granted: &Granted, when: &str) {
        self.certainty = Some(granted.evidence.certainty);
        for (key, value) in &granted.facts {
            log::debug!("{when}: {key}: {value}");
        }
        log::info!("{when}: verification: {}", granted.evidence);
        for reason in &granted.evidence.reasons {
            log::debug!("{when}: verification reason: {reason}");
        }
    }

    /// Starts the driver once the ring holds enough audio not to run dry at
    /// once.
    fn start_when_primed(&mut self, shared: &Shared) -> Result<(), Failure> {
        let Some(first_write) = self.first_write else {
            return Ok(());
        };
        if shared.queued() < shared.ring().1 / 2 && first_write.elapsed() < START_AFTER {
            return Ok(());
        }
        self.open_driver()?;
        let feed = self
            .feed
            .take()
            .ok_or_else(|| Failure::new(status::NATIVE, 0, "the driver has already started"))?;
        let driver = self
            .driver
            .as_mut()
            .ok_or_else(|| Failure::new(status::NATIVE, 0, "the driver is not open"))?;
        if let Err(error) = driver.start(feed) {
            log::warn!("the driver did not start: {error}");
            return Err(Failure::new(
                status::NATIVE,
                0,
                format!("the driver did not start: {error}"),
            ));
        }
        self.first_write = None;
        self.started = true;
        Ok(())
    }

    /// Sets the hardware volume and mute of the USB DAC that plays a test
    /// file; the player sets the volume of its own sessions with
    /// `lux_set_volume`.
    fn set_test_file_volume(
        &mut self,
        db: Option<f64>,
        muted: Option<bool>,
    ) -> Result<(), Failure> {
        if self.target.output.driver != Driver::Usb {
            return Err(VolumeError::Unavailable.into());
        }
        if !self.test_file {
            return Err(Failure::new(
                status::INVALID,
                0,
                "the player sets the volume of its session",
            ));
        }
        self.open_driver()?;
        let driver = self
            .driver
            .as_mut()
            .ok_or_else(|| Failure::new(status::NATIVE, 0, "the driver is not open"))?;
        driver
            .set_hardware_volume(db, muted)
            .map(|_| ())
            .map_err(|error| Failure::new(status::NATIVE, 0, error))
    }

    /// The progress of the driver, read at most every [`POLL_PERIOD`] and
    /// handed to the audio side.
    fn poll(&mut self) -> Result<(), Failure> {
        let Some(driver) = self.driver.as_mut().filter(|_| self.started) else {
            return Ok(());
        };
        if self.polled_at.is_none_or(|at| at.elapsed() >= POLL_PERIOD) {
            self.polled_at = Some(Instant::now());
            self.poll = driver.poll();
            count_underruns(driver.as_ref(), self.shared.as_deref());
            *lock(&self.progress.played) = Some((self.poll.frames_played, now_ns()));
            if self.certainty != Some(driver.certainty()) {
                let granted = driver.granted();
                self.log_granted(&granted, "granted while playing");
            }
        }
        if let Some(failure) = &self.poll.failure {
            if !self.failure_logged {
                self.failure_logged = true;
                log::warn!("the driver failed: {failure}");
            }
            return Err(Failure::new(
                if self.poll.device_lost {
                    status::LOST
                } else {
                    status::NATIVE
                },
                0,
                failure.clone(),
            ));
        }
        Ok(())
    }
}

impl Sink for AndroidSink {
    fn opened(&self) -> Opened {
        let direct = match self.certainty {
            Some(Certainty::BitPerfectGuaranteed | Certainty::BitPerfectByAndroid) => true,
            _ => self.target.output.driver == Driver::Usb,
        };
        Opened {
            representation: self.representation,
            access: match self.target.output.driver {
                Driver::Usb | Driver::AAudioExclusive => Access::Exclusive,
                _ => Access::Shared,
            },
            direct,
            physical_rate: None,
            hardware_volume: self.hardware_volume.is_some(),
            buffer_frames: self.ring_frames,
            period_frames: ((PERIOD.as_secs_f64() * f64::from(self.rate)) as u64).max(1),
            latency: Latency::default(),
        }
    }

    fn start(&mut self, shared: Arc<Shared>) -> Result<(), Failure> {
        self.feed = Some(Feed::new(
            shared.clone(),
            self.representation,
            self.progress.clone(),
        ));
        self.shared = Some(shared);
        Ok(())
    }

    fn turn(&mut self) -> Result<bool, Failure> {
        let shared = self
            .shared
            .clone()
            .ok_or_else(|| Failure::new(status::NATIVE, 0, "the output has not started"))?;
        if !self.started && self.first_write.is_none() && shared.queued() > 0 {
            self.first_write = Some(Instant::now());
        }
        self.start_when_primed(&shared)?;
        self.poll()?;
        Ok(false)
    }

    fn idle(&self) -> Duration {
        POLL_PERIOD
    }

    fn flush(&mut self) -> Result<(), Failure> {
        let Some(shared) = self.shared.clone() else {
            return Ok(());
        };
        let request = shared.request_flush();
        self.drain_target = None;
        // Before the driver starts the sink holds the audio side itself.
        if let Some(feed) = &mut self.feed {
            feed.serve();
            return Ok(());
        }
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        while !shared.flushed(request) {
            self.poll()?;
            if Instant::now() >= deadline {
                return Err(Failure::new(
                    status::TIMEOUT,
                    0,
                    "the driver did not take the flush",
                ));
            }
            std::thread::park_timeout(Duration::from_millis(1));
        }
        Ok(())
    }

    /// The ring is empty and the device played what was handed to it when
    /// the drain started.
    fn drained(&mut self) -> Result<bool, Failure> {
        self.poll()?;
        if self
            .shared
            .as_ref()
            .is_some_and(|shared| shared.queued() > 0)
        {
            self.drain_target = None;
            return Ok(false);
        }
        let handed = self.progress.handed.load(Ordering::Acquire);
        let target = *self.drain_target.get_or_insert(handed);
        let played = lock(&self.progress.played).map_or(0, |(played, _)| played);
        Ok(played >= target)
    }

    fn set_volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<VolumeWrite, VolumeError> {
        let volume = self
            .hardware_volume
            .clone()
            .ok_or(VolumeError::Unavailable)?;
        let (Some(minimum), Some(maximum)) = (volume.min_db, volume.max_db) else {
            return Err(VolumeError::Range);
        };
        let control = DbControl {
            element: 0,
            minimum,
            maximum,
            mute: volume.has_mute,
        };
        let [setting, _] = HardwareVolumeOffer::DbMaster { control }.preflight(left, right)?;
        let gain = setting.ok_or(VolumeError::Native)?.gain;
        let decibels = volume.level(gain).ok_or(VolumeError::Range)?;
        self.open_driver().map_err(|_| VolumeError::Native)?;
        let driver = self.driver.as_mut().ok_or(VolumeError::Native)?;
        // While the player keeps the level the DAC set on its own, the
        // volume leaves the DAC as it is and reports that level.
        let read = volume::apply_followed(decibels, (left, right), |followed| match followed {
            Some((db, muted)) => Ok(HardwareVolume {
                db,
                muted: Some(muted),
                ..volume
            }),
            None => driver
                .set_hardware_volume(Some(decibels), None)
                .map_err(|error| {
                    log::warn!("{error}");
                    VolumeError::Native
                }),
        })?;
        let db = read.db.ok_or(VolumeError::Readback)?;
        control.validate_readback(db)?;
        log::debug!("hardware volume {db:.2} dB, muted {:?}", read.muted);
        Ok(VolumeWrite {
            level: Some(HardwareLevel::decibels(db, db, read.muted.unwrap_or(false))),
            refused: false,
        })
    }

    /// The level the DAC holds, as the library last read it; nothing when the
    /// DAC reports no range, as no level on it is known.
    fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
        let volume = self
            .hardware_volume
            .as_ref()
            .ok_or(VolumeError::Unavailable)?;
        let (db, muted) = match volume::known() {
            Some(read) => (read.db, read.muted),
            None => (volume.db, volume.muted),
        };
        let db = db.ok_or(VolumeError::Readback)?;
        Ok(volume
            .min_db
            .zip(volume.max_db)
            .map(|range| volume::followed(db, muted.unwrap_or(false), range)))
    }

    fn set_mute(&mut self, muted: bool) -> Result<(), Failure> {
        self.set_test_file_volume(None, Some(muted))
    }

    fn set_volume_db(&mut self, db: f64) -> Result<(), Failure> {
        if !db.is_finite() {
            return Err(Failure::new(
                status::INVALID,
                0,
                format!("hardware volume of {db} dB"),
            ));
        }
        self.set_test_file_volume(Some(db), None)
    }

    fn verify(&mut self) -> Result<String, Failure> {
        let driver = self
            .driver
            .as_ref()
            .ok_or_else(|| Failure::new(status::INVALID, 0, "the driver has not opened yet"))?;
        let granted = driver.granted();
        serde_json::to_string(&serde_json::json!({
            "certainty": granted.evidence.certainty,
            "gaps": granted.evidence.gaps,
            "reasons": granted.evidence.reasons,
            "facts": granted.facts,
            "hardwareVolume": self.poll.hardware_volume,
        }))
        .map_err(|error| Failure::new(status::NATIVE, 0, error.to_string()))
    }
}

/// Counts the times the device of `driver` ran dry with those `ring` ran empty.
fn count_underruns(driver: &dyn Stream, ring: Option<&Shared>) {
    if let Some(ring) = ring {
        ring.device_ran_dry(driver.underruns());
    }
}

impl Drop for AndroidSink {
    fn drop(&mut self) {
        if let Some(mut driver) = self.driver.take() {
            driver.stop();
            count_underruns(driver.as_ref(), self.shared.as_deref());
            log::info!(
                "{} closed: verification: {}",
                self.target.output.driver.name(),
                driver.granted().evidence
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AndroidSink, Feed, LiveFormat, LiveTarget, POLL_PERIOD};
    use crate::android::Device;
    use crate::android::format::SampleFormat;
    use crate::android::output::builtin_dac::tests::{no_policy, system};
    use crate::android::output::{Catalog, Granted, Stream, StreamPoll};
    use crate::android::platform::UsbDevice;
    use crate::android::verify::Certainty;
    use crate::format::{Access, PcmFormat, Representation};
    use crate::stream::{
        AlsaBuffer, AlsaIo, AlsaPeriod, Backend, Config, Reader, Shared, Sink, VolumeMode,
    };

    /// A driver whose device reports, at each poll, the next of the counts
    /// it is given.
    struct Dry {
        counts: Vec<u64>,
        polls: usize,
    }
    impl Stream for Dry {
        fn start(&mut self, _: Feed) -> Result<(), String> {
            Ok(())
        }
        fn poll(&mut self) -> StreamPoll {
            self.polls += 1;
            StreamPoll::default()
        }
        fn underruns(&self) -> u64 {
            self.counts[self.polls - 1]
        }
        fn granted(&self) -> Granted {
            Granted {
                facts: Vec::new(),
                evidence: crate::android::verify::mixed_track(),
            }
        }
        fn certainty(&mut self) -> Certainty {
            Certainty::MixedOrResampledPossible
        }
        fn stop(&mut self) {}
    }

    #[test]
    fn the_status_counts_the_underruns_of_the_ring_and_of_the_device() {
        let device = UsbDevice {
            name: "/dev/bus/usb/001/002".to_owned(),
            vendor_id: 0x0c60,
            product_id: 1,
            manufacturer: None,
            product: None,
            version: None,
            audio_interfaces: 1,
            has_permission: true,
        };
        let mut devices = crate::android::platform::Devices::default();
        devices.usb.push(device.clone());
        let catalog = Catalog::new(system("", "", 34), devices, no_policy());
        let config = Config {
            backend: Backend::AndroidUsb,
            device: None,
            access: Access::Exclusive,
            volume: VolumeMode::Fixed,
            pcm: None,
            dsd: None,
            priority: 0,
            alsa_buffer: AlsaBuffer::Milliseconds(40),
            alsa_period: AlsaPeriod::Count(4),
            alsa_io: AlsaIo::Auto,
            alsa_double_open: false,
            alsa_pcm_bridge: false,
            mixer: None,
            oss_buffer_ms: 40,
            latency: None,
            android_test_file: false,
        };
        let representation = Representation::Pcm(PcmFormat::S32Le);
        let mut sink = AndroidSink::new(
            &config,
            LiveTarget {
                output: catalog.outputs[0].clone(),
                device: Device::Usb(device),
            },
            48_000,
            LiveFormat::Android(SampleFormat::I32),
            representation,
            8,
            None,
        );
        let shared = Shared::new(representation, 8).unwrap();
        let mut reader = Reader::new(shared.clone());
        let mut out = [0u8; 8];
        shared.set_playing(true);
        shared.write(&[7; 8]);
        reader.read(&mut out);
        reader.silence(&mut out);
        sink.shared = Some(shared.clone());
        sink.driver = Some(Box::new(Dry {
            counts: vec![2, 0, 3],
            polls: 0,
        }));
        sink.started = true;
        for total in [3, 3, 4] {
            sink.turn().unwrap();
            assert_eq!(shared.status().underruns, total);
            std::thread::sleep(POLL_PERIOD);
        }
    }
}
