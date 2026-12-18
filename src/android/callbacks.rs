// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! [`Platform`] on the callbacks the application passes to
//! `lux_android_init`. Every callback runs on the thread that calls it and
//! replies with text: JSON in the shapes of the structures of
//! [`crate::android::platform`], or why it failed.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;

use jni::JavaVM;
use jni::objects::JObject;
#[cfg(target_os = "android")]
use jni::refs::Reference;
use serde::de::DeserializeOwned;

#[cfg(target_os = "android")]
use crate::abi::RouteProxyFn;
use crate::abi::{
    DeviceIdFn, MinBufferSizeFn, NotifyFn, OpenTrackFn, OpenUsbDeviceFn, PreferredMixerFn,
    ProbeDirectFn, ReplyFn, RequestUsbPermissionFn, SetBitPerfectMixerFn, lux_android_callbacks,
};
use crate::android::platform::{
    AudioRoutes, ClassMembers, Devices, MixerAttributes, Platform, SettingRow, SystemInfo, Track,
    TrackRequest,
};
#[cfg(target_os = "android")]
use crate::android::platform::{JavaObject, TrackStatus};
use crate::android::track::{self, JniTrack, Methods};

/// The callbacks of the application, every one of them present.
#[derive(Clone, Copy)]
pub(crate) struct Callbacks {
    pub(crate) context: *mut c_void,
    java_vm: *mut c_void,
    describe_system: ReplyFn,
    describe_devices: ReplyFn,
    min_buffer_size: MinBufferSizeFn,
    open_track: OpenTrackFn,
    pub(crate) probe_direct: ProbeDirectFn,
    set_bit_perfect_mixer: SetBitPerfectMixerFn,
    preferred_mixer: PreferredMixerFn,
    clear_mixer: DeviceIdFn,
    #[cfg(target_os = "android")]
    route_proxy: RouteProxyFn,
    audio_routes: ReplyFn,
    system_properties: ReplyFn,
    framework_members: ReplyFn,
    settings: ReplyFn,
    request_usb_permission: RequestUsbPermissionFn,
    open_usb_device: OpenUsbDeviceFn,
    close_usb_device: DeviceIdFn,
    outputs_changed: NotifyFn,
}

impl Callbacks {
    /// The callbacks of `table`, or the name of the first member it lacks.
    pub(crate) fn of(table: &lux_android_callbacks) -> Result<Self, String> {
        let missing = |name: &str| format!("the callback table has no {name}");
        if table.java_vm.is_null() {
            return Err(missing("java_vm"));
        }
        Ok(Self {
            context: table.context,
            java_vm: table.java_vm,
            describe_system: table
                .describe_system
                .ok_or_else(|| missing("describe_system"))?,
            describe_devices: table
                .describe_devices
                .ok_or_else(|| missing("describe_devices"))?,
            min_buffer_size: table
                .min_buffer_size
                .ok_or_else(|| missing("min_buffer_size"))?,
            open_track: table.open_track.ok_or_else(|| missing("open_track"))?,
            probe_direct: table.probe_direct.ok_or_else(|| missing("probe_direct"))?,
            set_bit_perfect_mixer: table
                .set_bit_perfect_mixer
                .ok_or_else(|| missing("set_bit_perfect_mixer"))?,
            preferred_mixer: table
                .preferred_mixer
                .ok_or_else(|| missing("preferred_mixer"))?,
            clear_mixer: table.clear_mixer.ok_or_else(|| missing("clear_mixer"))?,
            #[cfg(target_os = "android")]
            route_proxy: table.route_proxy.ok_or_else(|| missing("route_proxy"))?,
            audio_routes: table.audio_routes.ok_or_else(|| missing("audio_routes"))?,
            system_properties: table
                .system_properties
                .ok_or_else(|| missing("system_properties"))?,
            framework_members: table
                .framework_members
                .ok_or_else(|| missing("framework_members"))?,
            settings: table.settings.ok_or_else(|| missing("settings"))?,
            request_usb_permission: table
                .request_usb_permission
                .ok_or_else(|| missing("request_usb_permission"))?,
            open_usb_device: table
                .open_usb_device
                .ok_or_else(|| missing("open_usb_device"))?,
            close_usb_device: table
                .close_usb_device
                .ok_or_else(|| missing("close_usb_device"))?,
            outputs_changed: table
                .outputs_changed
                .ok_or_else(|| missing("outputs_changed"))?,
        })
    }
}

/// The application side of the platform.
pub(crate) struct CallbackPlatform {
    callbacks: Callbacks,
    vm: JavaVM,
    methods: Arc<Methods>,
}

// SAFETY: the application implements its callbacks for any thread, and the
// JavaVM is valid on every thread.
unsafe impl Send for CallbackPlatform {}
unsafe impl Sync for CallbackPlatform {}

impl CallbackPlatform {
    /// The platform of `callbacks`, with the Java methods the library calls
    /// itself resolved once.
    pub(crate) fn new(callbacks: Callbacks) -> Result<Self, String> {
        // SAFETY: the application passes the JavaVM of its process.
        let vm = unsafe { JavaVM::from_raw(callbacks.java_vm.cast()) };
        let methods = vm
            .attach_current_thread(Methods::resolve)
            .map_err(track::describe)?;
        Ok(Self {
            callbacks,
            vm,
            methods: Arc::new(methods),
        })
    }
}

/// Receives the reply of a callback into the `String` of `context`.
unsafe extern "C" fn keep(context: *mut c_void, text: *const c_char) {
    if text.is_null() {
        return;
    }
    // SAFETY: `reply` passes its own `String` as `context`, and the
    // application passes a NUL-terminated string.
    unsafe {
        *context.cast::<String>() = CStr::from_ptr(text).to_string_lossy().into_owned();
    }
}

/// Calls a callback that replies with text: the text when it returns 0, why
/// it failed otherwise.
pub(crate) fn reply(
    name: &str,
    call: impl FnOnce(unsafe extern "C" fn(*mut c_void, *const c_char), *mut c_void) -> i32,
) -> Result<String, String> {
    let mut text = String::new();
    let status = call(keep, (&raw mut text).cast());
    if status == 0 {
        Ok(text)
    } else if text.is_empty() {
        Err(format!("{name} failed with {status}"))
    } else {
        Err(text)
    }
}

/// The value of a JSON reply.
pub(crate) fn parse<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|error| format!("{error} in {text}"))
}

fn c_name(name: &str) -> Result<CString, String> {
    CString::new(name).map_err(|_| format!("the name {name:?} holds a NUL"))
}

impl Platform for CallbackPlatform {
    fn system(&self) -> Result<SystemInfo, String> {
        let c = &self.callbacks;
        parse(&reply("describe_system", |keep, text| {
            // SAFETY: the callbacks of the application, with their context.
            unsafe { (c.describe_system)(c.context, keep, text) }
        })?)
    }

    fn devices(&self) -> Result<Devices, String> {
        let c = &self.callbacks;
        parse(&reply("describe_devices", |keep, text| {
            // SAFETY: as in `system`.
            unsafe { (c.describe_devices)(c.context, keep, text) }
        })?)
    }

    fn attach_current_thread(&self) {
        if let Err(error) = self
            .vm
            .attach_current_thread(|_| Ok::<(), jni::errors::Error>(()))
        {
            log::error!("thread not attached to the Java VM: {error}");
        }
    }

    fn min_buffer_size(&self, sample_rate: u32, channel_mask: i32, encoding: i32) -> i32 {
        let c = &self.callbacks;
        // SAFETY: as in `system`.
        unsafe { (c.min_buffer_size)(c.context, sample_rate, channel_mask, encoding) }
    }

    fn open_track(&self, request: &TrackRequest) -> Result<Box<dyn Track>, String> {
        let c = &self.callbacks;
        let mut track = std::ptr::null_mut();
        reply("open_track", |keep, text| {
            // SAFETY: as in `system`; `track` is writable.
            unsafe {
                (c.open_track)(
                    c.context,
                    request.device_id,
                    request.sample_rate,
                    request.encoding,
                    request.channel_mask,
                    request.buffer_bytes,
                    u32::from(request.hw_av_sync),
                    &mut track,
                    keep,
                    text,
                )
            }
        })?;
        if track.is_null() {
            return Err("open_track returned no AudioTrack".to_owned());
        }
        let track = self
            .vm
            .attach_current_thread(|env| {
                // SAFETY: the application hands over a global reference to
                // the AudioTrack, which the library deletes.
                Ok::<_, jni::errors::Error>(unsafe { env.global_from_raw::<JObject>(track.cast()) })
            })
            .map_err(track::describe)?;
        Ok(Box::new(JniTrack::new(
            self.vm.clone(),
            self.methods.clone(),
            self.callbacks,
            track,
        )))
    }

    fn set_bit_perfect_mixer(
        &self,
        device_id: i32,
        mixer: &MixerAttributes,
    ) -> Result<bool, String> {
        let c = &self.callbacks;
        let mut accepted = 0;
        reply("set_bit_perfect_mixer", |keep, text| {
            // SAFETY: as in `system`; `accepted` is writable.
            unsafe {
                (c.set_bit_perfect_mixer)(
                    c.context,
                    device_id,
                    mixer.sample_rate,
                    mixer.encoding,
                    mixer.channel_mask,
                    &mut accepted,
                    keep,
                    text,
                )
            }
        })?;
        Ok(accepted != 0)
    }

    fn preferred_mixer(&self, device_id: i32) -> Result<Option<MixerAttributes>, String> {
        let c = &self.callbacks;
        parse(&reply("preferred_mixer", |keep, text| {
            // SAFETY: as in `system`.
            unsafe { (c.preferred_mixer)(c.context, device_id, keep, text) }
        })?)
    }

    fn clear_mixer(&self, device_id: i32) {
        let c = &self.callbacks;
        // SAFETY: as in `system`.
        unsafe { (c.clear_mixer)(c.context, device_id) }
    }

    #[cfg(target_os = "android")]
    fn route_proxy(&self, proxy: JavaObject, device_id: i32) -> Result<bool, String> {
        let c = &self.callbacks;
        let mut routed = 0;
        reply("route_proxy", |keep, text| {
            // SAFETY: as in `system`; `routed` is writable, and the proxy is
            // a global reference OpenSL ES keeps valid.
            unsafe { (c.route_proxy)(c.context, proxy.0, device_id, &mut routed, keep, text) }
        })?;
        Ok(routed != 0)
    }

    #[cfg(target_os = "android")]
    fn proxy_status(&self, proxy: JavaObject) -> Result<TrackStatus, String> {
        self.vm
            .attach_current_thread(|env| {
                // SAFETY: OpenSL ES hands out a global reference to the
                // AudioTrack, which stays valid until it releases the proxy and
                // which no other wrapper owns: a `JObject` does not delete it.
                let proxy = unsafe { JObject::global_kind_from_raw(proxy.0.cast()) };
                track::status(env, &self.methods, &proxy)
            })
            .map_err(track::describe)
    }

    fn system_properties(&self) -> Result<String, String> {
        let c = &self.callbacks;
        reply("system_properties", |keep, text| {
            // SAFETY: as in `system`.
            unsafe { (c.system_properties)(c.context, keep, text) }
        })
    }

    fn audio_routes(&self) -> Result<Option<AudioRoutes>, String> {
        let c = &self.callbacks;
        parse(&reply("audio_routes", |keep, text| {
            // SAFETY: as in `system`.
            unsafe { (c.audio_routes)(c.context, keep, text) }
        })?)
    }

    fn framework_members(&self) -> Result<Option<Vec<ClassMembers>>, String> {
        let c = &self.callbacks;
        parse(&reply("framework_members", |keep, text| {
            // SAFETY: as in `system`.
            unsafe { (c.framework_members)(c.context, keep, text) }
        })?)
    }

    fn settings(&self) -> Result<Vec<SettingRow>, String> {
        let c = &self.callbacks;
        parse(&reply("settings", |keep, text| {
            // SAFETY: as in `system`.
            unsafe { (c.settings)(c.context, keep, text) }
        })?)
    }

    fn request_usb_permission(&self, device_name: &str) -> Result<(), String> {
        let c = &self.callbacks;
        let name = c_name(device_name)?;
        reply("request_usb_permission", |keep, text| {
            // SAFETY: as in `system`; `name` is NUL-terminated.
            unsafe { (c.request_usb_permission)(c.context, name.as_ptr(), keep, text) }
        })
        .map(drop)
    }

    fn open_usb_device(&self, device_name: &str) -> Result<i32, String> {
        let c = &self.callbacks;
        let name = c_name(device_name)?;
        let mut fd = -1;
        reply("open_usb_device", |keep, text| {
            // SAFETY: as in `system`; `name` is NUL-terminated and `fd`
            // writable.
            unsafe { (c.open_usb_device)(c.context, name.as_ptr(), &mut fd, keep, text) }
        })?;
        Ok(fd)
    }

    fn close_usb_device(&self, fd: i32) {
        let c = &self.callbacks;
        // SAFETY: as in `system`.
        unsafe { (c.close_usb_device)(c.context, fd) }
    }

    fn outputs_changed(&self) {
        let c = &self.callbacks;
        // SAFETY: as in `system`.
        unsafe { (c.outputs_changed)(c.context) }
    }
}
