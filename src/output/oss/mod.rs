// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! OSS output through sound(4) on FreeBSD. The owner thread of the output holds the
//! `/dev/dsp` descriptor and moves the ring to it.
//!
//! # Channel chain
//!
//! With `dev.pcm.N.bitperfect=1` and `dev.pcm.N.play.vchans=0` the channel chain is
//! `feeder_root -> {hardware}`, with no format, rate, matrix, EQ or volume feeder. The output
//! reads both sysctls at every open and reports the endpoint as direct hardware only when both
//! hold.
//!
//! `play.vchans=0` alone makes the device exclusive: a second open fails with `EBUSY`,
//! whatever `bitperfect` says. The open reports the access from it: `exclusive` with
//! `play.vchans=0`, `shared` otherwise, also with shared access requested. A device already
//! open elsewhere is reported as busy (`EBUSY`). Exclusive access (`-a ::1`) or DoP without
//! the two sysctls fails with a message naming both.
//!
//! Without them the endpoint is a plugin, like an ALSA plugin PCM. With `play.vchans=1` the
//! channel is a virtual channel: after `COOKEDMODE(0)` it accepts only the vchan format and
//! rate (`dev.pcm.N.play.vchanformat`, `vchanrate`), so the read offers that single PCM
//! combination; an open at another rate fails naming `play.vchanrate`. With `play.vchans=0`
//! and `bitperfect=0` the primary channel keeps `feeder_volume`. Both cases reject DoP and
//! exclusive access.
//!
//! # Open and streaming
//!
//! Open is `O_WRONLY|O_NONBLOCK`, `COOKEDMODE(0)` (result ignored), `GETFMTS`, `SETFMT`,
//! `CHANNELS(2)`, `SPEED`, `SETFRAGMENT`, `GETOSPACE`. `SETFMT` and `SPEED` silently apply
//! the nearest supported value, so every value is read back and any difference rejects the
//! combination. The device read opens the device once, sets each format in turn on that
//! descriptor, tries every standard rate with `SPEED` and offers only exact results.
//!
//! Writes are bounded by the `GETOSPACE` free space in whole frames. Flush and close issue
//! `SNDCTL_DSP_HALT` first, which discards the queued audio. A drain stops writing silence
//! and waits without blocking until the ring is empty and `GETODELAY` is down to two owner
//! polls (20 ms of audio), as long as the caller asks, then `SNDCTL_DSP_SYNC` plays that
//! remainder and the hardware buffer before the device closes for the new format; a flush
//! during that wait halts the queue. `EBADF` or `ENXIO` from `GETOSPACE` or a write (for
//! example after `usbconfig reset`) loses the output.
//!
//! Presentation is estimated as written frames minus `SNDCTL_DSP_GETODELAY`, as R2 and ALSA
//! do with the PCM delay. `GETODELAY` counts the channel's software buffer and moves by one
//! hardware block per interrupt; the hardware buffer and, for USB, the transfers in flight
//! (`hw.usb.uaudio.buffer_ms`, 1-8 ms) are outside it.
mod device;
mod stream;
use super::oss_sys as sys;
use crate::{
    events::log_info,
    format::{Representation, VolumeError},
    stream::{Config, Failure, Request, Sink, VolumeMode, status},
};
pub(crate) use device::query_device;

/// OSS output failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Error {
    InvalidInput,
    /// errno code.
    Native(i32),
    /// SETFMT, CHANNELS or SPEED applied a value other than the requested one.
    Rejected,
    /// Bitstream or exclusive access without bitperfect=1 and play.vchans=0 on the unit.
    NotBitPerfect {
        unit: u32,
    },
    /// A shared channel asked for a rate other than play.vchanrate, in Hz:
    /// virtual channels play at that rate only.
    VchanRate(u32),
    /// A write accepted a byte count that is not a whole number of frames.
    PartialFrame,
    /// Hardware volume was asked for and the unit has no qualified control.
    Volume(VolumeError),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Native(libc::EBUSY) => {
                write!(f, "OSS: device busy, another process has it open (EBUSY)")
            }
            Self::Native(e) => write!(f, "OSS: {}", std::io::Error::from_raw_os_error(*e)),
            Self::NotBitPerfect { unit } => write!(
                f,
                "OSS: exclusive access and DoP require sysctl dev.pcm.{unit}.bitperfect=1 and dev.pcm.{unit}.play.vchans=0"
            ),
            Self::VchanRate(hz) => write!(
                f,
                "OSS: the virtual channels mix at {hz} Hz (play.vchanrate); shared access plays at that rate only"
            ),
            Self::Rejected => write!(
                f,
                "OSS: no candidate rate opened exactly in a supported format"
            ),
            Self::Volume(e) => write!(
                f,
                "OSS: hardware volume needs a uaudio(4) Feature Unit under the pcm channel ({e:?})"
            ),
            other => write!(f, "OSS: {other:?}"),
        }
    }
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let (code, native) = match error {
            Error::InvalidInput => (status::INVALID, 0),
            Error::Native(libc::EBUSY) => (status::BUSY, libc::EBUSY),
            // dsp.c answers EBADF for an unregistered softc, devfs ENXIO for a destroyed cdev:
            // the device is gone and may come back.
            Error::Native(code) if code == libc::EBADF || code == libc::ENXIO => {
                (status::LOST, code)
            }
            Error::Native(code) => (status::NATIVE, code),
            Error::Rejected | Error::NotBitPerfect { .. } | Error::VchanRate(_) => {
                (status::REFUSED, 0)
            }
            Error::PartialFrame => (status::NATIVE, 0),
            Error::Volume(VolumeError::Unavailable) => (status::VOLUME, 0),
            Error::Volume(_) => (status::NATIVE, 0),
        };
        Failure::new(code, native, error.to_string())
    }
}

/// The playback units of /dev/sndstat, as (/dev/dspN, description).
pub(crate) fn list_devices() -> Result<Vec<(String, String)>, Failure> {
    let sndstat = std::fs::read_to_string("/dev/sndstat").map_err(|e| {
        Failure::new(
            status::NATIVE,
            e.raw_os_error().unwrap_or(0),
            format!("/dev/sndstat: {e}"),
        )
    })?;
    Ok(sndstat
        .lines()
        .filter_map(|line| {
            let (unit, rest) = line.split_once(": <")?;
            let number = unit.strip_prefix("pcm")?;
            if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let (name, caps) = rest.split_once('>')?;
            caps.contains("play")
                .then(|| (format!("/dev/dsp{number}"), name.to_owned()))
        })
        .collect())
}

/// Opens the unit of `config` for `request`: PCM in the format the request names, or the
/// first of S32, packed S24 and S16 little-endian that opens exactly; DSD as DoP in the 32 or
/// packed 24-bit container that opens, which the ring then holds whatever DoP format the
/// request named. The mixer comes first in hardware mode: its pcm write must not reach the
/// software volume of an open playback channel.
pub(crate) fn open(config: &Config, request: Request) -> Result<Box<dyn Sink>, Failure> {
    if matches!(request.representation, Some(Representation::Dsd(f)) if f.marker_offset().is_none())
    {
        return Err(Failure::new(
            status::REFUSED,
            0,
            "OSS has no native DSD; DSD plays as DoP",
        ));
    }
    log_info!("opening device at: {}", request.rate);
    let hardware = if config.volume == VolumeMode::Hardware {
        Some(device::HardwareVolume::open(config).map_err(Error::Volume)?)
    } else {
        None
    };
    let device = device::Device::open(config, request)?;
    let opened = device.opened;
    log_info!(
        "opened device {} using format: {:?} sample rate: {}",
        device.path,
        opened.representation,
        request.rate
    );
    log_info!(
        "buffer: {} -> buffer size: {} period size: {}",
        config.oss_buffer_ms,
        opened.buffer_frames,
        opened.period_frames
    );
    Ok(Box::new(stream::Stream::new(
        device,
        request.rate,
        hardware,
    )?))
}

#[cfg(test)]
mod tests {
    use super::Error;
    use crate::stream::{Failure, status};

    #[test]
    fn only_a_vanished_device_loses_the_output_for_a_reopen() {
        for (code, expected) in [
            (libc::EBADF, status::LOST),
            (libc::ENXIO, status::LOST),
            (libc::EIO, status::NATIVE),
        ] {
            assert_eq!(Failure::from(Error::Native(code)).status, expected);
        }
        assert_eq!(Failure::from(Error::PartialFrame).status, status::NATIVE);
    }
}
