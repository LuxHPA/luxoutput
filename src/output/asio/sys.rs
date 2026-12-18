// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Unsafe boundary of the ASIO output: the COM apartment and its window, the
//! C++ shim's ABI and the buffer callback.
#![allow(unsafe_code)]
use super::{
    Error,
    device::*,
    stream::{CallbackState, Progress},
};
use crate::{
    events::{log_error, log_info, log_warn},
    output::wasapi::Signal,
};
use std::{cell::UnsafeCell, ffi::c_void, marker::PhantomData, rc::Rc, sync::Arc, time::Duration};
use windows::{
    Win32::{Foundation::HWND, System::Com::*, UI::WindowsAndMessaging::*},
    core::{PCWSTR, w},
};

/// `player_asio_time`: the driver's time info for one buffer.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Time {
    pub(crate) sample_position: u64,
    pub(crate) system_ns: u64,
    /// `AsioTimeInfo` flags: [`POSITION_VALID`].
    pub(crate) flags: u32,
    /// Nonzero while the shim prefills the buffers before the driver starts.
    pub(crate) priming: u32,
    /// Output latency the driver last reported, in the units of the open.
    pub(crate) output_latency: u32,
    /// Nonzero on the first callback after the driver asked to resync.
    pub(crate) resync: u32,
}
/// `kSystemTimeValid | kSamplePositionValid`: both mark the position valid.
pub(super) const POSITION_VALID: u32 = 1 | 2;
/// `player_asio_opened`: the configuration the driver opened with. The output reads what
/// it uses; the rest keeps the layout of the C struct.
#[allow(dead_code)]
#[repr(C)]
#[derive(Default)]
struct Opened {
    sample_type: i32,
    frames: u32,
    native_samples: u32,
    sample_bytes: u32,
    output_latency: u32,
    output_ready: u32,
}
/// `player_asio_open_report`: the last open step reached and the buffer sizes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct OpenReport {
    step: i32,
    minimum: i32,
    maximum: i32,
    preferred: i32,
    granularity: i32,
    chosen: i32,
}
/// The buffer sizes logged, by driver rate, so that each driver answer is logged once.
static LOGGED_SIZES: std::sync::Mutex<Vec<(u32, OpenReport)>> = std::sync::Mutex::new(Vec::new());
/// `player_asio_query_result`: the driver name and its DSD mode, read without
/// creating buffers.
#[repr(C)]
pub(super) struct Query {
    /// Bit n marks the n-th DSD bit rate passed to [`query`].
    pub(crate) dsd_rates: u32,
    /// `ASIOSampleType` of output channels 0 and 1 in DSD; -1 without DSD or two
    /// outputs of the same type.
    pub(crate) dsd_type: i32,
    /// Driver name, NUL-terminated UTF-16.
    name: [u16; 128],
}
impl Query {
    pub(crate) fn name(&self) -> String {
        let length = self.name.iter().position(|c| *c == 0).unwrap_or(128);
        String::from_utf16_lossy(&self.name[..length])
    }
}
const _: () = {
    assert!(std::mem::size_of::<Query>() == 264);
    assert!(std::mem::offset_of!(Query, name) == 8);
    assert!(std::mem::size_of::<Time>() == 32);
    assert!(std::mem::offset_of!(Time, flags) == 16);
    assert!(std::mem::size_of::<Opened>() == 24);
    assert!(std::mem::size_of::<OpenReport>() == 24);
    assert!(std::mem::offset_of!(Opened, output_latency) == 16);
};
type Render = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *const Time) -> i32;
unsafe extern "C" {
    fn player_asio_open(
        id: *const u16,
        window: *mut c_void,
        wake: *mut c_void,
        rate: u32,
        dsd: u32,
        align: u32,
        latency_us: u32,
        render: Render,
        user: *mut c_void,
        opened: *mut Opened,
        report: *mut OpenReport,
        error: *mut i32,
    ) -> *mut c_void;
    fn player_asio_query(
        id: *const u16,
        window: *mut c_void,
        dsd_rates: *const u32,
        dsd_count: u32,
        out: *mut Query,
    ) -> i32;
    fn player_asio_start(handle: *mut c_void) -> i32;
    fn player_asio_poll(handle: *mut c_void, latency: *mut u32) -> i32;
    fn player_asio_close(handle: *mut c_void) -> i32;
}
/// Fault code the callback posts when the render returns an error.
const RENDER_FAILED: i32 = -8;
/// Fault code the callback posts when the render panicked.
const RENDER_PANICKED: i32 = -9;
pub(super) fn native(e: windows::core::Error) -> Error {
    Error::Native(e.code().0)
}
/// `timeGetTime`, the clock of ASIO system time on Windows.
pub(super) fn tick_ms() -> u32 {
    unsafe { windows::Win32::Media::timeGetTime() }
}
/// Single-threaded COM apartment of the owner thread, with the hidden window
/// the driver gets at init.
pub(super) struct Apartment {
    window: HWND,
    _local: PhantomData<Rc<()>>,
}
impl Apartment {
    pub(crate) fn new() -> Result<Self, Error> {
        // SAFETY: balanced by CoUninitialize in Drop, or below if the window fails.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(native)?;
        }
        // Hidden top-level window; it outlives the driver's final Release.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("luxoutput ASIO"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        };
        match window {
            Ok(window) => Ok(Self {
                window,
                _local: PhantomData,
            }),
            Err(e) => {
                unsafe {
                    CoUninitialize();
                }
                Err(native(e))
            }
        }
    }
    /// Waits up to `duration` (at most one second) for `wake` or a window
    /// message, then dispatches up to 32 pending messages.
    pub(crate) fn wait(&self, wake: &Signal, duration: Duration) {
        // SAFETY: the message pump runs on the apartment's own thread.
        unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&[wake.handle()]),
                duration.as_millis().min(1000) as u32,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
            let mut msg = MSG::default();
            for _ in 0..32 {
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.window);
            CoUninitialize();
        }
    }
}
/// An opened shim context. It owns the [`CallbackState`] the callback borrows,
/// and releases the driver when dropped.
pub(super) struct Native {
    ptr: *mut c_void,
    apartment: Rc<Apartment>,
    wake: Signal,
    state: Option<Box<UnsafeCell<CallbackState>>>,
}
impl Native {
    /// Loads and opens the driver. The context is returned even on failure,
    /// because it must be closed either way.
    pub(crate) fn open(
        apartment: Rc<Apartment>,
        wake: Signal,
        config: &Config,
        binding: Binding,
        progress: Arc<Progress>,
    ) -> (Self, Result<OpenedOutput, Error>) {
        let state = Box::new(UnsafeCell::new(CallbackState::new(progress)));
        // SAFETY: the boxed state does not move while the context lives.
        let (ptr, result) = unsafe {
            open_context(
                &apartment,
                config,
                binding,
                &wake,
                callback,
                state.get().cast(),
            )
        };
        if let Ok(o) = &result {
            // SAFETY: no callback runs before start.
            unsafe {
                (*state.get()).opened(*o);
            }
        }
        (
            Self {
                ptr,
                apartment,
                wake,
                state: Some(state),
            },
            result,
        )
    }
    /// Gives the callback the ring, once and before start.
    pub(crate) fn install(&mut self, reader: crate::stream::Reader) {
        // SAFETY: no callback runs before start.
        let state = unsafe { &mut *self.state.as_ref().expect("native context").get() };
        state.reader = Some(reader);
    }
    /// Prefills both buffer halves and starts the driver.
    pub(crate) fn start(&mut self) -> Result<(), Error> {
        if unsafe { player_asio_start(self.ptr) } == 0 {
            Ok(())
        } else {
            Err(Error::Callback)
        }
    }
    /// Waits up to `duration` for the driver or a window message of the apartment.
    pub(crate) fn wait(&self, duration: Duration) {
        self.apartment.wait(&self.wake, duration);
    }
    /// The fault posted by the callback or the driver, if any; otherwise the output latency
    /// the driver reports now, in driver units: samples, bytes for native DSD.
    pub(crate) fn poll(&self) -> Result<u32, Error> {
        let mut latency = 0;
        let e = unsafe { player_asio_poll(self.ptr, &mut latency) };
        if e == 0 {
            Ok(latency)
        } else {
            Err(Error::Native(e))
        }
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        // As the SDK's ASIOExit does, release the driver even after a failed Stop or
        // DisposeBuffers, on every path, unwinding included.
        // SAFETY: on the owner thread. A result of 1 means callbacks are still running;
        // any other frees the context, a negative one after a failed teardown step.
        while !self.ptr.is_null() {
            match unsafe { player_asio_close(self.ptr) } {
                1 => self.apartment.wait(&self.wake, Duration::from_millis(1)),
                result => {
                    self.ptr = std::ptr::null_mut();
                    if result != 0 {
                        log_error!("{}", Error::Teardown(result));
                    }
                }
            }
        }
    }
}
/// `player_asio_open` of driver `config.clsid` for `binding`: the context,
/// which close releases even after a failed open, and the open stream.
///
/// # Safety
/// `user` stays valid for `render` while the context lives.
unsafe fn open_context(
    apartment: &Apartment,
    config: &Config,
    binding: Binding,
    wake: &Signal,
    render: Render,
    user: *mut c_void,
) -> (*mut c_void, Result<OpenedOutput, Error>) {
    let id: Vec<u16> = config.clsid.encode_utf16().chain(Some(0)).collect();
    let dsd = binding.native_dsd();
    let Some(rate) = binding.driver_rate() else {
        return (std::ptr::null_mut(), Err(Error::InvalidInput));
    };
    // Buffer sizes in driver samples: native DSD counts bits, and a ring frame holds 32
    // per channel. DoP takes any size: the marker phase runs on across buffers.
    let align = if dsd { 32 } else { 1 };
    let mut out = Opened::default();
    let mut report = OpenReport::default();
    let mut error = -1;
    // SAFETY: the caller keeps `user` valid while the context lives; the
    // shim admits no audio callback before start.
    let ptr = unsafe {
        player_asio_open(
            id.as_ptr(),
            apartment.window.0,
            wake.handle().0,
            rate,
            dsd.into(),
            align,
            u32::try_from(config.latency.as_micros()).unwrap_or(u32::MAX),
            render,
            user,
            &mut out,
            &mut report,
            &mut error,
        )
    };
    if report.step >= 9 {
        let mut logged = LOGGED_SIZES.lock().unwrap_or_else(|e| e.into_inner());
        if !logged.contains(&(rate, report)) {
            log_info!(
                "ASIO buffer sizes at {rate}: min {} max {} preferred {} granularity {}; chosen {}",
                report.minimum,
                report.maximum,
                report.preferred,
                report.granularity,
                report.chosen
            );
            logged.push((rate, report));
        }
    }
    let result = (|| {
        if ptr.is_null() || error != 0 {
            let step = match report.step {
                1 => "reading the driver CLSID",
                2 => "creating the driver",
                3 => "initializing the driver",
                4 => "selecting the PCM or DSD format",
                5 => "setting the sample rate",
                6 => "reading the sample rate back",
                7 => "reading the output channels",
                8 => "matching the sample type",
                9 => "reading the buffer sizes",
                10 => "creating the buffers",
                11 => "reading the latencies",
                _ => "completing the open",
            };
            log_error!("ASIO open at {rate} failed {step} (code {error})");
            return Err(Error::Open(error));
        }
        let representation = representation(out.sample_type, binding)?;
        let width = u64::from(representation.sample_bytes());
        // The shim counts driver samples, bytes for native DSD; a ring frame of native
        // DSD is four bytes per channel.
        let unit = if dsd { 4 } else { 1 };
        if width != u64::from(out.sample_bytes) * unit
            || out.frames == 0
            || u64::from(out.frames) % unit != 0
        {
            return Err(Error::Unsupported);
        }
        Ok(OpenedOutput {
            binding,
            representation,
            buffer_frames: out.frames / unit as u32,
            output_latency_frames: out.output_latency / unit as u32,
        })
    })();
    (ptr, result)
}
/// Opens driver `config.clsid` for `binding` as the stream does, buffers
/// included, and releases it at once without starting it, as R2 tests a rate
/// with `Pa_OpenStream` and `Pa_CloseStream`. Only while no output has the
/// driver open.
pub(super) fn open_and_close(
    apartment: &Rc<Apartment>,
    config: &Config,
    binding: Binding,
) -> Result<OpenedOutput, Error> {
    unsafe extern "C" fn idle(
        _: *mut c_void,
        _: *mut c_void,
        _: *mut c_void,
        _: *const Time,
    ) -> i32 {
        RENDER_FAILED
    }
    let wake = Signal::new().map_err(|_| Error::InvalidInput)?;
    // SAFETY: `idle` reads no user data, and the stream is never started.
    let (ptr, result) = unsafe {
        open_context(
            apartment,
            config,
            binding,
            &wake,
            idle,
            std::ptr::null_mut(),
        )
    };
    // Dropping the context releases the driver.
    drop(Native {
        ptr,
        apartment: apartment.clone(),
        wake,
        state: None,
    });
    result
}
unsafe extern "C" fn callback(
    user: *mut c_void,
    left: *mut c_void,
    right: *mut c_void,
    time: *const Time,
) -> i32 {
    // SAFETY: the shim calls this either from a driver callback holding both
    // gates and the execution guard, or for the prefill on the owner thread
    // before the audio gate opens. Either way the state is alive and borrowed
    // by nobody else.
    let state = unsafe { &mut *user.cast::<CallbackState>() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let o = state.opened.as_ref().ok_or(Error::InvalidInput)?;
        let n = (o.buffer_frames as usize)
            .checked_mul(o.representation.sample_bytes() as usize)
            .ok_or(Error::InvalidInput)?;
        if left.is_null()
            || right.is_null()
            || !((left as usize)
                .checked_add(n)
                .is_some_and(|end| end <= right as usize)
                || (right as usize)
                    .checked_add(n)
                    .is_some_and(|end| end <= left as usize))
        {
            return Err(Error::InvalidInput);
        }
        // SAFETY: the shim checked the buffer extents and they are rechecked
        // disjoint above; the slices do not outlive this callback.
        let (left, right) = unsafe {
            (
                std::slice::from_raw_parts_mut(left.cast(), n),
                std::slice::from_raw_parts_mut(right.cast(), n),
            )
        };
        state.render(left, right, unsafe { *time })
    }));
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(_)) => RENDER_FAILED,
        Err(payload) => {
            std::mem::forget(payload);
            RENDER_PANICKED
        }
    }
}

/// Loads an instance of driver `clsid` of its own on the apartment's thread,
/// reads its name and, in DSD mode, its sample type and which of `dsd_rates`
/// it takes (at most 32), then releases it. No buffers are created; no output
/// may have the driver open meanwhile.
pub(super) fn query(apartment: &Apartment, clsid: &str, dsd_rates: &[u32]) -> Result<Query, Error> {
    if dsd_rates.len() > 32 {
        return Err(Error::InvalidInput);
    }
    let id: Vec<u16> = clsid.encode_utf16().chain(Some(0)).collect();
    let mut out = Query {
        dsd_rates: 0,
        dsd_type: -1,
        name: [0; 128],
    };
    // SAFETY: the shim reads the NUL-terminated ID and the rate slice within
    // its length, writes only `out`, and keeps no pointer after
    // the call; the window and the STA belong to this thread.
    let result = unsafe {
        player_asio_query(
            id.as_ptr(),
            apartment.window.0,
            dsd_rates.as_ptr(),
            dsd_rates.len() as u32,
            &mut out,
        )
    };
    if result != 0 {
        return Err(Error::Open(result));
    }
    Ok(out)
}

/// Drivers registered under `HKLM\Software\ASIO`, as `(CLSID, description)`.
/// Reads the registry only; no driver is loaded.
pub(super) fn list_devices() -> Result<Vec<(String, String)>, Error> {
    use windows::Win32::{
        Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS},
        System::Registry::*,
    };
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
    unsafe {
        let mut key = HKEY::default();
        let e = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("Software\\ASIO"),
            None,
            KEY_READ,
            &mut key,
        );
        if e == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
            return Ok(Vec::new());
        }
        if e != ERROR_SUCCESS {
            return Err(Error::Native(e.0 as i32));
        }
        let key = Key(key);
        let mut devices = Vec::new();
        for index in 0..1024 {
            let mut name = [0u16; 256];
            let mut len = 256;
            let e = RegEnumKeyExW(
                key.0,
                index,
                Some(windows::core::PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if e == ERROR_NO_MORE_ITEMS {
                return Ok(devices);
            }
            if e != ERROR_SUCCESS {
                return Err(Error::Native(e.0 as i32));
            }
            let mut child = HKEY::default();
            let e = RegOpenKeyExW(key.0, PCWSTR(name.as_ptr()), None, KEY_READ, &mut child);
            if e != ERROR_SUCCESS {
                return Err(Error::Native(e.0 as i32));
            }
            let child = Key(child);
            let read = |field: PCWSTR| -> Result<String, Error> {
                let mut text = [0u16; 1024];
                let mut size = 2048u32;
                let e = RegGetValueW(
                    child.0,
                    PCWSTR::null(),
                    field,
                    RRF_RT_REG_SZ,
                    None,
                    Some(text.as_mut_ptr().cast()),
                    Some(&mut size),
                );
                if e != ERROR_SUCCESS || size < 2 || !size.is_multiple_of(2) || size > 2048 {
                    return Err(Error::InvalidInput);
                }
                let n = size as usize / 2;
                if text[n - 1] != 0 || text[..n - 1].contains(&0) {
                    return Err(Error::InvalidInput);
                }
                String::from_utf16(&text[..n - 1]).map_err(|_| Error::InvalidInput)
            };
            // A key left by a driver removed or badly installed costs only its entry.
            match (read(w!("CLSID")), read(w!("Description"))) {
                (Ok(id), Ok(description)) if valid_clsid(&id) => devices.push((id, description)),
                _ => log_warn!(
                    "ASIO driver {} skipped: no valid CLSID or description",
                    String::from_utf16_lossy(&name[..len as usize])
                ),
            }
        }
        Err(Error::InvalidInput)
    }
}
