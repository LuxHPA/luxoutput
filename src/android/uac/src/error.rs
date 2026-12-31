// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Errors of the driver.

use std::fmt;
use std::io;

/// Result of the driver.
pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong.
#[derive(Debug)]
pub enum Error {
    /// The device is gone: it was unplugged, reset, deauthorized or its port
    /// disabled.
    DeviceLost,
    /// The descriptors are malformed.
    Descriptor(String),
    /// The device has no USB Audio Class playback interface this driver
    /// can drive.
    NotAudio(String),
    /// The device does not offer the requested format.
    Unsupported(String),
    /// The device did not confirm the sample rate it was asked for.
    RateNotConfirmed {
        requested: u32,
        reported: Option<u32>,
    },
    /// The clock of the stream reports that it is not valid.
    ClockInvalid { clock: u8 },
    /// The capture endpoint whose packets pace the stream carries no data.
    CaptureSilent,
    /// A usbfs call failed.
    Io {
        operation: &'static str,
        source: io::Error,
    },
}

impl Error {
    /// Maps a usbfs failure, turning the errors that mean the device is gone
    /// into [`Error::DeviceLost`]: unplugged or its port disabled (`ENODEV`,
    /// `ESHUTDOWN`), or left without a configuration, as a deauthorized
    /// device is (`ESRCH` from an endpoint lookup, `EHOSTUNREACH` from a
    /// request to a device that is no longer configured).
    pub fn io(operation: &'static str, source: io::Error) -> Self {
        use rustix::io::Errno;
        let lost = [
            Errno::NODEV,
            Errno::SHUTDOWN,
            Errno::SRCH,
            Errno::HOSTUNREACH,
        ];
        match source.raw_os_error() {
            Some(code) if lost.iter().any(|errno| errno.raw_os_error() == code) => {
                Error::DeviceLost
            }
            _ => Error::Io { operation, source },
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::DeviceLost => write!(f, "the USB device is gone"),
            Error::Descriptor(detail) => write!(f, "malformed descriptors: {detail}"),
            Error::NotAudio(detail) => write!(f, "not a usable USB audio device: {detail}"),
            Error::Unsupported(detail) => write!(f, "unsupported format: {detail}"),
            Error::RateNotConfirmed {
                requested,
                reported: Some(reported),
            } => {
                write!(
                    f,
                    "the device reports {reported} Hz after being set to {requested} Hz"
                )
            }
            Error::RateNotConfirmed {
                requested,
                reported: None,
            } => {
                write!(
                    f,
                    "the device does not report its rate after being set to {requested} Hz"
                )
            }
            Error::ClockInvalid { clock } => {
                write!(f, "clock {clock} reports that it is not valid")
            }
            Error::CaptureSilent => write!(
                f,
                "the capture endpoint that paces the stream sends no data"
            ),
            Error::Io { operation, source } => write!(f, "{operation}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
