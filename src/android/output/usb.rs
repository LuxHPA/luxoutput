// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Outputs of the user-space USB Audio Class driver.
//!
//! The driver works on the usbfs file descriptor of the `UsbDeviceConnection`
//! that Android opens once the app holds the USB permission, and bypasses the
//! Android audio stack; its transport and the USB Audio Class live in the
//! `uac` crate of the workspace. An output is listed for every attached USB
//! device with an audio interface that its quirks do not exclude, keyed by
//! its vendor and product id, with a number among equal devices; the usbfs
//! path is the name it opens by.
//!
//! Opening a device detaches the kernel driver from its audio interfaces,
//! and closing it gives them back, so the library opens a device only to
//! read it once its output is chosen and the permission is granted, on a
//! thread of its own, and for the length of a playback session. The
//! specifications come from the snapshot taken then.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::os::fd::BorrowedFd;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use luxoutput_pack::{DsdWord, WireFormat};
use luxoutput_uac::{
    Buffer, BusSpeed, Capabilities, Confirmation, Entity, FeedbackMode, Fill, Format, Packets,
    PathReport, Report, Source, StreamConfig, StreamFormat, SyncType, UacDevice, UacVersion,
    UsageType, VolumeChange, VolumeControl, VolumeListener, dsd_multiple, packet_interval,
    parse_rate_ranges,
};
use serde::{Deserialize, Serialize};

use super::{
    Availability, DeviceName, Granted, Opened, PathCertainty, Section, Stream, StreamPoll,
};
use crate::android::lock;
use crate::android::platform::{Platform, UsbDevice};
use crate::android::sink::Feed;
use crate::android::verify::{self, Certainty};
use crate::android::volume;
use crate::events::{self, Event};
use crate::format::FixedGain;
use crate::output::volume::step;
use crate::stream::Shared;

/// Audio queued in the kernel ahead of the DAC.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum BufferOption {
    Ms(u32),
    Frames(u32),
}

/// How a URB is cut into packets.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum PacketsOption {
    Default,
    Large,
    One,
    Two,
}

/// The bus speed of a device whose speed the kernel does not report.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum BusSpeedOption {
    Automatic,
    Full,
    High,
}

/// How the USB driver streams, as the app sets it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UsbOptions {
    buffer: BufferOption,
    packets: PacketsOption,
    bus_speed: BusSpeedOption,
    warm_up_ms: u32,
}

impl Default for UsbOptions {
    fn default() -> Self {
        UsbOptions {
            buffer: BufferOption::Ms(200),
            packets: PacketsOption::Default,
            bus_speed: BusSpeedOption::Automatic,
            warm_up_ms: 0,
        }
    }
}

impl UsbOptions {
    fn bus_speed(&self) -> BusSpeed {
        match self.bus_speed {
            BusSpeedOption::Automatic => BusSpeed::Automatic,
            BusSpeedOption::Full => BusSpeed::Full,
            BusSpeedOption::High => BusSpeed::High,
        }
    }

    /// The stream configuration; on Android its loop runs on the real-time
    /// thread of a silent stream.
    fn stream_config(&self) -> StreamConfig {
        #[cfg(target_os = "android")]
        let runner = Arc::new(super::aaudio::CallbackRunner);
        #[cfg(not(target_os = "android"))]
        let runner = Arc::new(luxoutput_uac::ThreadRunner);
        StreamConfig {
            buffer: match self.buffer {
                BufferOption::Ms(ms) => Buffer::Duration(Duration::from_millis(ms.into())),
                BufferOption::Frames(frames) => Buffer::Frames(frames),
            },
            packets: match self.packets {
                PacketsOption::Default => Packets::Default,
                PacketsOption::Large => Packets::Large,
                PacketsOption::One => Packets::One,
                PacketsOption::Two => Packets::Two,
            },
            warm_up: Duration::from_millis(self.warm_up_ms.into()),
            runner,
        }
    }
}

/// The failure of a session whose device is gone.
const DEVICE_LOST: &str = "device lost: the USB device was unplugged, reset or lost its power";

/// Bytes of the raw descriptors on each line of the diagnostic dump.
const DUMP_BYTES_PER_LINE: usize = 32;

pub(crate) fn device_name(device: &UsbDevice) -> DeviceName {
    DeviceName::usb_dac(
        device
            .product
            .clone()
            .unwrap_or_else(|| format!("{:04x}:{:04x}", device.vendor_id, device.product_id)),
    )
}

pub(crate) fn availability(device: &UsbDevice) -> Availability {
    if device.has_permission {
        Availability::Playable
    } else {
        Availability::Listed("the app needs the USB permission for the device".to_owned())
    }
}

/// Identity of the device, as Android reports it.
fn section(device: &UsbDevice) -> Section {
    let mut section = Section::new("USB device");
    section.item("usbfs path", device.name.clone());
    section.item(
        "Vendor and product id",
        format!("{:04x}:{:04x}", device.vendor_id, device.product_id),
    );
    section.item(
        "Manufacturer",
        device
            .manufacturer
            .clone()
            .unwrap_or_else(|| "not reported".to_owned()),
    );
    section.item(
        "Product",
        device
            .product
            .clone()
            .unwrap_or_else(|| "not reported".to_owned()),
    );
    section.item(
        "Version",
        device
            .version
            .clone()
            .unwrap_or_else(|| "not reported".to_owned()),
    );
    section.item("Audio interfaces", device.audio_interfaces.to_string());
    section.item(
        "Permission",
        if device.has_permission {
            "granted"
        } else {
            "not granted"
        },
    );
    section
}

/// The hardware volume of the DAC: the Feature Unit on its playback path.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HardwareVolume {
    pub(crate) has_volume: bool,
    pub(crate) has_mute: bool,
    pub(crate) min_db: Option<f64>,
    pub(crate) max_db: Option<f64>,
    pub(crate) step_db: Option<f64>,
    /// The volume the DAC reads back.
    pub(crate) db: Option<f64>,
    /// The mute the DAC reads back.
    pub(crate) muted: Option<bool>,
    /// The control the levels are those of.
    #[serde(skip)]
    pub(crate) control: Box<VolumeControl>,
}

impl HardwareVolume {
    /// The level in dB of the step that takes `gain`, when the range is known.
    pub(crate) fn level(&self, gain: FixedGain) -> Option<f64> {
        let steps = self.control.steps()?;
        let level = |step| self.control.step_level(step).unwrap_or_default();
        Some(level(step(gain, *steps.start(), *steps.end(), level)))
    }
}

fn read_volume(device: &UacDevice) -> Option<HardwareVolume> {
    let control = device.volume_control()?;
    let has_volume = !control.channels.is_empty();
    let has_mute = !control.mute_channels.is_empty();
    let db = has_volume.then(|| device.volume_db()).and_then(|read| {
        read.map_err(|error| log::warn!("hardware volume unreadable: {error}"))
            .ok()
    });
    let muted = has_mute.then(|| device.mute()).and_then(|read| {
        read.map_err(|error| log::warn!("hardware mute unreadable: {error}"))
            .ok()
    });
    Some(HardwareVolume {
        has_volume,
        has_mute,
        min_db: control.min_db(),
        max_db: control.max_db(),
        step_db: control.step_db(),
        db,
        muted,
        control: Box::new(control),
    })
}

/// What the driver read from a device.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    /// What the device plays.
    pub(crate) capabilities: Capabilities,
    /// The hardware volume, read when the snapshot was taken.
    pub(crate) volume: Option<HardwareVolume>,
    sections: Vec<Section>,
    /// The descriptors and what the driver derived from them, line by line,
    /// for the diagnostic log.
    pub(crate) dump: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum Probe {
    Reading,
    Read(Snapshot),
    Failed(String),
}

/// State of the USB outputs: who owns each device and the snapshots of the
/// devices read so far.
#[derive(Default)]
pub(crate) struct Usb {
    /// Held while a device is opened or closed, so that one device has one
    /// owner at a time.
    access: Mutex<()>,
    /// The device a playback session holds.
    active: Mutex<Option<String>>,
    probes: Mutex<HashMap<String, Probe>>,
    /// Signalled when a read ends.
    read: Condvar,
    options: Mutex<UsbOptions>,
}

impl Usb {
    /// Follows the attached devices: forgets the ones that left or lost the
    /// permission, and reads, on a thread of its own, `chosen`, the device
    /// of the chosen output, when it has the permission and was not read
    /// yet; a read detaches the device from Android. The platform is told
    /// when a read ends.
    pub(crate) fn refresh(
        &'static self,
        platform: &Arc<dyn Platform>,
        devices: &[UsbDevice],
        chosen: Option<&str>,
    ) {
        let mut probes = lock(&self.probes);
        probes.retain(|name, _| {
            devices
                .iter()
                .any(|device| &device.name == name && device.has_permission)
        });
        for device in devices
            .iter()
            .filter(|device| device.has_permission && chosen == Some(device.name.as_str()))
        {
            if probes.contains_key(&device.name) {
                continue;
            }
            probes.insert(device.name.clone(), Probe::Reading);
            let platform = platform.clone();
            let name = device.name.clone();
            let spawned = std::thread::Builder::new()
                .name("luxdroid-usb-probe".to_owned())
                .spawn(move || self.probe(platform, name));
            if let Err(error) = spawned {
                log::error!("USB device {} not read: {error}", device.name);
                probes.insert(
                    device.name.clone(),
                    Probe::Failed(format!("no thread to read it: {error}")),
                );
            }
        }
    }

    fn probe(&self, platform: Arc<dyn Platform>, name: String) {
        let read = {
            let _access = lock(&self.access);
            if lock(&self.active).as_deref() == Some(name.as_str()) {
                // Playback took the device first: it stays to be read.
                lock(&self.probes).remove(&name);
                self.read.notify_all();
                return;
            }
            log::info!("reading USB device {name}");
            let bus_speed = lock(&self.options).bus_speed();
            open_device(&platform, &name, bus_speed).map(|open| snapshot(&open.device))
        };
        let probe = match read {
            Ok(snapshot) => Probe::Read(snapshot),
            Err(error) => {
                log::error!("USB device {name} not read: {error}");
                Probe::Failed(error)
            }
        };
        if let Some(entry) = lock(&self.probes).get_mut(&name) {
            *entry = probe;
        }
        self.read.notify_all();
        platform.outputs_changed();
    }

    /// Takes the options of the app; a device read at another bus speed is
    /// read again.
    pub(crate) fn set_options(&self, options: UsbOptions) {
        let previous = std::mem::replace(&mut *lock(&self.options), options);
        if previous.bus_speed != options.bus_speed {
            lock(&self.probes).clear();
        }
    }

    pub(crate) fn probe_of(&self, name: &str) -> Option<Probe> {
        lock(&self.probes).get(name).cloned()
    }

    /// Waits up to `timeout` for the read of a device in progress to end.
    pub(crate) fn wait_read(&self, name: &str, timeout: Duration) {
        let probes = lock(&self.probes);
        let (_probes, waited) = self
            .read
            .wait_timeout_while(probes, timeout, |probes| {
                matches!(probes.get(name), Some(Probe::Reading))
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if waited.timed_out() {
            log::warn!("USB device {name} not read within {timeout:?}");
        }
    }
}

/// The specifications of a USB output: the identity, and what the driver
/// read from the device.
pub(crate) fn sections(usb: &Usb, device: &UsbDevice) -> Vec<Section> {
    let mut sections = vec![section(device)];
    if !device.has_permission {
        let mut pending = Section::new("USB Audio Class");
        pending.item(
            "Capabilities",
            "read from the device once the USB permission is granted",
        );
        sections.push(pending);
        return sections;
    }
    match usb.probe_of(&device.name) {
        Some(Probe::Read(snapshot)) => sections.extend(snapshot.sections),
        Some(Probe::Failed(error)) => {
            let mut failed = Section::new("USB Audio Class");
            failed.item("Capabilities", format!("not read: {error}"));
            sections.push(failed);
        }
        Some(Probe::Reading) => {
            let mut reading = Section::new("USB Audio Class");
            reading.item("Capabilities", "reading the device");
            sections.push(reading);
        }
        None => {
            let mut unread = Section::new("USB Audio Class");
            unread.item(
                "Capabilities",
                "read from the device once its LuxDroid USB driver is chosen",
            );
            sections.push(unread);
        }
    }
    sections
}

/// The Java `UsbDeviceConnection`, closed on drop.
struct Connection {
    platform: Arc<dyn Platform>,
    fd: i32,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.platform.close_usb_device(self.fd);
    }
}

/// A device open in the driver. The driver owns a duplicate of the usbfs
/// descriptor of the connection; it is dropped first, so it releases the
/// interfaces and gives them back to the kernel driver before the
/// connection closes.
struct OpenDevice {
    device: UacDevice,
    _connection: Connection,
}

fn open_device(
    platform: &Arc<dyn Platform>,
    name: &str,
    bus_speed: BusSpeed,
) -> Result<OpenDevice, String> {
    let fd = platform.open_usb_device(name)?;
    let connection = Connection {
        platform: platform.clone(),
        fd,
    };
    log::info!("USB device {name} open, usbfs descriptor {fd}");
    // SAFETY: the connection keeps the descriptor open while it is borrowed.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let owned = rustix::io::fcntl_dupfd_cloexec(borrowed, 0)
        .map_err(|error| format!("usbfs descriptor {fd} not duplicated: {error}"))?;
    let device =
        UacDevice::open(owned, bus_speed).map_err(|error| format!("USB device {name}: {error}"))?;
    Ok(OpenDevice {
        device,
        _connection: connection,
    })
}

/// Prepares the selected playback path before the first packet: the
/// hardware volume goes to `db`, or without one to the lowest level of its
/// range the player tells apart from mute, at most 0 dB, and its mute to
/// `muted`; only then the rest of the path goes to neutral, so the DAC never
/// plays louder than the player. A hardware volume that cannot be set leaves
/// the volume as found and nothing on the path is raised. In a `software`
/// session of the player the player attenuates the samples and the hardware
/// volume goes to 0 dB, as far as its range goes.
fn prepare_volume(
    device: &UacDevice,
    name: &str,
    db: Option<f64>,
    muted: bool,
    live: bool,
    software: bool,
) -> Result<PathReport, String> {
    let level = device
        .volume_control()
        .filter(|control| !control.channels.is_empty())
        .and_then(|control| control.min_db().zip(control.max_db()))
        .map(|(min_db, max_db)| match db {
            _ if software => 0.0_f64.clamp(min_db, max_db),
            Some(db) => db,
            None => min_db.max(volume::GAIN_FLOOR_DB).min(max_db.min(0.0)),
        });
    // Only the player attenuates the samples, when the DAC has no volume or
    // in a software session.
    match device.open_path(level, Some(muted), live && (software || level.is_none())) {
        Ok(report) => Ok(report),
        Err(luxoutput_uac::Error::DeviceLost) => Err(DEVICE_LOST.to_owned()),
        Err(error) => {
            log::warn!("hardware volume not set to {level:?} dB, left as found: {error}");
            device
                .open_path(None, Some(muted), false)
                .map_err(|error| driver_error(name, error))
        }
    }
}

/// Puts the playback path of the device `name` back as [`prepare_volume`]
/// found it.
fn put_back(device: &UacDevice, path: &PathReport, name: &str) {
    if let Err(error) = device.restore_path(path) {
        log::warn!("the playback path of {name} not put back as found: {error}");
    }
}

/// The volume and mute a DAC holds at an open of the player, when it lowered
/// them while it was closed or reopening: a volume below the one the player
/// last read of it, or a mute. A DAC that went louder is not followed, and
/// takes the level of the player again. Nothing at the first open of the
/// player, whose volume starts from its lowest step.
fn lowered_while_closed(device: &UacDevice) -> Option<VolumeChange> {
    let known = volume::known()?;
    let unit = device.volume_control()?.unit;
    let read = read_volume(device)?;
    // A control that does not read back tells no change.
    if read.db.is_some() != known.db.is_some() || read.muted.is_some() != known.muted.is_some() {
        return None;
    }
    let lower = matches!((read.db, known.db), (Some(read), Some(known)) if read < known);
    let higher = matches!((read.db, known.db), (Some(read), Some(known)) if read > known);
    let muted = read.muted == Some(true) && known.muted == Some(false);
    let unmuted = read.muted == Some(false) && known.muted == Some(true);
    if higher || unmuted {
        log::info!(
            "the DAC went louder while closed, {:?} dB muted {:?}: back to the level of the player",
            read.db,
            read.muted
        );
        return None;
    }
    (lower || muted).then_some(VolumeChange {
        unit,
        db: read.db,
        muted: read.muted,
        volume_changed: lower,
        mute_changed: muted,
    })
}

/// The failure of a request to the driver for the device `name`.
fn driver_error(name: &str, error: luxoutput_uac::Error) -> String {
    match error {
        luxoutput_uac::Error::DeviceLost => DEVICE_LOST.to_owned(),
        error => format!("USB device {name}: {error}"),
    }
}

/// Tells the player what it read of the hardware volume.
fn known(volume: &Option<HardwareVolume>) {
    if let Some(read) = volume {
        volume::read(volume::DacRead {
            db: read.db,
            muted: read.muted,
        });
    }
}

fn khz(rate: u32) -> String {
    format!("{}", f64::from(rate) / 1000.0)
}

/// How the samples of a stream format go on the wire.
fn wire_text(wire: WireFormat) -> String {
    match wire {
        WireFormat::Pcm {
            subslot,
            bits,
            big_endian,
        } => format!(
            "{bits}-bit {}PCM in {subslot}-byte subslots",
            if big_endian { "big-endian " } else { "" }
        ),
        WireFormat::Dop { subslot } => format!("DoP in {subslot}-byte subslots"),
        WireFormat::Dsd { word, bit_reversed } => format!(
            "native DSD in {}{}",
            match word {
                DsdWord::U8 => "8-bit words",
                DsdWord::U16Le => "16-bit little-endian words",
                DsdWord::U16Be => "16-bit big-endian words",
                DsdWord::U32Le => "32-bit little-endian words",
                DsdWord::U32Be => "32-bit big-endian words",
            },
            if bit_reversed { ", bits reversed" } else { "" }
        ),
    }
}

fn speed_text(device: &UacDevice) -> String {
    let speed = if device.high_speed() {
        "high speed"
    } else {
        "full speed"
    };
    match device.speed() {
        Some(reported) => format!("{speed}, reported by the kernel ({reported:?})"),
        None if device.speed_from_options() => {
            format!("{speed}, set in the USB options: the kernel does not report the link speed")
        }
        None => format!(
            "{speed}, assumed from the descriptors: the kernel does not report the link speed"
        ),
    }
}

fn formats_section(capabilities: &Capabilities) -> Section {
    let mut section = Section::new("Playback formats");
    let formats = capabilities.formats();
    let mut bits: Vec<u8> = formats
        .iter()
        .filter_map(|format| match format {
            Format::Pcm { bits, .. } => Some(*bits),
            _ => None,
        })
        .collect();
    bits.dedup();
    section.item(
        "PCM bit depths",
        if bits.is_empty() {
            "none".to_owned()
        } else {
            crate::android::names::list(&bits)
        },
    );
    let native = formats.iter().any(|f| matches!(f, Format::Dsd { .. }));
    let dop = formats.iter().any(|f| matches!(f, Format::Dop { .. }));
    section.item(
        "DSD",
        match (native, dop) {
            (true, true) => "native DSD and DoP",
            (true, false) => "native DSD",
            (false, true) => "DoP only: no native DSD alternate setting",
            (false, false) => "none",
        },
    );
    for stream in &capabilities.streams {
        section.item(
            format!(
                "Interface {} alt {}, {} channels",
                stream.interface, stream.alt_setting, stream.channels
            ),
            format!("{}: {}", wire_text(stream.wire), stream_rates(stream)),
        );
    }
    section
}

fn stream_rates(stream: &StreamFormat) -> String {
    let rates: Vec<String> = stream
        .formats()
        .iter()
        .map(|format| match *format {
            Format::Pcm { rate, .. } => khz(rate),
            Format::Dop { rate } | Format::Dsd { rate } => match dsd_multiple(rate) {
                Some(multiple) if !rate.is_multiple_of(44_100) => format!("DSD{multiple}×48k"),
                Some(multiple) => format!("DSD{multiple}"),
                None => format!("DSD at {rate} Hz"),
            },
        })
        .collect();
    match stream.wire {
        WireFormat::Pcm { .. } => format!("{} kHz", rates.join(", ")),
        _ => rates.join(", "),
    }
}

fn endpoints_section(device: &UacDevice) -> Section {
    let mut section = Section::new("Endpoints and feedback");
    let function = device.function();
    for alt in function.alts.iter().filter(|alt| alt.is_playback()) {
        let shift = if function.version == UacVersion::V1 && !device.high_speed() {
            0
        } else {
            u32::from(alt.interval.clamp(1, 16)) - 1
        };
        let period_us = packet_interval(device.high_speed(), shift).as_micros();
        let sync = match alt.sync_type {
            SyncType::Asynchronous => match &alt.feedback {
                Some(feedback) => format!(
                    "asynchronous, explicit feedback on endpoint {:#04x} in {}",
                    feedback.address,
                    if feedback.max_packet_size >= 4 {
                        "16.16"
                    } else {
                        "10.14"
                    }
                ),
                None => match function.alts.iter().find(|capture| {
                    !capture.is_playback() && capture.usage_type == UsageType::ImplicitFeedbackData
                }) {
                    Some(capture) => format!(
                        "asynchronous, implicit feedback from capture endpoint {:#04x}",
                        capture.endpoint_address
                    ),
                    None => "asynchronous without feedback: the host clock paces it".to_owned(),
                },
            },
            SyncType::Adaptive => "adaptive: the DAC follows the host clock".to_owned(),
            SyncType::Synchronous => "synchronous to the bus clock".to_owned(),
            SyncType::None => "no synchronization type".to_owned(),
        };
        section.item(
            format!("Interface {} alt {}", alt.interface, alt.alt_setting),
            format!(
                "endpoint {:#04x}, up to {} bytes every {} µs; {sync}",
                alt.endpoint_address, alt.max_payload, period_us
            ),
        );
    }
    section
}

fn access_text(access: luxoutput_uac::Access) -> &'static str {
    match access {
        luxoutput_uac::Access::None => "absent",
        luxoutput_uac::Access::Read => "read-only",
        luxoutput_uac::Access::ReadWrite => "read-write",
    }
}

fn clocks_section(device: &UacDevice) -> Section {
    let mut section = Section::new("Clocks");
    let function = device.function();
    if function.version == UacVersion::V1 {
        let controlled = function
            .alts
            .iter()
            .filter(|alt| alt.is_playback())
            .any(|alt| alt.rate_control);
        section.item(
            "Topology",
            if controlled {
                "USB Audio 1.0: the rate is set on the endpoint and read back from it"
            } else {
                "USB Audio 1.0 without a sampling frequency control: each alternate setting plays the rate of its descriptor"
            },
        );
        return section;
    }
    let terminals: Vec<String> = function
        .alts
        .iter()
        .filter(|alt| alt.is_playback())
        .map(|alt| alt.terminal_link)
        .fold(Vec::new(), |mut terminals, terminal| {
            if !terminals.contains(&terminal) {
                terminals.push(terminal);
            }
            terminals
        })
        .into_iter()
        .map(|terminal| match function.terminal_clock(terminal) {
            Some(clock) => format!("terminal {terminal} on clock entity {clock}"),
            None => format!("terminal {terminal} without a clock"),
        })
        .collect();
    section.item("Playback terminals", terminals.join("; "));
    for entity in &function.entities {
        match entity {
            Entity::ClockSource {
                id,
                attributes,
                frequency,
                validity,
            } => {
                let kind = match attributes & 0x03 {
                    0 => "external",
                    1 => "internal fixed",
                    2 => "internal variable",
                    _ => "internal programmable",
                };
                let sof = if attributes & 0x04 != 0 {
                    ", synchronized to the start of frame"
                } else {
                    ""
                };
                let rates = device
                    .clock_ranges_raw()
                    .iter()
                    .find(|(clock, _)| clock == id)
                    .map(|(_, raw)| parse_rate_ranges(raw))
                    .map(|ranges| {
                        ranges
                            .iter()
                            .map(|range| {
                                if range.min == range.max {
                                    khz(range.min)
                                } else {
                                    format!(
                                        "{} to {} in steps of {}",
                                        khz(range.min),
                                        khz(range.max),
                                        khz(range.res)
                                    )
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                            + " kHz"
                    })
                    .unwrap_or_else(|| "not reported".to_owned());
                section.item(
                    format!("Clock source {id}"),
                    format!(
                        "{kind}{sof}; frequency control {}, validity control {}; rates {rates}",
                        access_text(*frequency),
                        access_text(*validity)
                    ),
                );
            }
            Entity::ClockSelector {
                id,
                sources,
                selector,
            } => section.item(
                format!("Clock selector {id}"),
                format!(
                    "inputs {}; selector control {}",
                    crate::android::names::list(sources),
                    access_text(*selector)
                ),
            ),
            Entity::ClockMultiplier {
                id,
                source,
                numerator,
                denominator,
            } => section.item(
                format!("Clock multiplier {id}"),
                format!(
                    "on clock entity {source}; numerator control {}, denominator control {}",
                    access_text(*numerator),
                    access_text(*denominator)
                ),
            ),
            _ => {}
        }
    }
    section
}

fn volume_section(device: &UacDevice, volume: Option<&HardwareVolume>) -> Section {
    let mut section = Section::new("Hardware volume");
    let (Some(control), Some(volume)) = (device.volume_control(), volume) else {
        section.item(
            "Feature Unit",
            "none: the playback path has no volume or mute control",
        );
        return section;
    };
    section.item(
        "Feature Unit",
        format!(
            "unit {}, {}",
            control.unit,
            match control.channels.as_slice() {
                [] => "no volume control".to_owned(),
                [0] => "master channel".to_owned(),
                channels => format!("channels {}", crate::android::names::list(channels)),
            }
        ),
    );
    if volume.has_volume {
        section.item(
            "Range",
            match (volume.min_db, volume.max_db, volume.step_db) {
                (Some(min), Some(max), Some(step)) => {
                    format!("{min:.2} to {max:.2} dB in steps of {step:.2} dB")
                }
                _ => "not reported".to_owned(),
            },
        );
        section.item(
            "Volume",
            volume
                .db
                .map_or("unreadable".to_owned(), |db| format!("{db:.2} dB")),
        );
    }
    section.item(
        "Mute",
        match (volume.has_mute, volume.muted) {
            (false, _) => "no mute control",
            (true, Some(true)) => "on",
            (true, Some(false)) => "off",
            (true, None) => "unreadable",
        },
    );
    section
}

fn snapshot(device: &UacDevice) -> Snapshot {
    let function = device.function();
    let mut class = Section::new("USB Audio Class");
    class.item(
        "Version",
        match function.version {
            UacVersion::V1 => "USB Audio 1.0",
            UacVersion::V2 => "USB Audio 2.0",
        },
    );
    class.item("Link speed", speed_text(device));
    class.item(
        "Interfaces",
        format!(
            "AudioControl {}, all claimed: {}",
            function.control_interface,
            crate::android::names::list(&function.interfaces())
        ),
    );
    let quirk_list = device.quirks().descriptions();
    class.item(
        "Quirks",
        if quirk_list.is_empty() {
            "none".to_owned()
        } else {
            quirk_list.join("; ")
        },
    );
    let volume = read_volume(device);
    let sections = vec![
        class,
        formats_section(device.capabilities()),
        clocks_section(device),
        endpoints_section(device),
        volume_section(device, volume.as_ref()),
    ];
    let capabilities = device.capabilities().clone();
    let mut dump = Vec::new();
    let raw = device.raw_descriptors();
    dump.push(format!("descriptors, {} bytes:", raw.len()));
    dump.extend(device.descriptors().to_string().lines().map(str::to_owned));
    dump.extend(function.to_string().lines().map(str::to_owned));
    dump.push("capabilities:".to_owned());
    dump.extend(device.capabilities().to_string().lines().map(str::to_owned));
    for (offset, chunk) in raw.chunks(DUMP_BYTES_PER_LINE).enumerate() {
        let mut line = format!("raw {:04x}:", offset * DUMP_BYTES_PER_LINE);
        for byte in chunk {
            let _ = write!(line, " {byte:02x}");
        }
        dump.push(line);
    }
    for (clock, range) in device.clock_ranges_raw() {
        let mut line = format!("clock {clock} range:");
        for byte in range {
            let _ = write!(line, " {byte:02x}");
        }
        dump.push(line);
    }
    Snapshot {
        capabilities,
        volume,
        sections,
        dump,
    }
}

/// Plays the audio the player writes, already in the wire format of the
/// stream. Where the player wrote nothing yet the feed hands silence.
struct LiveSource {
    feed: Feed,
}

impl Source for LiveSource {
    fn fill(&mut self, out: &mut [u8]) -> Fill {
        self.feed.read(out);
        Fill::Data(out.len())
    }
}

struct UsbStream {
    usb: &'static Usb,
    name: String,
    channels: u8,
    /// What the player plays, as the facts name it.
    content: String,
    /// Bits of the PCM samples, for PCM.
    pcm_bits: Option<u32>,
    /// The player sets the volume on the samples.
    software_volume: bool,
    /// How the playback path of the DAC was left.
    path: PathReport,
    /// The stream plays a test file, whose close puts the path back as found.
    test_file: bool,
    format: Format,
    wire: WireFormat,
    /// The ring of the output, once the stream started.
    ring: Option<Arc<Shared>>,
    /// The wire frames the kernel queues ahead of the DAC.
    queued: u64,
    device: Option<OpenDevice>,
    stream: Option<luxoutput_uac::Stream>,
    confirmation: Option<Confirmation>,
    report: Option<Report>,
    volume: Option<HardwareVolume>,
    /// The last change the DAC made on its own, for `volume`.
    changed: Arc<Mutex<Option<VolumeChange>>>,
    feedback_logged: bool,
    ended: Option<Result<(), String>>,
    /// The certainty of the path, decided again once the stream confirms
    /// what it plays.
    path_certainty: PathCertainty<bool>,
}

/// Opens the device of a USB output for the player, which writes stereo
/// `format` in exactly `wire`; the DAC must take that wire format for the
/// format, or the open is refused. With `hardware_volume` the player sets
/// the volume with the control of the DAC, where it has one; otherwise on the
/// samples, with the control at 0 dB. A `test_file` starts from the lowest
/// step of the hardware volume, and the close puts the playback path back as
/// found. The stream starts in [`Stream::start`].
pub(crate) fn open_live(
    usb: &'static Usb,
    platform: &Arc<dyn Platform>,
    device: &UsbDevice,
    format: Format,
    wire: WireFormat,
    hardware_volume: bool,
    test_file: bool,
) -> Result<Opened, String> {
    let software = !hardware_volume;
    let (open, hardware, path) = {
        let _access = lock(&usb.access);
        let bus_speed = lock(&usb.options).bus_speed();
        let mut open = open_device(platform, &device.name, bus_speed)?;
        open.device
            .select_path(format, 2)
            .map_err(|error| driver_error(&device.name, error))?;
        let path = if test_file {
            prepare_volume(&open.device, &device.name, None, false, false, false)?
        } else {
            let (db, muted) = match lowered_while_closed(&open.device) {
                Some(change) => {
                    let range = open
                        .device
                        .volume_control()
                        .and_then(|control| control.min_db().zip(control.max_db()));
                    if let Some(followed) = volume::follow(&change, range) {
                        events::send(Event::Volume { followed });
                    }
                    (change.db, change.muted.unwrap_or(false))
                }
                None => volume::current(),
            };
            prepare_volume(&open.device, &device.name, db, muted, true, software)?
        };
        let hardware = read_volume(&open.device);
        if !test_file {
            known(&hardware);
        }
        lock(&usb.probes).insert(device.name.clone(), Probe::Read(snapshot(&open.device)));
        let selected = open
            .device
            .capabilities()
            .select(format, 2)
            .map(|(stream, _)| stream.wire);
        if selected != Some(wire) {
            if test_file {
                put_back(&open.device, &path, &device.name);
            }
            return Err(format!(
                "the DAC plays {format} as {}, not as {}",
                selected.map_or_else(|| "nothing".to_owned(), wire_text),
                wire_text(wire)
            ));
        }
        *lock(&usb.active) = Some(device.name.clone());
        (open, hardware, path)
    };
    log::info!("the player plays as {format}, {}", wire_text(wire));
    let stream = UsbStream {
        usb,
        name: device.name.clone(),
        channels: 2,
        content: format!("{format}, {}", wire_text(wire)),
        pcm_bits: match wire {
            WireFormat::Pcm { bits, .. } => Some(u32::from(bits)),
            WireFormat::Dop { .. } | WireFormat::Dsd { .. } => None,
        },
        // The player takes the volume of the DAC only with a range, and when
        // it sets the volume with it; a test file plays as it is.
        software_volume: !test_file
            && (software
                || hardware.as_ref().is_none_or(|hardware| {
                    !hardware.has_volume || hardware.min_db.is_none() || hardware.max_db.is_none()
                })),
        path,
        test_file,
        format,
        wire,
        ring: None,
        queued: 0,
        volume: hardware,
        device: Some(open),
        stream: None,
        confirmation: None,
        report: None,
        changed: Arc::default(),
        feedback_logged: false,
        ended: None,
        path_certainty: PathCertainty::default(),
    };
    let granted = stream.granted();
    Ok(Opened {
        stream: Box::new(stream),
        granted,
    })
}

impl UsbStream {
    /// Closes the device, which gives it back to the kernel driver.
    fn release(&mut self) {
        if let Some(stream) = self.stream.take() {
            self.finish(stream.stop());
        }
        if let Some(open) = self.device.take() {
            let _access = lock(&self.usb.access);
            // A test file leaves the DAC as it found it, once nothing plays.
            if self.test_file {
                put_back(&open.device, &self.path, &self.name);
            }
            if !matches!(self.ended, Some(Err(_))) {
                lock(&self.usb.probes)
                    .insert(self.name.clone(), Probe::Read(snapshot(&open.device)));
            }
            drop(open);
            *lock(&self.usb.active) = None;
            log::info!("USB device {} released", self.name);
        }
    }

    fn finish(&mut self, outcome: luxoutput_uac::Result<Report>) {
        let ended = match outcome {
            Ok(report) => {
                log_report(&report);
                self.report = Some(report);
                Ok(())
            }
            Err(luxoutput_uac::Error::DeviceLost) => Err(DEVICE_LOST.to_owned()),
            Err(error) => Err(error.to_string()),
        };
        self.ended.get_or_insert(ended);
    }

    /// The evidence about the path to the DAC, before the gaps of the
    /// stream.
    fn path_evidence(&self) -> verify::Evidence {
        verify::usb(
            self.confirmation.as_ref(),
            self.pcm_bits,
            self.software_volume,
            &self.path.active,
        )
    }

    /// The gaps of the stream: the DAC runs dry when the stream misses its
    /// packets, and hears silence when the ring runs empty.
    fn gaps(&self) -> verify::Gaps {
        let report = self.report.as_ref();
        verify::Gaps {
            lost_packets: report.map_or(0, |report| report.packet_errors + report.short_packets),
            ..verify::Gaps::underruns(self.ring.as_deref())
        }
    }

    fn facts(&self) -> Vec<(String, String)> {
        let mut facts = vec![
            (
                "Driver".to_owned(),
                "LuxDroid USB Audio Class driver over usbfs".to_owned(),
            ),
            ("Player".to_owned(), self.content.clone()),
            ("Played as".to_owned(), self.format.to_string()),
            ("On the wire".to_owned(), wire_text(self.wire)),
        ];
        match self.format {
            Format::Dsd { .. } => facts.push((
                "DSD path".to_owned(),
                "native DSD: the DAC has a native DSD alternate setting for the rate".to_owned(),
            )),
            Format::Dop { rate } => facts.push((
                "DSD path".to_owned(),
                if self.device.as_ref().is_some_and(|open| {
                    open.device
                        .capabilities()
                        .formats()
                        .contains(&Format::Dsd { rate })
                }) {
                    "DoP, as the player asks: the DAC also has a native DSD alternate setting for the rate"
                } else {
                    "DoP: the DAC has no native DSD alternate setting for the rate"
                }
                .to_owned(),
            )),
            Format::Pcm { .. } => {}
        }
        facts.push((
            "Queue".to_owned(),
            self.confirmation
                .as_ref()
                .map_or("not started yet".to_owned(), |confirmation| {
                    format!(
                        "{:.1} ms in URBs of {:.3} ms",
                        confirmation.queue.as_secs_f64() * 1e3,
                        confirmation.urb_duration.as_secs_f64() * 1e3
                    )
                }),
        ));
        if let Some(open) = &self.device {
            facts.push(("Link speed".to_owned(), speed_text(&open.device)));
        }
        let Some(confirmation) = &self.confirmation else {
            return facts;
        };
        facts.push((
            "Alternate setting".to_owned(),
            format!(
                "interface {} alt {}{}",
                confirmation.interface,
                confirmation.alt_setting,
                match confirmation.active_alt_setting {
                    Some(active) => format!(", the DAC reports alt {active} active"),
                    None => String::new(),
                }
            ),
        ));
        facts.push((
            "Clock".to_owned(),
            if confirmation.clock_read_back {
                format!(
                    "set to {} Hz, read back {} Hz",
                    confirmation.clock_rate, confirmation.clock_rate_read
                )
            } else {
                format!(
                    "{} Hz, fixed by the descriptor and not readable",
                    confirmation.clock_rate
                )
            },
        ));
        facts.push((
            "Clock valid".to_owned(),
            match confirmation.clock_valid {
                Some(true) => "yes",
                Some(false) => "no",
                None => "not reported",
            }
            .to_owned(),
        ));
        facts.push((
            "Feedback".to_owned(),
            match confirmation.feedback {
                FeedbackMode::Explicit { endpoint } => format!(
                    "explicit, endpoint {endpoint:#04x}{}",
                    match self
                        .report
                        .as_ref()
                        .and_then(|report| report.feedback_shift)
                    {
                        Some(shift) => format!(", format shift {shift}"),
                        None => ", format not detected yet".to_owned(),
                    }
                ),
                FeedbackMode::Implicit { endpoint } => {
                    format!("implicit, from capture endpoint {endpoint:#04x}")
                }
                FeedbackMode::None => "none: the host clock paces the stream".to_owned(),
            },
        ));
        if let Some(report) = &self.report {
            facts.push((
                "Rate of the DAC".to_owned(),
                match (report.feedback_mean_hz, report.feedback_ppm()) {
                    (Some(mean), Some(ppm)) => format!(
                        "{mean:.3} Hz, {ppm:+.1} ppm from nominal (mean once the feedback settled)"
                    ),
                    _ => "not measured yet".to_owned(),
                },
            ));
            let margin = report.min_headroom_ms;
            facts.push((
                "Queue margin".to_owned(),
                if margin > report.confirmation.queue.as_secs_f64() * 1000.0 {
                    "not measured yet".to_owned()
                } else {
                    format!("lowest {margin:.1} ms of audio ahead of the DAC")
                },
            ));
            if let Some(status) = self.ring.as_ref().map(|ring| ring.status()) {
                facts.push((
                    "Underruns".to_owned(),
                    format!(
                        "{} (the DAC ran dry), {} (the ring ran empty)",
                        status.device_underruns,
                        status.underruns - status.device_underruns
                    ),
                ));
            }
            facts.push((
                "Lost packets".to_owned(),
                format!(
                    "{} failed, {} short, {} limited to the endpoint size",
                    report.packet_errors, report.short_packets, report.clamped
                ),
            ));
            facts.push((
                "Sent".to_owned(),
                format!(
                    "{} frames, {} bytes in {} URBs over {:.1} s",
                    report.frames,
                    report.bytes,
                    report.urbs,
                    report.elapsed.as_secs_f64()
                ),
            ));
        }
        facts.push((
            "Hardware volume".to_owned(),
            match &self.volume {
                None => "none".to_owned(),
                Some(volume) => format!(
                    "{}, mute {}",
                    volume
                        .db
                        .map_or("no volume control".to_owned(), |db| format!("{db:.2} dB")),
                    match volume.muted {
                        Some(true) => "on",
                        Some(false) => "off",
                        None if volume.has_mute => "unreadable",
                        None => "absent",
                    }
                ),
            },
        ));
        facts
    }
}

fn log_report(report: &Report) {
    log::info!(
        "USB stream summary: {} frames, {} bytes, {} URBs in {:.3} s",
        report.frames,
        report.bytes,
        report.urbs,
        report.elapsed.as_secs_f64()
    );
    log::info!(
        "USB stream summary: feedback mean {:?} Hz ({:?} ppm), min {:?} Hz, max {:?} Hz, accepted {}, rejected {}, shift {:?}",
        report.feedback_mean_hz,
        report.feedback_ppm(),
        report.feedback_min_hz,
        report.feedback_max_hz,
        report.feedback_accepted,
        report.feedback_rejected,
        report.feedback_shift
    );
    log::info!(
        "USB stream summary: packet errors {}, short packets {}, starved {}, underrun frames {}, clamped {}, lowest queue margin {:.2} ms, clean {}",
        report.packet_errors,
        report.short_packets,
        report.starved,
        report.underrun_frames,
        report.clamped,
        report.min_headroom_ms,
        report.clean()
    );
}

impl Stream for UsbStream {
    fn start(&mut self, feed: Feed) -> Result<(), String> {
        let open = self
            .device
            .as_ref()
            .ok_or_else(|| "the USB device is closed".to_owned())?;
        if self.stream.is_some() {
            return Err("the stream has already started".to_owned());
        }
        self.ring = Some(feed.shared().clone());
        let source = Box::new(LiveSource { feed });
        // A change the DAC makes to its volume moves the player, except in a
        // test file, and the volume of the session follows.
        let changed = self.changed.clone();
        let test_file = self.test_file;
        let range = self
            .volume
            .as_ref()
            .and_then(|volume| volume.min_db.zip(volume.max_db));
        let listener: VolumeListener = Box::new(move |change| {
            if !test_file && let Some(followed) = volume::follow(change, range) {
                events::send(Event::Volume { followed });
            }
            *lock(&changed) = Some(change.clone());
        });
        let config = lock(&self.usb.options).stream_config();
        let stream = open
            .device
            .start(self.format, self.channels, config, source, Some(listener))
            .map_err(|error| match error {
                luxoutput_uac::Error::DeviceLost => DEVICE_LOST.to_owned(),
                error => error.to_string(),
            })?;
        let confirmation = stream.confirmation().clone();
        self.queued =
            (confirmation.queue.as_secs_f64() * f64::from(confirmation.clock_rate)) as u64;
        self.confirmation = Some(confirmation);
        self.stream = Some(stream);
        Ok(())
    }

    fn poll(&mut self) -> StreamPoll {
        if let Some(stream) = &self.stream {
            if stream.is_finished() {
                if let Some(stream) = self.stream.take() {
                    self.finish(stream.wait());
                }
            } else {
                let report = stream.report();
                if !self.feedback_logged && report.feedback_mean_hz.is_some() {
                    self.feedback_logged = true;
                    log::info!(
                        "feedback settled: shift {:?}, {:?} Hz, {:?} ppm, {} values accepted, {} rejected",
                        report.feedback_shift,
                        report.feedback_mean_hz,
                        report.feedback_ppm(),
                        report.feedback_accepted,
                        report.feedback_rejected
                    );
                }
                self.report = Some(report);
                if let Some(change) = lock(&self.changed).take()
                    && let Some(volume) = &mut self.volume
                {
                    volume.db = change.db;
                    volume.muted = change.muted;
                }
            }
        }
        let report = self.report.as_ref();
        // The audio counts the silence the stream padded, less what the
        // kernel still queues.
        let frames_played = report.map_or(0, |report| {
            (report.frames + report.underrun_frames).saturating_sub(self.queued)
        });
        let failure = self.ended.as_ref().and_then(|ended| ended.clone().err());
        StreamPoll {
            frames_played,
            device_lost: failure.as_deref() == Some(DEVICE_LOST),
            failure,
            hardware_volume: self.volume.clone(),
        }
    }

    fn underruns(&self) -> u64 {
        self.report.as_ref().map_or(0, |report| report.starved)
    }

    fn granted(&self) -> Granted {
        Granted {
            facts: self.facts(),
            evidence: self.path_evidence().with_gaps(self.gaps()),
        }
    }

    fn certainty(&mut self) -> Certainty {
        let gaps = self.gaps();
        // The path is decided once the stream confirmed what it plays.
        let confirmed = self.confirmation.is_some();
        let mut path = std::mem::take(&mut self.path_certainty);
        let certainty = path.get(confirmed, || self.path_evidence().certainty);
        self.path_certainty = path;
        gaps.certainty(certainty)
    }

    fn stop(&mut self) {
        self.release();
    }

    fn set_hardware_volume(
        &mut self,
        db: Option<f64>,
        muted: Option<bool>,
    ) -> Result<HardwareVolume, String> {
        let open = self
            .device
            .as_ref()
            .ok_or_else(|| "the USB device is closed".to_owned())?;
        if let Some(db) = db {
            open.device
                .set_volume_db(db)
                .map_err(|error| format!("hardware volume not set to {db:.2} dB: {error}"))?;
        }
        if let Some(muted) = muted {
            open.device
                .set_mute(muted)
                .map_err(|error| format!("hardware mute not set to {muted}: {error}"))?;
        }
        self.volume = read_volume(&open.device);
        // The level of a test file stays out of what the player knows of the DAC.
        if !self.test_file {
            known(&self.volume);
        }
        self.volume
            .clone()
            .ok_or_else(|| "the DAC has no hardware volume".to_owned())
    }
}

impl Drop for UsbStream {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use luxoutput_uac::{Subrange, VolumeScale};

    use super::*;
    use crate::android::platform::{
        AudioRoutes, ClassMembers, Devices, MixerAttributes, SettingRow, SystemInfo, Track,
        TrackRequest,
    };

    /// The platform of a read that never reaches the device.
    struct Untouched;

    impl Platform for Untouched {
        fn system(&self) -> Result<SystemInfo, String> {
            unreachable!()
        }
        fn devices(&self) -> Result<Devices, String> {
            unreachable!()
        }
        fn attach_current_thread(&self) {
            unreachable!()
        }
        fn min_buffer_size(&self, _: u32, _: i32, _: i32) -> i32 {
            unreachable!()
        }
        fn open_track(&self, _: &TrackRequest) -> Result<Box<dyn Track>, String> {
            unreachable!()
        }
        fn set_bit_perfect_mixer(&self, _: i32, _: &MixerAttributes) -> Result<bool, String> {
            unreachable!()
        }
        fn preferred_mixer(&self, _: i32) -> Result<Option<MixerAttributes>, String> {
            unreachable!()
        }
        fn clear_mixer(&self, _: i32) {
            unreachable!()
        }
        fn system_properties(&self) -> Result<String, String> {
            unreachable!()
        }
        fn audio_routes(&self) -> Result<Option<AudioRoutes>, String> {
            unreachable!()
        }
        fn framework_members(&self) -> Result<Option<Vec<ClassMembers>>, String> {
            unreachable!()
        }
        fn settings(&self) -> Result<Vec<SettingRow>, String> {
            unreachable!()
        }
        fn request_usb_permission(&self, _: &str) -> Result<(), String> {
            unreachable!()
        }
        fn open_usb_device(&self, _: &str) -> Result<i32, String> {
            unreachable!()
        }
        fn close_usb_device(&self, _: i32) {
            unreachable!()
        }
        fn outputs_changed(&self) {
            unreachable!()
        }
    }

    /// A DAC with a volume over `min..=0`, in 1/256 dB, in steps of `res`.
    fn volume_over(min: i16, res: i16, scale: VolumeScale) -> HardwareVolume {
        let control = VolumeControl {
            terminal: 1,
            unit: 2,
            channels: vec![0],
            range: Some(Subrange { min, max: 0, res }),
            scale,
            readable: true,
            minimum_mutes: false,
            mute_channels: vec![],
        };
        HardwareVolume {
            has_volume: true,
            has_mute: false,
            min_db: control.min_db(),
            max_db: control.max_db(),
            step_db: control.step_db(),
            db: None,
            muted: None,
            control: Box::new(control),
        }
    }

    /// The level the player follows, written back, leaves the DAC where it is; one level of
    /// several that the same gain stands for goes to the lowest of them.
    #[test]
    fn a_followed_level_written_back_stays() {
        for (min, res) in [(-96, 0.5), (-93, 0.75), (-60, 1.0), (-127, 0.3)] {
            let volume = volume_over(min * 256, (res * 256.0) as i16, VolumeScale::Db);
            let steps = volume.control.steps().unwrap();
            let level = |step| volume.control.step_level(step).unwrap();
            for step in steps.clone() {
                let held = level(step);
                let gain = volume::followed(held, false, (level(0), 0.0)).left;
                let written = volume.level(gain).unwrap();
                let levels = gain.levels();
                let alone = step == 0 || level(step - 1) < levels.start;
                if gain.raw() > 0 && alone {
                    assert_eq!(written, held, "{min} dB by {res} dB");
                }
                assert!(written <= held);
                // The driver sets the raw value of that very step.
                let raw = volume.control.raw(written).unwrap();
                assert_eq!(volume.control.db(raw), written);
            }
            assert_eq!(volume.level(FixedGain::UNITY), Some(0.0));
            assert_eq!(volume.level(FixedGain::ZERO), Some(level(0)));
        }
    }

    #[test]
    fn a_linear_volume_stays_above_silence() {
        let volume = volume_over(-256, 1, VolumeScale::Linear);
        assert_eq!(volume.level(FixedGain::ZERO), volume.min_db);
        assert_eq!(volume.level(FixedGain::UNITY), Some(0.0));
    }

    #[test]
    fn a_device_that_plays_is_not_left_in_reading() {
        const NAME: &str = "/dev/bus/usb/001/002";
        let usb = Usb::default();
        lock(&usb.probes).insert(NAME.to_owned(), Probe::Reading);
        *lock(&usb.active) = Some(NAME.to_owned());
        usb.probe(Arc::new(Untouched), NAME.to_owned());
        assert!(usb.probe_of(NAME).is_none());
    }
}
