// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! WASAPI output on Windows. The owner thread enters a single-threaded COM apartment,
//! opens the render stream there and, turn by turn, writes the frames of the ring into the
//! render buffer, silence when the ring is empty. Shared streams wait on the audio event;
//! exclusive streams poll at half their buffer.
mod device;
mod stream;
mod sys;
#[cfg(feature = "asio")]
pub(crate) use device::Target;
pub(crate) use device::query_device;
#[cfg(feature = "asio")]
pub(crate) use sys::{EndpointVolume, Signal};

use crate::{
    format::VolumeError,
    stream::{Failure, Request, Sink, status},
};

/// WASAPI output failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Error {
    InvalidInput,
    /// HRESULT of a Win32 or COM call.
    Native(i32),
    /// A shared stream asked for a rate other than the engine's mix rate, in
    /// Hz: shared access plays at that rate only.
    MixRate(u32),
    /// The thread's message loop received `WM_QUIT`.
    MessageQuit,
    Volume(VolumeError),
    #[cfg(feature = "asio")]
    Endpoint(super::volume::EndpointChoiceError),
    /// `QueryPerformanceCounter` gave a value that does not convert to 100 ns.
    Clock,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(feature = "asio")]
        use super::volume::EndpointChoiceError;
        const VOLUME: &str = "WASAPI hardware volume (-g hardware)";
        match self {
            Self::InvalidInput => write!(
                f,
                "WASAPI: an invalid request, or a value from the endpoint out of its range"
            ),
            Self::Native(code) => {
                use windows::Win32::Media::Audio::*;
                macro_rules! named {
                    ($($name:ident),+ $(,)?) => {
                        [$(($name, stringify!($name))),+]
                    };
                }
                // The AUDCLNT codes have no system message: their name stands in for it.
                let hresult = windows::core::HRESULT(*code);
                let text = named![
                    AUDCLNT_E_ALREADY_INITIALIZED,
                    AUDCLNT_E_BUFDURATION_PERIOD_NOT_EQUAL,
                    AUDCLNT_E_BUFFER_ERROR,
                    AUDCLNT_E_BUFFER_OPERATION_PENDING,
                    AUDCLNT_E_BUFFER_SIZE_ERROR,
                    AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED,
                    AUDCLNT_E_BUFFER_TOO_LARGE,
                    AUDCLNT_E_CPUUSAGE_EXCEEDED,
                    AUDCLNT_E_DEVICE_INVALIDATED,
                    AUDCLNT_E_DEVICE_IN_USE,
                    AUDCLNT_E_EFFECT_NOT_AVAILABLE,
                    AUDCLNT_E_EFFECT_STATE_READ_ONLY,
                    AUDCLNT_E_ENDPOINT_CREATE_FAILED,
                    AUDCLNT_E_ENDPOINT_OFFLOAD_NOT_CAPABLE,
                    AUDCLNT_E_ENGINE_FORMAT_LOCKED,
                    AUDCLNT_E_ENGINE_PERIODICITY_LOCKED,
                    AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED,
                    AUDCLNT_E_EVENTHANDLE_NOT_SET,
                    AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
                    AUDCLNT_E_EXCLUSIVE_MODE_ONLY,
                    AUDCLNT_E_HEADTRACKING_ENABLED,
                    AUDCLNT_E_HEADTRACKING_UNSUPPORTED,
                    AUDCLNT_E_INCORRECT_BUFFER_SIZE,
                    AUDCLNT_E_INVALID_DEVICE_PERIOD,
                    AUDCLNT_E_INVALID_SIZE,
                    AUDCLNT_E_INVALID_STREAM_FLAG,
                    AUDCLNT_E_NONOFFLOAD_MODE_ONLY,
                    AUDCLNT_E_NOT_INITIALIZED,
                    AUDCLNT_E_NOT_STOPPED,
                    AUDCLNT_E_OFFLOAD_MODE_ONLY,
                    AUDCLNT_E_OUT_OF_OFFLOAD_RESOURCES,
                    AUDCLNT_E_OUT_OF_ORDER,
                    AUDCLNT_E_RAW_MODE_UNSUPPORTED,
                    AUDCLNT_E_RESOURCES_INVALIDATED,
                    AUDCLNT_E_SERVICE_NOT_RUNNING,
                    AUDCLNT_E_THREAD_NOT_REGISTERED,
                    AUDCLNT_E_UNSUPPORTED_FORMAT,
                    AUDCLNT_E_WRONG_ENDPOINT_TYPE,
                ]
                .into_iter()
                .find(|(known, _)| *known == hresult)
                .map_or_else(|| hresult.message(), |(_, name)| name.to_owned());
                write!(f, "WASAPI: {text} (0x{:08X})", *code as u32)
            }
            Self::MixRate(hz) => write!(
                f,
                "WASAPI: the device mixes at {hz} Hz; shared access plays at that rate only, \
                 exclusive access (-a :1) at every rate of the device"
            ),
            Self::MessageQuit => write!(f, "WASAPI: the output thread received WM_QUIT"),
            Self::Volume(VolumeError::Unavailable) => write!(
                f,
                "{VOLUME}: the WASAPI endpoint has no hardware volume control"
            ),
            Self::Volume(VolumeError::Range) => write!(
                f,
                "{VOLUME}: the WASAPI endpoint reports an invalid volume range"
            ),
            Self::Volume(VolumeError::Readback) => write!(
                f,
                "{VOLUME}: the WASAPI endpoint level cannot be read back within its range"
            ),
            Self::Volume(VolumeError::Native) => {
                write!(f, "{VOLUME}: the WASAPI endpoint refused a volume call")
            }
            Self::Volume(error @ VolumeError::Negative) => write!(
                f,
                "{VOLUME}: the requested level does not map onto the endpoint ({error:?})"
            ),
            #[cfg(feature = "asio")]
            Self::Endpoint(EndpointChoiceError::NotFound) => write!(
                f,
                "WASAPI: no active render endpoint has this ID or name; -L lists them"
            ),
            #[cfg(feature = "asio")]
            Self::Endpoint(EndpointChoiceError::Ambiguous) => write!(
                f,
                "WASAPI: several active render endpoints have this name; \
                 use the endpoint ID shown by -L"
            ),
            Self::Clock => write!(f, "WASAPI: QueryPerformanceCounter gave an unusable value"),
        }
    }
}
impl std::error::Error for Error {}
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_IN_USE;
        let (code, native) = match error {
            Error::InvalidInput => (status::INVALID, 0),
            Error::Native(code) if code == AUDCLNT_E_DEVICE_IN_USE.0 => (status::BUSY, code),
            // WASAPI reopens after any failure of its stream.
            Error::Native(code) => (status::LOST, code),
            Error::MixRate(_) => (status::REFUSED, 0),
            Error::MessageQuit | Error::Clock => (status::LOST, 0),
            Error::Volume(VolumeError::Unavailable) => (status::VOLUME, 0),
            Error::Volume(_) => (status::NATIVE, 0),
            #[cfg(feature = "asio")]
            Error::Endpoint(_) => (status::INVALID, 0),
        };
        Failure::new(code, native, error.to_string())
    }
}

/// Active render endpoints as `(ID, name)`, in a COM apartment of this call.
pub(crate) fn list_devices() -> Result<Vec<(String, String)>, Error> {
    let apartment = sys::Apartment::new()?;
    sys::list_named(&apartment)
}
/// Active render endpoints with a qualified hardware volume, as (ID, name).
/// Read-only: no stream opened, no level changed.
#[cfg(feature = "asio")]
pub(crate) fn list_volume_endpoints() -> Result<Vec<(String, String)>, Error> {
    let apartment = sys::Apartment::new()?;
    Ok(sys::list_named(&apartment)?
        .into_iter()
        .filter(|(id, _)| EndpointVolume::open(&Target::Id(id.clone())).is_ok())
        .collect())
}
/// Resolves an ID or name to the ID of an active render endpoint with a qualified
/// hardware volume.
#[cfg(feature = "asio")]
pub(crate) fn resolve_volume_endpoint(selector: &str) -> Result<String, Error> {
    let apartment = sys::Apartment::new()?;
    let endpoints = sys::list_named(&apartment)?;
    let id = super::volume::choose_endpoint(&endpoints, selector)
        .map_err(Error::Endpoint)?
        .to_owned();
    EndpointVolume::open(&Target::Id(id.clone()))?;
    Ok(id)
}

/// Opens the endpoint of `config` for `request` on the calling thread, which becomes the
/// owner of the stream.
pub(crate) fn open(
    config: &crate::stream::Config,
    request: Request,
) -> Result<Box<dyn Sink>, Failure> {
    Ok(Box::new(stream::Wasapi::open(config, request)?))
}

#[cfg(test)]
mod tests {
    use super::{device::Config, list_devices};
    use crate::{
        format::{Access, DsdFormat, PcmFormat},
        stream::{AlsaBuffer, AlsaIo, AlsaPeriod, Backend, VolumeMode},
    };
    use std::time::Duration;

    fn config() -> crate::stream::Config {
        crate::stream::Config {
            backend: Backend::Wasapi,
            device: Some("endpoint-id".to_owned()),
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
    fn config_keeps_the_formats_and_latency_of_wasapi() {
        let mut c = config();
        c.pcm = Some(PcmFormat::S24PackedLe);
        c.latency = Some(Duration::from_millis(10));
        c.dsd = Some(DsdFormat::DopPacked24Le);
        let wasapi = Config::new(&c).unwrap();
        assert_eq!(wasapi.pcm, Some(PcmFormat::S24PackedLe));
        assert_eq!(wasapi.latency, Duration::from_millis(10));
        assert_eq!(wasapi.dop, DsdFormat::DopPacked24Le);
        assert_eq!(Config::new(&config()).unwrap().dop, DsdFormat::DopS32LeftLe);
    }

    #[test]
    fn config_refuses_what_wasapi_does_not_play() {
        for change in [
            |c: &mut crate::stream::Config| c.pcm = Some(PcmFormat::S24In32Le),
            |c: &mut crate::stream::Config| c.dsd = Some(DsdFormat::U32Be),
            |c: &mut crate::stream::Config| c.device = Some(String::new()),
            |c: &mut crate::stream::Config| c.latency = Some(Duration::MAX),
        ] {
            let mut c = config();
            change(&mut c);
            assert!(Config::new(&c).is_err());
        }
    }

    /// The render endpoints as `-l` lists them; read-only.
    #[test]
    fn active_render_endpoints_list_with_id_and_name() {
        for (id, name) in list_devices().unwrap() {
            assert!(!id.is_empty());
            println!("{id}\t{name}");
        }
    }
}
