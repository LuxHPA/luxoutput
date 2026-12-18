// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The drivers of Android: the catalog of outputs and the
//! drivers that reach them, behind the `lux_*` functions of the C interface.
//! The application implements the Android APIs that exist only in Java in
//! the callbacks of `lux_android_init`.

mod build_info;
mod callbacks;
mod format;
mod logging;
mod names;
mod output;
mod platform;
mod policy;
mod query;
mod routing;
mod sink;
mod track;
mod verify;
mod volume;

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::Deserialize;

use crate::android::callbacks::CallbackPlatform;
use crate::android::format::SampleFormat;
use crate::android::output::audio_track::TrackMode;
use crate::android::output::builtin_dac::{self, Sample};
use crate::android::output::direct::TrackStrategy;
use crate::android::output::{
    Availability, Catalog, Driver, Endpoint, Opened, Output, OutputSummary, PlayRequest, Section,
};
use crate::android::platform::Platform;
use crate::android::policy::AudioPolicy;
use crate::stream::{Backend, Failure, status};

pub(crate) use callbacks::Callbacks;
pub(crate) use query::{open, query};

/// How long the player waits for the USB driver to read the DAC it starts on.
const USB_READ_TIMEOUT: Duration = Duration::from_secs(5);

static ENGINE: OnceLock<Engine> = OnceLock::new();

struct Engine {
    platform: Arc<dyn Platform>,
    catalog: Mutex<Catalog>,
    /// AAudio specifications per device, read on first request.
    aaudio_sections: Mutex<HashMap<i32, Section>>,
    usb: output::usb::Usb,
    /// The output and the driver the app chose, by their ids, which stay
    /// across connections.
    chosen: Mutex<Option<(String, String)>>,
    /// How the built-in DAC plays, from the next stream it opens.
    built_in_dac: Mutex<builtin_dac::Options>,
}

/// A call the state of the library or its arguments do not allow.
fn invalid(message: impl Into<String>) -> Failure {
    Failure::new(status::INVALID, 0, message)
}

/// A failure of Android or of the callbacks of the application.
fn native(message: String) -> Failure {
    Failure::new(status::NATIVE, 0, message)
}

fn engine() -> Result<&'static Engine, String> {
    ENGINE
        .get()
        .ok_or_else(|| "the engine is not initialized".to_owned())
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Initializes the engine on the callbacks of the application; later calls
/// only refresh the outputs.
pub(crate) fn init(callbacks: Callbacks) -> Result<(), Failure> {
    logging::init();
    if ENGINE.get().is_some() {
        devices_changed();
        return Ok(());
    }
    let platform: Arc<dyn Platform> = Arc::new(CallbackPlatform::new(callbacks).map_err(native)?);
    log::info!("loaded: {}", build_info::describe());
    let system = platform.system().map_err(native)?;
    log::info!(
        "device: {} {} ({}, brand {}), Android {} (API {}), build {}",
        system.manufacturer,
        system.model,
        system.device,
        system.brand,
        system.release,
        system.sdk_int,
        system.fingerprint
    );
    let devices = platform.devices().map_err(native)?;
    let policy = AudioPolicy::read();
    let catalog = Catalog::new(system, devices, policy);
    log::info!(
        "{} outputs from {} devices",
        catalog.summaries().len(),
        catalog.devices.android.len() + catalog.devices.usb.len()
    );
    let _ = ENGINE.set(Engine {
        platform,
        catalog: Mutex::new(catalog),
        aaudio_sections: Mutex::new(HashMap::new()),
        usb: output::usb::Usb::default(),
        chosen: Mutex::new(None),
        built_in_dac: Mutex::new(builtin_dac::Options::default()),
    });
    Ok(())
}

/// The outputs the app lists. The USB driver reports the volume control and
/// the DSD formats of a DAC it has read, the built-in DAC its native DSD or
/// its DoP.
pub(crate) fn outputs() -> Result<Vec<OutputSummary>, Failure> {
    let engine = engine().map_err(invalid)?;
    let catalog = lock(&engine.catalog);
    let mut summaries = catalog.summaries();
    let options = *lock(&engine.built_in_dac);
    let built_in_dac_dsd = builtin_dac::Formats::new(&catalog.system, &catalog.policy, &options)
        .and_then(query::built_in_dac_capabilities)
        .map(|capabilities| query::dsd_formats(&capabilities))
        .unwrap_or_default();
    for driver in summaries
        .iter_mut()
        .flat_map(|summary| &mut summary.drivers)
        .filter(|driver| driver.id == Driver::BuiltInDac.key())
    {
        driver.dsd_formats = built_in_dac_dsd.clone();
    }
    for summary in &mut summaries {
        let Some(name) = catalog.endpoint(&summary.id).and_then(Endpoint::usb) else {
            continue;
        };
        let Some(output::usb::Probe::Read(snapshot)) = engine.usb.probe_of(name) else {
            continue;
        };
        for driver in &mut summary.drivers {
            if driver.id == Driver::Usb.key() {
                driver.dsd_formats =
                    query::dsd_formats(&query::usb_capabilities(&snapshot.capabilities));
            }
        }
    }
    Ok(summaries)
}

/// The specifications of an output: its device, what the drivers report
/// on it and, for an Android device, the system output.
pub(crate) fn specs(output_id: &str) -> Result<Vec<Section>, Failure> {
    let engine = engine().map_err(invalid)?;
    let catalog = lock(&engine.catalog);
    let endpoint = catalog
        .endpoint(output_id)
        .ok_or_else(|| invalid(format!("no output {output_id}")))?;
    let mut sections = device_sections(engine, &catalog, endpoint);
    if endpoint.android().is_some() {
        sections.push(catalog.system_section());
    }
    Ok(sections)
}

fn device_sections(engine: &Engine, catalog: &Catalog, endpoint: &Endpoint) -> Vec<Section> {
    let mut sections = Vec::new();
    if let Some(id) = endpoint.android() {
        if let Some(device) = catalog.android_device(id) {
            sections.push(output::android_device_section(device));
        }
        let aaudio_offered = catalog.outputs.iter().any(|output| {
            &output.endpoint == endpoint
                && output.driver == Driver::AAudioShared
                && output.availability == Availability::Playable
        });
        if aaudio_offered && let Some(section) = aaudio_section(engine, id) {
            sections.push(section);
        }
    }
    if let Some(device) = endpoint.usb().and_then(|name| catalog.usb_device(name)) {
        sections.extend(output::usb::sections(&engine.usb, device));
    }
    sections
}

#[cfg(target_os = "android")]
fn aaudio_section(engine: &Engine, device_id: i32) -> Option<Section> {
    let mut sections = lock(&engine.aaudio_sections);
    Some(
        sections
            .entry(device_id)
            .or_insert_with(|| output::aaudio::device_section(device_id))
            .clone(),
    )
}

#[cfg(not(target_os = "android"))]
fn aaudio_section(_engine: &Engine, _device_id: i32) -> Option<Section> {
    None
}

/// Re-reads the devices after a change and logs what changed.
fn devices_changed() {
    let Ok(engine) = engine() else {
        return;
    };
    let (system, devices) = match (engine.platform.system(), engine.platform.devices()) {
        (Ok(system), Ok(devices)) => (system, devices),
        (Err(error), _) | (_, Err(error)) => {
            log::error!("devices not refreshed: {error}");
            return;
        }
    };
    let policy = AudioPolicy::read();
    let catalog = Catalog::new(system, devices, policy);
    let mut current = lock(&engine.catalog);
    let before: Vec<&str> = current
        .outputs
        .iter()
        .map(|output| output.id.as_str())
        .collect();
    let after: Vec<&str> = catalog
        .outputs
        .iter()
        .map(|output| output.id.as_str())
        .collect();
    let added: Vec<&str> = after
        .iter()
        .filter(|id| !before.contains(id))
        .copied()
        .collect();
    let removed: Vec<&str> = before
        .iter()
        .filter(|id| !after.contains(id))
        .copied()
        .collect();
    if !added.is_empty() || !removed.is_empty() {
        log::info!("outputs changed: added {added:?}, removed {removed:?}");
    }
    *current = catalog;
    drop(current);
    lock(&engine.aaudio_sections).clear();
    refresh_usb(engine);
}

/// Reads the USB DAC of the chosen output when its LuxDroid USB driver is
/// the chosen driver; see [`output::usb::Usb::refresh`].
fn refresh_usb(engine: &'static Engine) {
    let catalog = lock(&engine.catalog);
    let chosen = lock(&engine.chosen);
    let name = chosen
        .as_ref()
        .and_then(|(output_id, driver_id)| catalog.output(output_id, driver_id))
        .filter(|output| output.driver == Driver::Usb)
        .and_then(|output| output.endpoint.usb());
    engine
        .usb
        .refresh(&engine.platform, &catalog.devices.usb, name);
}

/// The whole state of the library as text, a line each: device identity,
/// system output, every device Android reports with its specifications and
/// drivers, or why it is hidden, and the outputs.
pub(crate) fn dump() -> Result<String, Failure> {
    let mut out = String::new();
    let engine = engine().map_err(invalid)?;
    let catalog = lock(&engine.catalog);
    let system = &catalog.system;
    let _ = writeln!(
        out,
        "device: {} {} ({}), Android {} (API {}), build {}",
        system.manufacturer,
        system.model,
        system.device,
        system.release,
        system.sdk_int,
        system.fingerprint
    );
    write_section(&mut out, "system", &catalog.system_section());
    write_section(&mut out, "system", &catalog.policy.section());
    routing::write(&mut out, engine.platform.as_ref(), &catalog.policy);
    for device in &catalog.devices.android {
        if let Some(reason) = output::hidden(device.kind) {
            let owner = format!("android device {}", device.id);
            let _ = writeln!(out, "{owner}: hidden from the outputs: {reason}");
            write_section(&mut out, &owner, &output::android_device_section(device));
        }
    }
    for pairing in &catalog.pairings {
        let _ = writeln!(
            out,
            "android device {} and usb device {} are one output: {}",
            pairing.android, pairing.usb, pairing.rule
        );
    }
    for endpoint in catalog.endpoints() {
        let owner = format!("output {}", endpoint.id());
        for section in device_sections(engine, &catalog, endpoint) {
            write_section(&mut out, &owner, &section);
        }
        write_section(&mut out, &owner, &catalog.drivers_section(endpoint));
        if let Some(output::usb::Probe::Read(snapshot)) =
            endpoint.usb().and_then(|name| engine.usb.probe_of(name))
        {
            for line in &snapshot.dump {
                let _ = writeln!(out, "{owner}: {line}");
            }
        }
    }
    for output in catalog.summaries() {
        let drivers: Vec<String> = output
            .drivers
            .iter()
            .map(|driver| {
                if driver.needs_permission {
                    format!("{} (needs the USB permission)", driver.name)
                } else {
                    driver.name.to_owned()
                }
            })
            .collect();
        let _ = writeln!(
            out,
            "output {}: {}, drivers: {}",
            output.id,
            output.device,
            if drivers.is_empty() {
                "none".to_owned()
            } else {
                drivers.join(", ")
            }
        );
    }
    Ok(out)
}

/// The git commit and the build of the library.
pub(crate) fn version() -> String {
    build_info::describe()
}

fn write_section(out: &mut String, owner: &str, section: &Section) {
    for (key, value) in &section.items {
        let _ = writeln!(out, "{owner}: {}: {key}: {value}", section.title);
    }
}

/// Asks the user for the permission a USB output needs.
pub(crate) fn request_permission(output_id: &str) -> Result<(), Failure> {
    let engine = engine().map_err(invalid)?;
    let catalog = lock(&engine.catalog);
    match catalog.endpoint(output_id).map(Endpoint::usb) {
        Some(Some(name)) => engine.platform.request_usb_permission(name).map_err(native),
        Some(None) => Err(invalid(format!("{output_id} needs no permission"))),
        None => Err(invalid(format!("no output {output_id}"))),
    }
}

/// A driver on an output and its device, as the platform reported it.
fn target(
    engine: &Engine,
    output_id: &str,
    driver_id: &str,
) -> Result<(Output, Option<Device>), String> {
    let catalog = lock(&engine.catalog);
    let output = catalog
        .output(output_id, driver_id)
        .cloned()
        .ok_or_else(|| format!("no driver {driver_id} on output {output_id}"))?;
    let device = if output.driver == Driver::Usb {
        output
            .endpoint
            .usb()
            .and_then(|name| catalog.usb_device(name))
            .cloned()
            .map(Device::Usb)
    } else {
        output
            .endpoint
            .android()
            .and_then(|id| catalog.android_device(id))
            .cloned()
            .map(Device::Android)
    };
    Ok((output, device))
}

/// The device of an output, as the platform reported it.
#[derive(Clone)]
pub(crate) enum Device {
    Android(crate::android::platform::AndroidDevice),
    Usb(crate::android::platform::UsbDevice),
}

/// Opens a stream of an Android driver.
fn open_driver(output: &Output, request: &PlayRequest) -> Result<Opened, String> {
    match output.driver {
        Driver::AudioTrack => output::audio_track::open(request, TrackMode::Mixer),
        Driver::AndroidBitPerfect => output::audio_track::open(request, TrackMode::BitPerfect),
        Driver::DirectTrackOffload => {
            output::audio_track::open(request, TrackMode::Direct(TrackStrategy::TrackOffload))
        }
        Driver::DirectHwAvSync => {
            output::audio_track::open(request, TrackMode::Direct(TrackStrategy::HwAvSync))
        }
        #[cfg(target_os = "android")]
        Driver::AAudioShared => output::aaudio::open(request, false),
        #[cfg(target_os = "android")]
        Driver::AAudioExclusive => output::aaudio::open(request, true),
        #[cfg(target_os = "android")]
        Driver::OpenSlEs => output::opensles::open(request, false),
        #[cfg(target_os = "android")]
        Driver::DirectOpenSlEs => output::opensles::open(request, true),
        #[cfg(not(target_os = "android"))]
        Driver::AAudioShared
        | Driver::AAudioExclusive
        | Driver::OpenSlEs
        | Driver::DirectOpenSlEs => Err(format!("{} exists only on Android", output.driver.name())),
        Driver::Usb => Err(format!("{} has no USB device", output.id)),
        Driver::BuiltInDac => Err(format!(
            "{} opens on its own plan, not on a PCM request",
            output.driver.name()
        )),
    }
}

/// How the built-in DAC opens for `rate` frames per second of the feed.
fn built_in_dac_plan(engine: &Engine, rate: u32, dsd: bool) -> Result<builtin_dac::Plan, String> {
    let options = *lock(&engine.built_in_dac);
    let catalog = lock(&engine.catalog);
    let plan = builtin_dac::Plan::new(&catalog.system, &catalog.policy, &options, rate, dsd)?;
    log::info!("built-in DAC with {options:?}: {}", plan.describe());
    Ok(plan)
}

/// The format the player writes in: PCM for an Android driver, the samples
/// of the built-in DAC, or the wire format of a USB DAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LiveFormat {
    Android(SampleFormat),
    BuiltInDac(Sample),
    Usb {
        format: luxoutput_uac::Format,
        wire: luxoutput_pack::WireFormat,
    },
}

/// A driver on an output the player plays on.
#[derive(Clone)]
pub(crate) struct LiveTarget {
    pub(crate) output: Output,
    pub(crate) device: Device,
}

/// The driver of an output the player can play on.
pub(crate) fn live_target(output_id: &str, driver_id: &str) -> Result<LiveTarget, String> {
    let engine = engine()?;
    let (output, device) = target(engine, output_id, driver_id)?;
    if output.availability != Availability::Playable {
        return Err(format!(
            "{} does not play on {}",
            output.driver.name(),
            output.device
        ));
    }
    let device = device.ok_or_else(|| format!("{} has no device", output.id))?;
    // The player reads the volume control and the formats of a USB DAC as it
    // starts: a DAC just attached or just granted is still being read.
    if let Device::Usb(usb) = &device {
        engine.usb.wait_read(&usb.name, USB_READ_TIMEOUT);
    }
    Ok(LiveTarget { output, device })
}

/// The formats the built-in DAC takes from the player.
pub(crate) fn built_in_dac_formats() -> Result<builtin_dac::Formats, String> {
    let engine = engine()?;
    let options = *lock(&engine.built_in_dac);
    let catalog = lock(&engine.catalog);
    builtin_dac::Formats::new(&catalog.system, &catalog.policy, &options)
}

/// The platform, once the engine is initialized.
pub(crate) fn platform() -> Option<Arc<dyn Platform>> {
    engine().ok().map(|engine| engine.platform.clone())
}

/// What the USB driver read from a device.
pub(crate) fn usb_probe(name: &str) -> Option<output::usb::Probe> {
    engine().ok()?.usb.probe_of(name)
}

/// Opens a stream of `target` for the player, which writes stereo `format`
/// at `rate` frames per second. The stream starts in
/// [`output::Stream::start`]; a USB stream drives the hardware volume of the
/// DAC with `hardware_volume`, and plays a test file with `test_file`.
pub(crate) fn open_live(
    target: &LiveTarget,
    rate: u32,
    format: LiveFormat,
    hardware_volume: bool,
    test_file: bool,
) -> Result<Opened, String> {
    let engine = engine()?;
    // OpenSL ES creates its Java routing proxy on the calling thread.
    engine.platform.attach_current_thread();
    match (format, &target.device) {
        (LiveFormat::Android(format), Device::Android(device)) => {
            let system = engine.platform.system()?;
            let request = PlayRequest {
                platform: &engine.platform,
                system: &system,
                device,
                sample_rate: rate,
                channels: 2,
                #[cfg(target_os = "android")]
                bits: match format {
                    SampleFormat::I16 => 16,
                    SampleFormat::I24Packed | SampleFormat::F32 => 24,
                    SampleFormat::I32 => 32,
                },
                format,
            };
            open_driver(&target.output, &request)
        }
        (LiveFormat::BuiltInDac(sample), Device::Android(device)) => {
            let plan = built_in_dac_plan(engine, rate, sample == Sample::Dsd)?;
            if plan.sample != sample {
                return Err(format!(
                    "the built-in DAC opens as {}, not {}",
                    plan.sample.name(),
                    sample.name()
                ));
            }
            builtin_dac::open(
                &engine.platform,
                device,
                &plan,
                format!("{rate} Hz, {}, 2 channels", sample.name()),
            )
        }
        (LiveFormat::Usb { format, wire }, Device::Usb(device)) => output::usb::open_live(
            &engine.usb,
            &engine.platform,
            device,
            format,
            wire,
            hardware_volume,
            test_file,
        ),
        _ => Err(format!(
            "{} does not take {format:?}",
            target.output.driver.name()
        )),
    }
}

impl Driver {
    /// The backend of `lux_backend` that selects the driver.
    pub(crate) fn backend(self) -> Backend {
        match self {
            Self::Usb => Backend::AndroidUsb,
            Self::BuiltInDac => Backend::AndroidBuiltInDac,
            Self::AndroidBitPerfect => Backend::AndroidBitPerfect,
            Self::DirectTrackOffload => Backend::AndroidDirectOffload,
            Self::DirectHwAvSync => Backend::AndroidDirectHwAvSync,
            Self::DirectOpenSlEs => Backend::AndroidDirectOpenSl,
            Self::AAudioExclusive => Backend::AndroidAAudioExclusive,
            Self::AAudioShared => Backend::AndroidAAudioShared,
            Self::AudioTrack => Backend::AndroidAudioTrack,
            Self::OpenSlEs => Backend::AndroidOpenSl,
        }
    }

    /// The driver `backend` selects, when it is a driver of Android.
    pub(crate) fn of_backend(backend: Backend) -> Option<Self> {
        [
            Self::Usb,
            Self::BuiltInDac,
            Self::AndroidBitPerfect,
            Self::DirectTrackOffload,
            Self::DirectHwAvSync,
            Self::DirectOpenSlEs,
            Self::AAudioExclusive,
            Self::AAudioShared,
            Self::AudioTrack,
            Self::OpenSlEs,
        ]
        .into_iter()
        .find(|driver| driver.backend() == backend)
    }
}

/// The bits of `lux_backends` of the drivers that play on some output;
/// none before `lux_android_init`.
pub(crate) fn backend_bits() -> u32 {
    engine().map_or(0, |engine| {
        lock(&engine.catalog)
            .outputs
            .iter()
            .filter(|output| output.availability == Availability::Playable)
            .fold(0, |bits, output| bits | 1 << output.driver.backend().code())
    })
}

/// One device per output and driver that plays on it, the most direct
/// driver first; none before `lux_android_init`.
pub(crate) fn devices() -> Result<Vec<crate::output::Device>, Failure> {
    let Ok(engine) = engine() else {
        return Ok(Vec::new());
    };
    let catalog = lock(&engine.catalog);
    Ok(catalog
        .endpoints()
        .into_iter()
        .flat_map(|endpoint| {
            catalog.outputs.iter().filter(move |output| {
                &output.endpoint == endpoint && output.availability == Availability::Playable
            })
        })
        .map(|output| crate::output::Device {
            backend: output.driver.backend(),
            id: output.endpoint.id(),
            name: output.device.to_string(),
            description: Some(output.driver.name().to_owned()),
        })
        .collect())
}

/// What `lux_android_configure` takes: each key present applies.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Configuration {
    /// How the USB driver streams, for the streams that start next.
    usb: Option<output::usb::UsbOptions>,
    /// How the built-in DAC plays, for the streams that open next.
    built_in_dac: Option<builtin_dac::Options>,
    /// The output and the driver the app chose: the USB driver reads the DAC
    /// of the output only when it is the chosen driver. An empty output
    /// clears the choice.
    chosen: Option<Chosen>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chosen {
    output: String,
    /// The backend of the driver, for an output.
    backend: Option<u32>,
}

/// Applies the configuration of `json`, a [`Configuration`].
pub(crate) fn configure(json: &str) -> Result<(), Failure> {
    let configuration: Configuration =
        serde_json::from_str(json).map_err(|error| invalid(format!("configuration: {error}")))?;
    let engine = engine().map_err(invalid)?;
    if let Some(chosen) = &configuration.chosen {
        let driver = if chosen.output.is_empty() {
            ""
        } else {
            let backend = chosen
                .backend
                .ok_or_else(|| invalid(format!("the output {} has no backend", chosen.output)))?;
            Backend::from_code(backend)
                .and_then(Driver::of_backend)
                .ok_or_else(|| invalid(format!("backend {backend} is not a driver of Android")))?
                .key()
        };
        *lock(&engine.chosen) = Some((chosen.output.clone(), driver.to_owned()));
    }
    if let Some(options) = configuration.usb {
        engine.usb.set_options(options);
    }
    if let Some(options) = configuration.built_in_dac {
        *lock(&engine.built_in_dac) = options;
    }
    if configuration.usb.is_some() || configuration.chosen.is_some() {
        refresh_usb(engine);
    }
    Ok(())
}
