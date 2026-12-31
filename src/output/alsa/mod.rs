// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! ALSA output on Linux. The owner thread holds the PCM and moves the ring to it at each turn;
//! the -V control of the card stays open for the process and the service thread follows it.
pub(crate) mod control;
mod device;
mod stream;
use super::alsa_sys as sys;
use crate::{
    events::log_info,
    format::{Representation, VolumeError},
    stream::{AlsaBuffer, AlsaIo, AlsaPeriod, Config, Failure, Request, Sink, VolumeMode, status},
};
pub(crate) use device::{list_devices, list_mixers, query_device};

/// ALSA output failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Error {
    /// A configuration or representation the output cannot accept.
    InvalidInput,
    /// Negative ALSA or errno code.
    Native(i32),
    /// More recoveries than allowed without a write.
    RecoveryExhausted,
    /// Hardware volume without the `-V` control on the card.
    Volume(VolumeError),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Native(e) if e == -libc::EBUSY => {
                write!(f, "ALSA: device busy, another process has it open (EBUSY)")
            }
            Self::Native(e) if e == -libc::EINVAL => write!(
                f,
                "ALSA: the device refused the requested rate, format or buffer (EINVAL)"
            ),
            Self::Native(e) if e == -libc::ENOENT || e == -libc::ENODEV => write!(
                f,
                "ALSA: the device does not exist ({}); -l lists the output devices",
                if e == -libc::ENOENT {
                    "ENOENT"
                } else {
                    "ENODEV"
                }
            ),
            Self::Native(e) => write!(f, "ALSA: {}", std::io::Error::from_raw_os_error(-e)),
            Self::Volume(_) => write!(
                f,
                "ALSA: the card has no -V control for hardware volume; -L lists its controls"
            ),
            other => write!(f, "ALSA: {other:?}"),
        }
    }
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let (code, native) = match error {
            Error::InvalidInput => (status::INVALID, 0),
            Error::Native(e) if e == -libc::EBUSY => (status::BUSY, e),
            Error::Native(e) if e == -libc::EINVAL || e == -libc::ENOTSUP => (status::REFUSED, e),
            // A disconnected PCM answers -ENODEV; ten failed recovers close and reopen too.
            Error::Native(e) if e == -libc::ENODEV => (status::LOST, e),
            Error::Native(e) => (status::NATIVE, e),
            Error::RecoveryExhausted => (status::LOST, 0),
            Error::Volume(_) => (status::VOLUME, 0),
        };
        Failure::new(code, native, error.to_string())
    }
}

/// Opens the PCM of `config` for `request`: at its rate, in its representation, or for PCM
/// without one in the first format of S32, S24, S24_3 and S16 that opens.
pub(crate) fn open(config: &Config, request: Request) -> Result<Box<dyn Sink>, Failure> {
    sys::route_log();
    let name = device::device_name(config);
    let buffer = match config.alsa_buffer {
        AlsaBuffer::Milliseconds(n) => u64::from(n),
        AlsaBuffer::Frames(n) => n,
    };
    let period = match config.alsa_period {
        AlsaPeriod::Count(n) => u64::from(n),
        AlsaPeriod::Frames(n) => n,
    };
    log_info!("init output");
    log_info!(
        "device : {} requested alsa_buffer: {} alsa_period: {} format: {} mmap: {}",
        name,
        buffer,
        period,
        config
            .pcm
            .map_or("any", |f| device::format_name(Representation::Pcm(f))),
        match config.alsa_io {
            AlsaIo::Auto => "auto",
            AlsaIo::Rw => "0",
            AlsaIo::Mmap => "1",
        }
    );
    log_info!("open output device: {}", name);
    log_info!("opening device at: {}", request.rate);
    if !request.pcm
        && request
            .representation
            .is_none_or(|r| matches!(r, Representation::Pcm(_)))
    {
        return Err(Error::InvalidInput.into());
    }
    let previous = stream::PREVIOUS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let device = device::Device::open(config, request.rate, request.representation, previous)?;
    // Hardware volume plays only through the -V control: without it the DAC would play
    // at full gain.
    if config.volume == VolumeMode::Hardware && !control::CONTROL.attached() {
        return Err(Error::Volume(VolumeError::Unavailable).into());
    }
    let stream = stream::Stream::new(device, config)?;
    stream.device.open_mixers(config);
    let opened = stream.device.opened;
    log_info!(
        "opened device {} using format: {} sample rate: {} mmap: {}",
        name,
        device::format_name(opened.representation),
        opened.rate,
        u8::from(opened.mmap)
    );
    log_info!(
        "buffer: {} period: {} -> buffer size: {} period size: {}",
        buffer,
        period,
        opened.buffer_frames,
        opened.period_frames
    );
    Ok(Box::new(stream))
}

/// ALSA output against the null plugin: the RW and MMAP PCM lifecycle without a DAC, and the
/// open error for an invalid device.
#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::{device, open, stream};
    use crate::{
        format::{Access, PcmFormat, Representation},
        stream::{
            AlsaBuffer, AlsaIo, AlsaPeriod, Backend, Command, Config, Opened, Output, Reply,
            Request, Shared, Sink, VolumeMode, status,
        },
    };
    use std::time::{Duration, Instant};

    const KNOWN_PREFIX: [i32; 2] = [0x0102_0304, -0x1122_3344];

    fn config(device: &str, io: AlsaIo) -> Config {
        Config {
            backend: Backend::Alsa,
            device: Some(device.into()),
            access: Access::Shared,
            volume: VolumeMode::Software,
            pcm: Some(PcmFormat::S32Le),
            dsd: None,
            priority: 45,
            alsa_buffer: AlsaBuffer::Frames(8),
            alsa_period: AlsaPeriod::Frames(2),
            alsa_io: io,
            alsa_double_open: false,
            alsa_pcm_bridge: false,
            mixer: None,
            oss_buffer_ms: 40,
            latency: None,
            android_test_file: false,
        }
    }

    fn request() -> Request {
        Request {
            rate: 48_000,
            pcm: true,
            representation: None,
            ring_frames: 64,
        }
    }

    fn opened(device: &str, io: AlsaIo) -> Output {
        let config = config(device, io);
        Output::open(request(), move || open(&config, request())).unwrap()
    }

    fn assert_opened(opened: Opened) {
        assert_eq!(opened.representation, Representation::Pcm(PcmFormat::S32Le));
        assert_eq!(opened.access, Access::Shared);
        assert!(
            !opened.direct,
            "null must not be reported as physical hardware"
        );
        assert_eq!(opened.physical_rate, None);
        assert!(opened.buffer_frames >= opened.period_frames);
        assert!(!opened.hardware_volume);
    }

    #[test]
    fn null_plugin_runs_rw_and_mmap_pcm_lifecycle_without_dac() {
        for io in [AlsaIo::Rw, AlsaIo::Mmap] {
            let output = opened("null", io);
            assert_opened(output.opened());
            let shared = output.shared().clone();
            let frame = [KNOWN_PREFIX[0].to_le_bytes(), KNOWN_PREFIX[1].to_le_bytes()];
            shared.write(frame.as_flattened());
            shared.set_playing(true);
            let deadline = Instant::now() + Duration::from_secs(5);
            while shared.queued() > 0 || shared.status().position.presented.is_none() {
                assert!(Instant::now() < deadline, "the null PCM took nothing");
                std::thread::sleep(Duration::from_millis(1));
            }
            let status = shared.status();
            assert_eq!(status.lost, status::OK);
            assert!(status.position.presented.is_some_and(|p| p >= 1));
            let deadline = Instant::now() + Duration::from_secs(1);
            while !matches!(output.ask(Command::Drained), Reply::Drained(Ok(true))) {
                assert!(Instant::now() < deadline, "the null PCM did not drain");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(matches!(output.ask(Command::Flush), Reply::Done(Ok(()))));
            output.close();

            let reopened = opened("null", io);
            assert_opened(reopened.opened());
            reopened.close();
        }
    }

    #[test]
    fn the_position_goes_on_from_the_same_count_after_a_recovery() {
        let config = config("null", AlsaIo::Rw);
        for code in [-libc::EPIPE, -libc::ESTRPIPE] {
            let device = device::Device::open(&config, request().rate, None, None).unwrap();
            let mut stream = stream::Stream::new(device, &config).unwrap();
            let shared = Shared::new(stream.opened().representation, 64).unwrap();
            stream.start(shared.clone()).unwrap();
            stream.turn().unwrap();
            let before = shared.status().position.presented.unwrap();
            assert!(before > 0);

            stream.recover(code).unwrap();
            assert_eq!(shared.status().position.presented, Some(before));
            stream.turn().unwrap();
            assert!(shared.status().position.presented.unwrap() > before);

            stream.flush().unwrap();
            assert_eq!(shared.status().position.presented, None);
        }
    }

    #[test]
    fn invalid_device_selection_reports_open_error() {
        let config = config("luxplayer-invalid-null-device", AlsaIo::Rw);
        let failure = Output::open(request(), move || open(&config, request()))
            .err()
            .expect("an invalid device must not open");
        assert_eq!(failure.status, status::NATIVE);
        assert!(failure.native < 0);
    }

    #[test]
    fn a_disconnected_pcm_and_exhausted_recovers_lose_the_output_for_a_reopen() {
        use super::Error;
        use crate::stream::Failure;
        assert_eq!(
            Failure::from(Error::Native(-libc::ENODEV)).status,
            status::LOST
        );
        assert_eq!(Failure::from(Error::RecoveryExhausted).status, status::LOST);
        assert_eq!(
            Failure::from(Error::Native(-libc::EIO)).status,
            status::NATIVE
        );
    }
}
