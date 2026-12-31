// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Win32 and COM calls of the WASAPI output: events, the COM apartment, endpoint
//! enumeration and volume, and the render session. The types holding COM
//! interfaces are neither `Send` nor `Sync`.
#![allow(unsafe_code)]
use super::{Error, device::*};
use crate::{
    events::{Level, enabled, log_error, log_info},
    format::{Access, FixedGain, HardwareLevel, Representation, VolumeError, VolumeWrite},
    output::volume::{
        endpoint_db_scale, endpoint_level, qualify_endpoint_range, qualify_endpoint_readback,
    },
    stream::VolumeMode,
};
use std::{marker::PhantomData, rc::Rc, sync::Arc, time::Duration};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, S_OK, WAIT_FAILED},
        Media::{
            Audio::{Endpoints::IAudioEndpointVolume, *},
            KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT},
        },
        System::{
            Com::*,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW,
                SetWaitableTimer, TIMER_ALL_ACCESS,
            },
        },
        UI::WindowsAndMessaging::*,
    },
    core::{GUID, Interface, PCWSTR},
};
fn native(e: windows::core::Error) -> Error {
    Error::Native(e.code().0)
}

struct EventHandle(HANDLE);
// SAFETY: kernel event only, no COM or borrowed pointers; Arc retains it through wait/signal.
unsafe impl Send for EventHandle {}
unsafe impl Sync for EventHandle {}
impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
/// Auto-reset event, shared across threads.
#[derive(Clone)]
pub(crate) struct Signal(Arc<EventHandle>);
impl Signal {
    pub(crate) fn new() -> Result<Self, Error> {
        // SAFETY: unnamed auto-reset event, no inherited handle or callback.
        unsafe {
            CreateEventW(None, false, false, PCWSTR::null())
                .map(|h| Self(Arc::new(EventHandle(h))))
                .map_err(native)
        }
    }
    /// The event handle, valid while this signal or a clone lives.
    pub(crate) fn handle(&self) -> HANDLE {
        self.0.0
    }
}
/// The single-threaded COM apartment of the current thread, left on drop.
pub(crate) struct Apartment {
    /// High-resolution waitable timer that ends a wait on time; `None` where
    /// Windows offers none (before Windows 10 1803).
    timer: Option<HANDLE>,
    _local: PhantomData<Rc<()>>,
}
impl Apartment {
    pub(crate) fn new() -> Result<Self, Error> {
        // SAFETY: entered on the owner thread; drop balances it with CoUninitialize,
        // S_FALSE included. The unnamed timer is closed on drop.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(native)?;
            Ok(Self {
                timer: CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
                .ok(),
                _local: PhantomData,
            })
        }
    }
    /// Waits for the audio event, a window message or `timeout`, then dispatches up
    /// to 32 queued messages.
    pub(crate) fn wait(&self, audio: Option<&Signal>, timeout: Duration) -> Result<(), Error> {
        let mut handles = [HANDLE::default(); 2];
        let mut count = 0;
        if let Some(a) = audio {
            handles[count] = a.handle();
            count += 1;
        }
        let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: live event and timer handles, finite wait; all messages dispatched on the STA.
        unsafe {
            // A millisecond timeout ends on a tick of the system timer, 15.6 ms
            // by default: longer than half the buffer of an exclusive stream at
            // high rates. The high-resolution timer ends the wait on time; the
            // millisecond timeout stays as the bound.
            if let Some(timer) = self.timer
                && !timeout.is_zero()
            {
                let due = -i64::try_from(timeout.as_nanos() / 100).unwrap_or(i64::MAX);
                if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                    handles[count] = timer;
                    count += 1;
                }
            }
            if MsgWaitForMultipleObjectsEx(
                Some(&handles[..count]),
                ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            ) == WAIT_FAILED
            {
                return Err(native(windows::core::Error::from_thread()));
            }
            let mut message = MSG::default();
            for _ in 0..32 {
                if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                if message.message == WM_QUIT {
                    return Err(Error::MessageQuit);
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            if let Some(timer) = self.timer {
                let _ = CloseHandle(timer);
            }
            CoUninitialize();
        }
    }
}

/// Whether `error` rejects the format, so that another format may be tried.
pub(crate) fn unsupported_format(error: Error) -> bool {
    // S_FALSE (1): shared mode proposed a closest format, which is not used.
    matches!(error, Error::Native(code) if code == AUDCLNT_E_UNSUPPORTED_FORMAT.0 || code == 1)
}
fn selected(target: &Target) -> Result<IMMDevice, Error> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(native)?;
        match target {
            Target::Default => enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(native),
            Target::Id(s) => {
                let wide: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
                enumerator.GetDevice(PCWSTR(wide.as_ptr())).map_err(native)
            }
        }
    }
}
/// ID of the target endpoint.
pub(crate) fn resolve(_apartment: &Apartment, target: &Target) -> Result<String, Error> {
    id(&selected(target)?)
}
fn id(device: &IMMDevice) -> Result<String, Error> {
    // SAFETY: GetId allocates a COM task string, always released after conversion.
    unsafe {
        let text = device.GetId().map_err(native)?;
        let result = text.to_string().map_err(|_| Error::InvalidInput);
        CoTaskMemFree(Some(text.0.cast()));
        result
    }
}
/// Active render endpoints as (ID, name).
pub(crate) fn list_named(_apartment: &Apartment) -> Result<Vec<(String, String)>, Error> {
    let devices: Vec<IMMDevice> = unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(native)?;
        let collection = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .map_err(native)?;
        let count = collection.GetCount().map_err(native)?;
        if count > 1024 {
            return Err(Error::InvalidInput);
        }
        (0..count)
            .map(|n| collection.Item(n).map_err(native))
            .collect::<Result<_, _>>()?
    };
    devices
        .iter()
        .map(|device| Ok((id(device)?, friendly_name(device)?)))
        .collect()
}
/// The name the system shows for `device`.
fn friendly_name(device: &IMMDevice) -> Result<String, Error> {
    use windows::Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
    };
    // SAFETY: read-only store; the PROPVARIANT and COM string are released on
    // every path after the conversion.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).map_err(native)?;
        let mut value = store.GetValue(&PKEY_Device_FriendlyName).map_err(native)?;
        let text = PropVariantToStringAlloc(&value);
        let _ = PropVariantClear(&mut value);
        let text = text.map_err(native)?;
        let result = text.to_string().map_err(|_| Error::InvalidInput);
        CoTaskMemFree(Some(text.0.cast()));
        result
    }
}

/// Hardware volume of a render endpoint, qualified without changing it.
/// It opens no audio stream, so it can act as the volume for another output.
pub(crate) struct EndpointVolume {
    control: IAudioEndpointVolume,
    offer: VolumeOffer,
}
impl EndpointVolume {
    /// The calling thread must already be in a COM apartment.
    pub(crate) fn open(target: &Target) -> Result<Self, Error> {
        Self::qualify(&selected(target)?)
    }
    fn qualify(device: &IMMDevice) -> Result<Self, Error> {
        // SAFETY: reads only on this STA; opening does not change the volume.
        unsafe {
            let control: IAudioEndpointVolume =
                device.Activate(CLSCTX_ALL, None).map_err(native)?;
            let support = control.QueryHardwareSupport().map_err(native)?;
            let hardware = support & ENDPOINT_HARDWARE_SUPPORT_VOLUME != 0;
            let hardware_mute = support & ENDPOINT_HARDWARE_SUPPORT_MUTE != 0;
            let (mut minimum_db, mut maximum_db, mut step_db) = (0., 0., 0.);
            let channels = if hardware {
                control
                    .GetVolumeRange(&mut minimum_db, &mut maximum_db, &mut step_db)
                    .map_err(native)?;
                control.GetChannelCount().map_err(native)?
            } else {
                0
            };
            qualify_endpoint_range(hardware, channels, minimum_db, maximum_db, step_db)
                .map_err(Error::Volume)?;
            // Readback qualifies the configured control without changing it.
            let current = if channels == 2 {
                [
                    control.GetChannelVolumeLevel(0).map_err(native)?,
                    control.GetChannelVolumeLevel(1).map_err(native)?,
                ]
            } else {
                [control.GetMasterVolumeLevel().map_err(native)?; 2]
            };
            qualify_endpoint_readback(&current, minimum_db, maximum_db).map_err(Error::Volume)?;
            if hardware_mute {
                let _ = control.GetMute().map_err(native)?;
            }
            let endpoint_scale = endpoint_db_scale(minimum_db, maximum_db, step_db);
            // Logged once per endpoint: format probing opens it many times. An open
            // before the log callback is installed does not count.
            static LOGGED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
            let endpoint = id(device).unwrap_or_default();
            let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
            if endpoint_scale != 1.0 && enabled(Level::Info) && !logged.contains(&endpoint) {
                logged.push(endpoint);
                log_info!(
                    "endpoint volume declared in 1/256 of its unit: range {minimum_db}..{maximum_db} \
                     step {step_db} read as {}..{} dB step {}",
                    minimum_db * endpoint_scale,
                    maximum_db * endpoint_scale,
                    step_db * endpoint_scale
                );
            }
            Ok(Self {
                control,
                offer: VolumeOffer {
                    minimum_db: minimum_db * endpoint_scale,
                    maximum_db: maximum_db * endpoint_scale,
                    step_db: step_db * endpoint_scale,
                    endpoint_scale,
                    channels,
                    hardware_mute,
                },
            })
        }
    }
    /// Sets the step of the endpoint that takes each gain. The system mute is left as the user
    /// set it. A single-channel endpoint takes the louder channel.
    /// Returns the level set: the endpoint reads back the requested level, as
    /// GetVolumeRange documents, and the mute as the device holds it.
    pub(crate) fn apply(
        &self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<VolumeWrite, VolumeError> {
        let (volume, offer) = (&self.control, self.offer);
        let mut gain = [left.raw(), right.raw()];
        if offer.channels != 2 {
            gain = [gain[0].max(gain[1]); 2];
        }
        let values = gain.map(|gain| {
            let (minimum, maximum) = (f64::from(offer.minimum_db), f64::from(offer.maximum_db));
            let step = f64::from(offer.step_db);
            endpoint_level(FixedGain::from_raw(gain), minimum, maximum, step) as f32
        });
        let endpoint = values.map(|db| db / offer.endpoint_scale);
        // SAFETY: plain COM calls on this STA's endpoint volume interface.
        unsafe {
            let convert = |_| VolumeError::Native;
            let write = |endpoint: [f32; 2]| {
                if offer.channels == 2 {
                    volume
                        .SetChannelVolumeLevel(0, endpoint[0], &GUID::zeroed())
                        .and_then(|()| {
                            volume.SetChannelVolumeLevel(1, endpoint[1], &GUID::zeroed())
                        })
                } else {
                    volume.SetMasterVolumeLevel(endpoint[0], &GUID::zeroed())
                }
            };
            // A driver may reject the minimum it declares: the level then goes
            // one 1/65536 dB endpoint unit above it, the lowest it accepts.
            let floor = offer.minimum_db / offer.endpoint_scale;
            let written = write(endpoint).or_else(|e| {
                if endpoint.contains(&floor) {
                    let raised =
                        endpoint.map(|v| if v == floor { floor + 1.0 / 65536.0 } else { v });
                    write(raised).map_err(|_| e)
                } else {
                    Err(e)
                }
            });
            // A level the driver rejects is logged; the level read back is reported.
            if let Err(e) = &written {
                log_error!(
                    "endpoint volume {values:?} dB: HRESULT {:#010x} {e}; level read back",
                    e.code().0 as u32
                );
            }
            let muted = offer.hardware_mute && volume.GetMute().is_ok_and(|held| held.as_bool());
            let levels = if offer.channels == 2 {
                [
                    volume.GetChannelVolumeLevel(0).map_err(convert)?,
                    volume.GetChannelVolumeLevel(1).map_err(convert)?,
                ]
            } else {
                [volume.GetMasterVolumeLevel().map_err(convert)?; 2]
            };
            Ok(VolumeWrite {
                level: Some(HardwareLevel::decibels(
                    f64::from(levels[0] * offer.endpoint_scale),
                    f64::from(levels[1] * offer.endpoint_scale),
                    muted,
                )),
                refused: written.is_err(),
            })
        }
    }
}

/// The name the system shows for the target endpoint, when it has one.
pub(crate) fn name(_apartment: &Apartment, target: &Target) -> Option<String> {
    selected(target)
        .and_then(|device| friendly_name(&device))
        .ok()
}
/// An initialized render stream with its services. Its COM interfaces must be released
/// while the apartment it was opened in is still entered.
pub(crate) struct Session {
    render: IAudioRenderClient,
    clock: IAudioClock,
    volume: Option<EndpointVolume>,
    client: IAudioClient,
    pub(crate) opened: OpenedOutput,
    audio: Option<Signal>,
    started: bool,
    frequency: u64,
}
impl Session {
    pub(crate) fn open(
        _apartment: &Apartment,
        config: &Config,
        rate: u32,
        representation: Representation,
    ) -> Result<Self, Error> {
        // SAFETY: every COM call belongs to this STA; POD format lives through
        // Initialize; no application buffer address is retained.
        unsafe {
            let device = selected(&config.target)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(native)?;
            let mode = if config.access == Access::Shared {
                AUDCLNT_SHAREMODE_SHARED
            } else {
                AUDCLNT_SHAREMODE_EXCLUSIVE
            };
            // The engine mixes at the rate of its mix format: a shared stream
            // plays at that rate only, so that the engine never resamples.
            if config.access == Access::Shared {
                let mix = client.GetMixFormat().map_err(native)?;
                if mix.is_null() {
                    return Err(Error::InvalidInput);
                }
                let mix_rate = std::ptr::read_unaligned(mix).nSamplesPerSec;
                CoTaskMemFree(Some(mix.cast()));
                if mix_rate != rate {
                    return Err(Error::MixRate(mix_rate));
                }
            }
            let width =
                u16::try_from(representation.sample_bytes()).map_err(|_| Error::InvalidInput)?;
            // Stereo integer PCM of `width` bytes per sample, all bits valid.
            let align = width.checked_mul(2).ok_or(Error::InvalidInput)?;
            let bits = width.checked_mul(8).ok_or(Error::InvalidInput)?;
            let format = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: 0xfffe,
                    nChannels: 2,
                    nSamplesPerSec: rate,
                    nAvgBytesPerSec: rate
                        .checked_mul(u32::from(align))
                        .ok_or(Error::InvalidInput)?,
                    nBlockAlign: align,
                    wBitsPerSample: bits,
                    cbSize: 22,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 {
                    wValidBitsPerSample: bits,
                },
                dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
                SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
            };
            let mut closest = std::ptr::null_mut();
            let supported = client.IsFormatSupported(
                mode,
                &format.Format,
                if config.access == Access::Shared {
                    Some(&mut closest)
                } else {
                    None
                },
            );
            if !closest.is_null() {
                CoTaskMemFree(Some(closest.cast()));
            }
            if supported != S_OK {
                return Err(Error::Native(supported.0));
            }
            let (mut default_period, mut minimum_period) = (0, 0);
            client
                .GetDevicePeriod(Some(&mut default_period), Some(&mut minimum_period))
                .map_err(native)?;
            if default_period <= 0 || minimum_period <= 0 {
                return Err(Error::InvalidInput);
            }
            // The buffer of R2's PortAudio stream, which asks no frames per buffer: one
            // default device period plus the suggested latency, by default that period.
            let frames_rate = u64::from(rate);
            let block = u64::from(format.Format.nBlockAlign);
            let frames_of = |hns: i64| u64::try_from(hns).unwrap_or(0) * frames_rate / 10_000_000;
            let hns_of = |frames: u64| {
                i64::try_from((frames * 10_000_000 + frames_rate / 2) / frames_rate)
                    .unwrap_or(i64::MAX)
            };
            // Exclusive buffers are whole 128-byte HD Audio packets of frames aligned to 8.
            let aligned = |frames: u64, forward: bool| {
                let bytes = frames * block;
                let bytes = if forward {
                    bytes.div_ceil(128)
                } else {
                    bytes / 128
                }
                .max(1)
                    * 128;
                (bytes / block).next_multiple_of(8)
            };
            let period_frames = frames_of(default_period);
            let latency_frames = match i64::try_from(config.latency.as_nanos() / 100) {
                Ok(0) => period_frames,
                Ok(hns) => frames_of(hns),
                Err(_) => return Err(Error::InvalidInput),
            };
            let (duration, periodicity) = if config.access == Access::Exclusive {
                let mut duration = hns_of(aligned(period_frames + latency_frames, false));
                if duration < minimum_period {
                    duration = hns_of(aligned(frames_of(minimum_period), true));
                }
                // A polled exclusive buffer holds at most 2 s.
                duration = duration.min(hns_of(aligned(frames_of(20_000_000), false)));
                // Polling, as PortAudio polls when it is asked: the device is ready for
                // one period of frames, within the buffer and above the minimum period.
                let periodicity = hns_of(aligned(period_frames, false))
                    .min(duration)
                    .max(minimum_period);
                (duration, periodicity)
            } else {
                let duration = hns_of(period_frames + period_frames.max(latency_frames));
                (duration.max(default_period), 0)
            };
            let flags = if config.access == Access::Shared {
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            } else {
                0
            };
            // The exact format only: no AUTOCONVERTPCM or SRC_DEFAULT_QUALITY.
            client
                .Initialize(mode, flags, duration, periodicity, &format.Format, None)
                .map_err(native)?;
            let audio = if config.access == Access::Shared {
                let event = Signal::new()?;
                client.SetEventHandle(event.handle()).map_err(native)?;
                Some(event)
            } else {
                None
            };
            let buffer_frames = client.GetBufferSize().map_err(native)?;
            if buffer_frames == 0 {
                return Err(Error::InvalidInput);
            }
            let render = client.GetService::<IAudioRenderClient>().map_err(native)?;
            let clock = client.GetService::<IAudioClock>().map_err(native)?;
            let frequency = clock.GetFrequency().map_err(native)?;
            if frequency == 0 {
                return Err(Error::InvalidInput);
            }
            let volume = if config.volume == VolumeMode::Hardware {
                Some(EndpointVolume::qualify(&device)?)
            } else {
                None
            };
            Ok(Self {
                render,
                clock,
                volume,
                client,
                audio,
                started: false,
                frequency,
                opened: OpenedOutput {
                    access: config.access,
                    rate,
                    representation,
                    buffer_frames,
                    period_frames: u32::try_from(period_frames.min(u64::from(buffer_frames)))
                        .map_err(|_| Error::InvalidInput)?,
                },
            })
        }
    }
    pub(crate) fn audio(&self) -> Option<&Signal> {
        self.audio.as_ref()
    }
    pub(crate) fn padding(&self) -> Result<u32, Error> {
        let n = unsafe { self.client.GetCurrentPadding().map_err(native)? };
        if n > self.opened.buffer_frames {
            return Err(Error::InvalidInput);
        }
        Ok(n)
    }
    pub(crate) fn start(&mut self) -> Result<(), Error> {
        if !self.started {
            unsafe {
                self.client.Start().map_err(native)?;
            }
            self.started = true;
        }
        Ok(())
    }
    fn stop(&mut self) -> Result<(), Error> {
        if std::mem::take(&mut self.started) {
            unsafe {
                self.client.Stop().map_err(native)?;
            }
        }
        Ok(())
    }
    /// Stops the stream and drains its native queue: the position restarts from 0.
    pub(crate) fn reset(&mut self) -> Result<(), Error> {
        self.stop()?;
        unsafe { self.client.Reset().map_err(native) }
    }
    /// Lets `pack` fill `frames` frames of the render buffer, then releases them.
    /// On any error the buffer is released empty: only `Ok` means the frames
    /// were accepted.
    pub(crate) fn write(
        &mut self,
        frames: u32,
        pack: impl FnOnce(&mut [u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let length = u64::from(frames)
            .checked_mul(u64::from(self.opened.representation.frame_bytes()))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::InvalidInput)?;
        if frames == 0 || frames > self.opened.buffer_frames {
            return Err(Error::InvalidInput);
        }
        unsafe {
            let pointer = self.render.GetBuffer(frames).map_err(native)?;
            struct Guard<'a>(&'a IAudioRenderClient, bool);
            impl Drop for Guard<'_> {
                fn drop(&mut self) {
                    if self.1 {
                        unsafe {
                            let _ = self.0.ReleaseBuffer(0, 0);
                        }
                    }
                }
            }
            let mut guard = Guard(&self.render, true);
            if pointer.is_null() {
                return Err(Error::InvalidInput);
            }
            pack(std::slice::from_raw_parts_mut(pointer, length))?;
            // Every buffer is released with no flags, silence included: DoP silence carries
            // its markers. A failed ReleaseBuffer fails the write.
            guard.1 = false;
            self.render.ReleaseBuffer(frames, 0).map_err(native)
        }
    }
    /// Stream position, its frequency and the QPC stamp (100 ns) of the
    /// reading; `None` when the position is not available (S_FALSE).
    pub(crate) fn clock(&self) -> Result<Option<(u64, u64, u64)>, Error> {
        unsafe {
            let (mut position, mut qpc) = (0, 0);
            // The generated wrapper maps S_FALSE to Ok: call the vtable to see it.
            let result = (Interface::vtable(&self.clock).GetPosition)(
                Interface::as_raw(&self.clock),
                &mut position,
                &mut qpc,
            );
            if result.is_err() {
                return Err(Error::Native(result.0));
            }
            if result != S_OK {
                return Ok(None);
            }
            Ok(Some((position, self.frequency, qpc)))
        }
    }
    pub(crate) fn volume(
        &mut self,
        left: FixedGain,
        right: FixedGain,
    ) -> Result<VolumeWrite, VolumeError> {
        self.volume
            .as_ref()
            .ok_or(VolumeError::Unavailable)
            .and_then(|v| v.apply(left, right))
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        // Stop first; the COM interfaces are released next, while the apartment
        // is still entered.
        let _ = self.stop();
    }
}
/// `QueryPerformanceCounter` in 100 ns units.
pub(crate) fn qpc_100ns() -> Result<u64, Error> {
    unsafe {
        let (mut value, mut frequency) = (0, 0);
        QueryPerformanceCounter(&mut value).map_err(native)?;
        QueryPerformanceFrequency(&mut frequency).map_err(native)?;
        if value < 0 || frequency <= 0 {
            return Err(Error::Clock);
        }
        u64::try_from(
            (value as u128)
                .checked_mul(10_000_000)
                .ok_or(Error::Clock)?
                / frequency as u128,
        )
        .map_err(|_| Error::Clock)
    }
}
