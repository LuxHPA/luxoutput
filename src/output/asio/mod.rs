// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! ASIO output on Windows, behind the `asio` feature. The owner thread enters a COM
//! apartment and loads the driver there; the driver's buffer callback empties the ring.
//! Hardware volume goes through a WASAPI endpoint of the same DAC, named by `-V`.
mod device;
mod stream;
mod sys;
pub(crate) use device::query_device;

use super::{volume::EndpointChoiceError, wasapi};
use crate::{
    format::VolumeError,
    stream::{Failure, Request, Sink, status},
};

/// ASIO output failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Error {
    InvalidInput,
    Unsupported,
    /// Win32 or COM error code, or a fault code posted by the shim.
    Native(i32),
    /// The driver did not start.
    Callback,
    /// The driver gave no position for the content taken: when it plays out is unknown.
    CompletionUnavailable,
    /// The driver does not open: COM creation, init, format, rate or buffer.
    Open(i32),
    /// Stop, DisposeBuffers or the final Release failed. The driver is still released.
    Teardown(i32),
    /// Hardware volume through the chosen WASAPI endpoint failed.
    Volume(VolumeError),
    /// The hardware volume endpoint could not be chosen.
    VolumeEndpoint(EndpointChoiceError),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const PREFIX: &str = "ASIO hardware volume (-V)";
        match self {
            Self::VolumeEndpoint(EndpointChoiceError::NotFound) => write!(
                f,
                "{PREFIX}: no active WASAPI render endpoint has this ID or name; \
                 -L lists the usable ones"
            ),
            Self::VolumeEndpoint(EndpointChoiceError::Ambiguous) => write!(
                f,
                "{PREFIX}: several active WASAPI render endpoints have this name; \
                 use the endpoint ID shown by -L"
            ),
            Self::Volume(VolumeError::Unavailable) => write!(
                f,
                "{PREFIX}: the WASAPI endpoint has no hardware volume control"
            ),
            Self::Volume(VolumeError::Range) => write!(
                f,
                "{PREFIX}: the WASAPI endpoint reports an invalid volume range"
            ),
            Self::Volume(VolumeError::Readback) => write!(
                f,
                "{PREFIX}: the WASAPI endpoint level cannot be read back within its range"
            ),
            Self::Open(code) => write!(
                f,
                "ASIO: the driver did not open with this format and rate (code {code})"
            ),
            Self::Teardown(code) => write!(
                f,
                "ASIO: the driver failed to stop or dispose its buffers (code {code}); \
                 it was released and the next open loads it again"
            ),
            _ => write!(f, "ASIO: {self:?}"),
        }
    }
}
impl From<wasapi::Error> for Error {
    fn from(e: wasapi::Error) -> Self {
        match e {
            wasapi::Error::Volume(v) => Self::Volume(v),
            wasapi::Error::Endpoint(c) => Self::VolumeEndpoint(c),
            wasapi::Error::Native(code) => Self::Native(code),
            _ => Self::InvalidInput,
        }
    }
}
impl std::error::Error for Error {}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let (code, native) = match error {
            Error::InvalidInput | Error::VolumeEndpoint(_) => (status::INVALID, 0),
            Error::Unsupported | Error::Open(_) => (status::REFUSED, 0),
            // ASIO reopens after any failure of its stream.
            Error::Native(code) => (status::LOST, code),
            Error::Callback => (status::LOST, 0),
            Error::CompletionUnavailable => (status::COMPLETION, 0),
            Error::Teardown(code) => (status::LOST, code),
            Error::Volume(VolumeError::Unavailable) => (status::VOLUME, 0),
            Error::Volume(_) => (status::NATIVE, 0),
        };
        Failure::new(code, native, error.to_string())
    }
}

/// Installed ASIO drivers as `(CLSID, description)`.
pub(crate) fn list_devices() -> Result<Vec<(String, String)>, Error> {
    sys::list_devices()
}

/// Loads the driver of `config` for `request` on the calling thread, which becomes the
/// owner of the stream: PCM, or DSD as DoP or natively as the format of the request says.
/// The driver chooses the sample type, which the ring then holds; a PCM format the request
/// names that the driver does not take refuses the open.
pub(crate) fn open(
    config: &crate::stream::Config,
    request: Request,
) -> Result<Box<dyn Sink>, Failure> {
    Ok(Box::new(stream::Asio::open(config, request)?))
}

#[cfg(test)]
mod tests {
    use super::{device::Config, list_devices};
    use crate::{
        format::{Access, BitstreamMode, DsdFormat},
        stream::{AlsaBuffer, AlsaIo, AlsaPeriod, Backend, Mixer, VolumeMode},
    };
    use std::time::Duration;

    const CLSID: &str = "{12345678-1234-1234-1234-123456789abc}";

    fn config() -> crate::stream::Config {
        crate::stream::Config {
            backend: Backend::Asio,
            device: Some(CLSID.to_owned()),
            access: Access::Exclusive,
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

    #[test]
    fn config_keeps_the_driver_dsd_mode_and_latency() {
        let dop = Config::new(&config()).unwrap();
        assert_eq!(dop.clsid, CLSID);
        assert_eq!(dop.dsd_mode, BitstreamMode::Dop);
        let mut c = config();
        c.dsd = Some(DsdFormat::U32Be);
        c.latency = Some(Duration::from_millis(40));
        let native = Config::new(&c).unwrap();
        assert_eq!(native.dsd_mode, BitstreamMode::Native32);
        assert_eq!(native.latency, Duration::from_millis(40));
    }

    #[test]
    fn hardware_volume_goes_with_a_volume_endpoint() {
        let mut c = config();
        c.volume = VolumeMode::Hardware;
        assert!(Config::new(&c).is_err());
        c.mixer = Some(Mixer {
            name: "Speakers (USB DAC)".to_owned(),
            index: 0,
        });
        assert_eq!(
            Config::new(&c).unwrap().volume_endpoint.as_deref(),
            Some("Speakers (USB DAC)")
        );
        c.mixer = Some(Mixer {
            name: String::new(),
            index: 0,
        });
        assert!(Config::new(&c).is_err());
        c.volume = VolumeMode::Fixed;
        c.mixer = Some(Mixer {
            name: "Speakers".to_owned(),
            index: 0,
        });
        assert!(Config::new(&c).is_err());
    }

    #[test]
    fn config_refuses_a_malformed_clsid() {
        for device in ["", "USB DAC", "{12345678-1234-1234-1234-123456789abg}"] {
            let mut c = config();
            c.device = Some(device.to_owned());
            assert!(Config::new(&c).is_err());
        }
    }

    /// The installed drivers as `-l` lists them, read from the registry.
    #[test]
    fn installed_drivers_list_with_clsid_and_name() {
        for (clsid, name) in list_devices().unwrap() {
            assert!(super::device::valid_clsid(&clsid));
            println!("{clsid}\t{name}");
        }
    }
}
