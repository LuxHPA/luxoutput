// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! CoreAudio output on macOS. The stream plays 32-bit integer PCM through the HAL output
//! unit, or DoP through an IOProc in the 32-bit container the device takes; its render
//! callback empties the ring and the owner thread watches the stream for faults.

use super::{
    coreaudio_sys::{self as sys, StreamOpened},
    volume::HardwareVolumeOffer,
};
use crate::{
    events::log_info,
    format::{
        Access, Capabilities, DeviceQuery, DsdFormat, FixedGain, Followed, HardwareLevel,
        PcmFormat, Representation, VolumeError,
    },
    stream::{Config, Failure, Latency, Opened, Reader, Request, Shared, Sink, VolumeMode, status},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// The most frames one render callback may carry; a device buffer above it fails the open.
const MAXIMUM_FRAMES: u32 = 2048;
/// Wait between owner turns.
const OWNER_POLL: Duration = Duration::from_millis(10);
/// How long a flush waits for the render callback to drop the ring.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// CoreAudio output failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Error {
    /// A device string, buffer size or callback state the output cannot accept.
    InvalidInput,
    /// The stream cannot be acquired while another holds it.
    Busy,
    /// OSStatus of a CoreAudio call, or -1 for a check of the shim.
    Native(i32),
    /// The render callback failed or panicked.
    Callback,
    /// The device configuration changed under the open stream: rate, formats, buffer size,
    /// latency, streams or hog mode.
    Reconfigured,
    /// Open asked for a rate other than the device's nominal one, in Hz: shared access
    /// plays at that rate only, so that the HAL never resamples.
    NominalRate(u32),
    /// The native stream did not stop or release; the code of the failed step.
    QuiescenceBlocked(i32),
    /// Hardware volume is configured but the device has no usable volume control.
    Volume(VolumeError),
    /// When the frames a render callback took play is unknown: their duration and the
    /// latency add up to a time outside the host clock.
    CompletionUnavailable,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // kAudioHardwareBadDeviceError, '!dev': no device has the UID.
            Self::Native(0x2164_6576) => write!(
                f,
                "CoreAudio: the device is not present; -l lists the output devices"
            ),
            Self::Native(code) => write!(f, "CoreAudio: OSStatus {code}"),
            Self::Reconfigured => write!(f, "CoreAudio: the device configuration changed"),
            Self::NominalRate(hz) => write!(
                f,
                "CoreAudio: the device runs at {hz} Hz; shared access plays at that rate only, \
                 exclusive access (-a 1) at every rate of the device"
            ),
            _ => write!(f, "CoreAudio: {self:?}"),
        }
    }
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let (code, native) = match error {
            Error::InvalidInput => (status::INVALID, 0),
            Error::Busy => (status::BUSY, 0),
            // Core Audio reopens after any failure of its stream.
            Error::Native(code) => (status::LOST, code),
            Error::Callback | Error::Reconfigured => (status::LOST, 0),
            Error::NominalRate(_) => (status::REFUSED, 0),
            Error::QuiescenceBlocked(code) => (status::LOST, code),
            Error::Volume(VolumeError::Unavailable) => (status::VOLUME, 0),
            Error::Volume(_) => (status::NATIVE, 0),
            Error::CompletionUnavailable => (status::COMPLETION, 0),
        };
        Failure::new(code, native, error.to_string())
    }
}

/// Output devices as `(UID, name)`.
pub(crate) fn list_devices() -> Result<Vec<(String, String)>, Error> {
    sys::devices()
}

/// The PCM sample a stream representation carries on the device.
fn carrier(representation: Representation) -> Result<PcmFormat, Error> {
    match representation {
        Representation::Pcm(format) => Ok(format),
        Representation::Dsd(DsdFormat::DopS32LeftLe) => Ok(PcmFormat::S32Le),
        Representation::Dsd(DsdFormat::Dop24In32Le) => Ok(PcmFormat::S24In32Le),
        Representation::Dsd(_) => Err(Error::InvalidInput),
    }
}

/// What the device of `config` takes in stereo, found as R2 does: a stream of the access of
/// `config` opened at each standard rate and closed without starting, with the DoP that
/// exclusive access can carry. Exclusive access holds the device and sets its rate only
/// while each open lasts. CoreAudio has no native DSD.
pub(crate) fn query_device(config: &Config) -> Result<DeviceQuery, Error> {
    let (uid, name) = sys::query(config.device.as_deref())?;
    // Dropping the stream closes it, and restores the format, rate and hog mode an
    // exclusive open changed. An open reads the volume the device offers.
    let hardware_volume = std::cell::Cell::new(false);
    let taken = |rate, dop| {
        let (_stream, opened) =
            sys::Stream::open(Some(&uid), rate, dop, config.access, MAXIMUM_FRAMES);
        let opened = opened?;
        hardware_volume
            .set(hardware_volume.get() || opened.volume != HardwareVolumeOffer::Unavailable);
        carrier(opened.representation)
    };
    let pcm = super::opened_rates(Some(config.access), |rate| taken(rate, false))?;
    // DoP switches the stream to another format, which may not open where PCM does: with
    // -D it is opened at each rate.
    let dop = match (config.access, config.dsd.is_some()) {
        (Access::Shared, _) => Vec::new(),
        (Access::Exclusive, true) => super::opened_dop(&pcm, |rate| taken(rate, true)),
        (Access::Exclusive, false) => super::dop_over(&pcm),
    };
    Ok(DeviceQuery {
        id: Some(uid),
        name: Some(name),
        capabilities: Capabilities {
            pcm,
            native_dsd: Vec::new(),
            dop,
        },
        hardware_volume: hardware_volume.get(),
        hardware_volume_min_db: None,
        hardware_volume_max_db: None,
    })
}

/// Opens the device of `config` for `request`: 32-bit integer PCM, or DoP in the container
/// the device takes, which the ring then holds whatever DoP format the request named.
pub(crate) fn open(config: &Config, request: Request) -> Result<Box<dyn Sink>, Failure> {
    let dop = match request.representation {
        None | Some(Representation::Pcm(PcmFormat::S32Le)) if request.pcm => false,
        Some(Representation::Dsd(format)) if format.marker_offset().is_some() => true,
        Some(Representation::Pcm(_)) => {
            return Err(Failure::new(
                status::REFUSED,
                0,
                "CoreAudio plays 32-bit integer PCM only",
            ));
        }
        _ => {
            return Err(Failure::new(
                status::REFUSED,
                0,
                "CoreAudio has no native DSD; DSD plays as DoP",
            ));
        }
    };
    let (stream, opened) = sys::Stream::open(
        config.device.as_deref(),
        request.rate,
        dop,
        config.access,
        MAXIMUM_FRAMES,
    );
    let opened = opened?;
    if config.volume == VolumeMode::Hardware && opened.volume == HardwareVolumeOffer::Unavailable {
        return Err(Error::Volume(VolumeError::Unavailable).into());
    }
    log_info!(
        "opened device {} at {} latency {} ms",
        opened.device,
        request.rate,
        opened.latency.map_or(0, |s| (s * 1000.0) as u32)
    );
    Ok(Box::new(CoreAudio {
        stream,
        opened,
        access: config.access,
        volume: config.volume,
        shared: None,
    }))
}

/// An open CoreAudio stream as its owner thread drives it.
struct CoreAudio {
    stream: sys::Stream,
    opened: StreamOpened,
    access: Access,
    volume: VolumeMode,
    /// The ring, from `start`.
    shared: Option<Arc<Shared>>,
}
impl CoreAudio {
    /// Checks the stream for faults and publishes the latency the device reports when it
    /// changes.
    fn poll(&mut self) -> Result<(), Failure> {
        if let Some(latency) = self.stream.poll()? {
            self.opened.latency = Some(latency);
            if let Some(shared) = &self.shared {
                shared.set_latency(Latency {
                    seconds: Some(latency),
                    frames: 0,
                });
            }
        }
        Ok(())
    }
}
impl Sink for CoreAudio {
    fn opened(&self) -> Opened {
        let frames = u64::from(self.opened.maximum_frames);
        let physical = self.opened.physical_rate;
        Opened {
            representation: self.opened.representation,
            access: self.access,
            direct: false,
            physical_rate: (physical.is_finite() && physical > 0.0)
                .then(|| physical.round() as u32),
            hardware_volume: self.volume == VolumeMode::Hardware,
            buffer_frames: frames,
            period_frames: frames,
            latency: Latency {
                seconds: self.opened.latency,
                frames: 0,
            },
        }
    }
    fn start(&mut self, shared: Arc<Shared>) -> Result<(), Failure> {
        self.stream.start(Reader::new(shared.clone()))?;
        self.shared = Some(shared);
        Ok(())
    }
    fn turn(&mut self) -> Result<bool, Failure> {
        self.poll()?;
        Ok(false)
    }
    fn idle(&self) -> Duration {
        OWNER_POLL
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
                    "CoreAudio: the render callback did not run",
                ));
            }
            std::thread::park_timeout(Duration::from_millis(1));
        }
        Ok(())
    }
    /// The ring is empty and the frames taken have played by the time the device gives.
    fn drained(&mut self) -> Result<bool, Failure> {
        self.poll()?;
        if self.shared.as_ref().is_some_and(|s| s.queued() > 0) {
            return Ok(false);
        }
        Ok(self.stream.completed()?)
    }
    fn set_volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<Option<HardwareLevel>, VolumeError> {
        if self.volume != VolumeMode::Hardware {
            return Err(VolumeError::Unavailable);
        }
        sys::set_device_volume(self.opened.device, self.opened.volume, left, right)
    }
    fn read_volume(&mut self) -> Result<Option<Followed>, VolumeError> {
        Err(VolumeError::Unavailable)
    }
}

/// CoreAudio on a real macOS device: the query by shared opens, the open by UID, and a
/// running stream of silence. Each runs in a child process that a watchdog ends.
#[cfg(test)]
mod tests {
    use super::{open, query_device};
    use crate::{
        format::{Access, DeviceQuery, PcmFormat, Representation},
        stream::{AlsaBuffer, AlsaIo, AlsaPeriod, Backend, Config, Output, Request, VolumeMode},
    };
    use std::{
        process::Command,
        time::{Duration, Instant},
    };

    fn config(device: Option<String>) -> Config {
        Config {
            backend: Backend::CoreAudio,
            device,
            access: Access::Shared,
            volume: VolumeMode::Fixed,
            pcm: None,
            dsd: None,
            priority: 45,
            alsa_buffer: AlsaBuffer::Milliseconds(40),
            alsa_period: AlsaPeriod::Count(4),
            alsa_io: AlsaIo::Auto,
            alsa_double_open: false,
            alsa_pcm_bridge: false,
            mixer: None,
            oss_buffer_ms: 40,
            latency: None,
            android_test_file: false,
        }
    }

    /// The default device as shared opens find it.
    fn default_query() -> DeviceQuery {
        let query = query_device(&config(None)).unwrap();
        assert!(query.id.as_ref().is_some_and(|id| !id.is_empty()));
        assert!(
            query
                .capabilities
                .pcm
                .iter()
                .all(|s| s.access == Some(Access::Shared))
        );
        query
    }

    /// The rate the device plays now, the only one shared access opens at.
    fn shared_rate(query: &DeviceQuery) -> u32 {
        query.capabilities.pcm[0].rates_hz[0]
    }

    /// Runs the test `name` again in a child process with `variable` set, which runs `body`,
    /// and fails if the child fails or outlives 30 seconds.
    fn watchdog(name: &str, variable: &str, body: impl FnOnce()) {
        if std::env::var_os(variable).is_some() {
            body();
            return;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                name,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(variable, "1")
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{name} child failed: {status}");
                return;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{name} watchdog expired");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "requires a real CoreAudio output device; opens it without starting"]
    fn coreaudio_query_default_and_uid_are_equivalent() {
        watchdog(
            "output::coreaudio::tests::coreaudio_query_default_and_uid_are_equivalent",
            "COREAUDIO_NATIVE_CHILD",
            || {
                let default = default_query();
                eprintln!("CoreAudio query default: {default:?}");
                let by_uid = query_device(&config(default.id.clone())).unwrap();
                assert_eq!(by_uid.id, default.id);
                assert_eq!(by_uid.name, default.name);
                assert_eq!(by_uid.capabilities, default.capabilities);
            },
        );
    }

    #[test]
    #[ignore = "requires a real CoreAudio output device; opens without starting audio"]
    fn coreaudio_open_same_uid_without_start() {
        watchdog(
            "output::coreaudio::tests::coreaudio_open_same_uid_without_start",
            "COREAUDIO_NATIVE_OPEN_CHILD",
            || {
                let query = default_query();
                let sink = open(
                    &config(query.id.clone()),
                    Request {
                        rate: shared_rate(&query),
                        pcm: true,
                        representation: None,
                        ring_frames: 0,
                    },
                )
                .unwrap();
                let opened = sink.opened();
                assert_eq!(opened.representation, Representation::Pcm(PcmFormat::S32Le));
                assert_eq!(opened.access, Access::Shared);
                assert!(opened.buffer_frames > 0 && opened.physical_rate.is_some_and(|r| r > 0));
                assert!(!opened.hardware_volume);
            },
        );
    }

    #[test]
    #[ignore = "requires a real CoreAudio output device; plays silence"]
    fn coreaudio_real_running_silence_callback_lifecycle() {
        watchdog(
            "output::coreaudio::tests::coreaudio_real_running_silence_callback_lifecycle",
            "COREAUDIO_NATIVE_CALLBACK_CHILD",
            || {
                let query = default_query();
                let config = config(query.id.clone());
                let request = Request {
                    rate: shared_rate(&query),
                    pcm: true,
                    representation: None,
                    ring_frames: 4096,
                };
                let output = Output::open(request, move || open(&config, request)).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while output
                    .shared()
                    .status()
                    .position
                    .presented
                    .is_none_or(|p| p == 0)
                {
                    assert!(Instant::now() < deadline, "the stream presented nothing");
                    std::thread::sleep(Duration::from_millis(10));
                }
                let status = output.shared().status();
                assert!(status.silence > 0 && status.underruns == 0 && status.lost == 0);
                assert!(matches!(
                    output.ask(crate::stream::Command::Flush),
                    crate::stream::Reply::Done(Ok(()))
                ));
                let deadline = Instant::now() + Duration::from_secs(2);
                while !matches!(
                    output.ask(crate::stream::Command::Drained),
                    crate::stream::Reply::Drained(Ok(true))
                ) {
                    assert!(Instant::now() < deadline, "the stream did not drain");
                    std::thread::sleep(Duration::from_millis(10));
                }
                output.close();
            },
        );
    }
}
