// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! An open USB audio device: claims its interfaces, learns what it plays,
//! sets the clock it must confirm, starts streams and drives the hardware
//! volume and the units of the playback path, whose changes on the device
//! it reports while a stream runs.

mod clock;
mod path;

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;
use std::time::Duration;

use log::{debug, info, warn};
use luxoutput_pack::WireFormat;

use self::clock::RateSet;
pub use self::path::{PathReport, VolumeControl};
use crate::audio::{AudioFunction, Entity, LockDelay, StreamingAlt, Uac1Rates, UacVersion};
use crate::caps::{self, Capabilities, Format, StreamFormat};
use crate::control::{Controls, parse_rate_ranges};
use crate::descriptor::{Descriptors, SyncType, UsageType, hex};
use crate::error::{Error, Result};
use crate::feedback::nominal_q16;
use crate::notify::{Known, Notifier, VolumeListener, Waker, Watch};
use crate::quirks::{Implicit, Quirks};
use crate::stream::{
    Confirmation, Ending, FeedbackMode, FeedbackPlan, ImplicitPlan, InterruptPlan, Packets, Plan,
    Source, Stream, StreamConfig,
};
use crate::usbfs::{MAX_ISO_PACKETS, Speed, UsbFs};

/// What the ITF-USB DSD DACs need around the vendor request that switches
/// their mode (Linux `snd_usb_select_mode_quirk`).
const DSD_MODE_SETTLE: Duration = Duration::from_millis(20);

/// Most bytes of a default OUT URB at the largest packets: usbfs copies an
/// isochronous URB into one kernel buffer at every submission, and up to
/// 32 KiB (order 3) the page allocator keeps trying until it finds one.
const DEFAULT_URB_BYTES: usize = 32768;

/// Shortest default OUT URB: as long as the bytes allow, from this length.
const DEFAULT_URB_SHORTEST: Duration = Duration::from_millis(4);

/// Longest default OUT URB, which keeps a queue of 200 ms in 13 URBs.
const DEFAULT_URB_LONGEST: Duration = Duration::from_millis(16);

/// Shortest feedback URB: every completed URB wakes the streaming thread,
/// and a value that arrives later still sizes packets that play a queue
/// later.
const FEEDBACK_URB_SHORTEST: Duration = Duration::from_millis(32);

/// An alternate setting ready to stream: its plan and what the device
/// confirmed.
struct Prepared {
    plan: Plan,
    confirmation: Confirmation,
}

/// The bus speed a device is taken to run at when the kernel does not
/// report it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BusSpeed {
    /// As the device's descriptors suggest.
    #[default]
    Automatic,
    Full,
    High,
}

/// An open USB audio device.
pub struct UacDevice {
    usb: Arc<UsbFs>,
    descriptors: Descriptors,
    function: AudioFunction,
    quirks: Quirks,
    controls: Controls,
    capabilities: Capabilities,
    raw: Vec<u8>,
    speed: Option<Speed>,
    high_speed: bool,
    speed_from_options: bool,
    /// The rates each clock source reported.
    clock_rates: Vec<(u8, Vec<u32>)>,
    clock_ranges_raw: Vec<(u8, Vec<u8>)>,
    /// The ratio of each clock multiplier.
    ratios: Vec<(u8, (u16, u16))>,
    /// The clock rates of each playback alternate setting, by interface
    /// and alternate setting number.
    alt_rates: Vec<((u8, u8), Vec<u32>)>,
    /// The hardware volume of each streaming terminal that has one.
    volumes: Vec<VolumeControl>,
    /// The streaming terminal whose path playback uses.
    terminal: Option<u8>,
    /// The hardware volume as the device last reported it.
    known: Arc<Known>,
    claimed: Vec<u8>,
    detached: Vec<u8>,
    /// The USB Audio 1.0 endpoint rate reads that failed: past two, the
    /// rate is not read back any more (`sample_rate_read_error` of Linux).
    rate_read_errors: AtomicU8,
}

impl UacDevice {
    /// Takes an open usbfs descriptor: reads and logs the descriptors,
    /// claims the audio interfaces, detaching the kernel driver where it
    /// holds them (as Android's `claimInterface(interface, true)` does), and
    /// asks the device what it plays. Dropping the device gives the detached
    /// interfaces back to the kernel driver. A device whose link speed the
    /// kernel does not report runs at `bus_speed`.
    pub fn open(fd: OwnedFd, bus_speed: BusSpeed) -> Result<Self> {
        Self::connect(Arc::new(UsbFs::new(fd)), bus_speed, true)
    }

    /// Opens the device on `usb`; with `retry`, a device that asks for it is
    /// opened once more when its interfaces or controls fail.
    pub(crate) fn connect(usb: Arc<UsbFs>, bus_speed: BusSpeed, retry: bool) -> Result<Self> {
        let raw = usb
            .read_descriptors()
            .map_err(|error| Error::io("read descriptors", error))?;
        let descriptors = Descriptors::parse(&raw)?;
        let device = &descriptors.device;
        let probe = Controls::new(usb.clone(), UacVersion::V1, 0, Duration::ZERO);
        let active = match probe.configuration() {
            Ok(value) => Some(value),
            Err(Error::DeviceLost) => return Err(Error::DeviceLost),
            Err(error) => {
                warn!("active configuration unknown: {error}");
                None
            }
        };
        let manufacturer = match device.manufacturer_index {
            0 => Ok(None),
            index => match probe.string(index) {
                Ok(name) => Ok(Some(name)),
                Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                Err(error) => {
                    warn!("manufacturer unreadable: {error}");
                    Err(error)
                }
            },
        };
        let quirks = Quirks::lookup(
            device.vendor_id,
            device.product_id,
            device.device_version,
            manufacturer.as_ref().ok().and_then(Option::as_deref),
        );
        let manufacturer = match manufacturer {
            Ok(name) => name,
            Err(error) if quirks.requires_manufacturer() => return Err(error),
            Err(_) => None,
        };
        let active = match quirks.configuration() {
            Some(wanted) if active != Some(wanted) => {
                // The kernel changes the configuration only once no driver
                // holds an interface of the active one.
                let interfaces = descriptors
                    .configurations
                    .iter()
                    .filter(|configuration| Some(configuration.value) == active)
                    .flat_map(|configuration| &configuration.interfaces)
                    .map(|interface| interface.number);
                for interface in interfaces {
                    if let Err(error) = usb.detach_kernel_driver(interface) {
                        debug!("no kernel driver detached from interface {interface}: {error}");
                    }
                }
                usb.set_configuration(wanted)
                    .map_err(|error| Error::io("select configuration", error))?;
                info!("configuration {wanted} selected");
                Some(wanted)
            }
            _ => active,
        };
        let speed = match usb.speed() {
            Ok(speed) => speed,
            Err(error) => {
                warn!("link speed unreadable: {error}");
                None
            }
        };
        let configuration = descriptors
            .configurations
            .iter()
            .find(|configuration| Some(configuration.value) == active)
            .or(descriptors.configurations.first())
            .ok_or_else(|| Error::NotAudio("no configuration".into()))?;
        let super_speed = matches!(speed, Some(Speed::Super | Speed::SuperPlus));
        let function = AudioFunction::parse(configuration, super_speed, &quirks)?;
        info!("USB descriptors ({} bytes):", raw.len());
        log_lines(&descriptors);
        for chunk in raw.chunks(32) {
            debug!("raw descriptors: {}", hex(chunk));
        }
        log_lines(&function);
        info!(
            "manufacturer {manufacturer:?}, quirks: {:?}",
            quirks.descriptions()
        );
        let high_speed = match speed {
            Some(speed) => {
                info!("link speed {speed:?}");
                speed != Speed::Full && speed != Speed::Low
            }
            None => {
                let assumed = quirks
                    .full_speed_only()
                    .then_some(false)
                    .or(match bus_speed {
                        BusSpeed::Automatic => None,
                        BusSpeed::Full => Some(false),
                        BusSpeed::High => Some(true),
                    })
                    .or_else(|| quirks.high_speed(descriptors.device.usb_version))
                    .unwrap_or_else(|| assumed_high_speed(&descriptors, &function));
                warn!(
                    "link speed not reported, taken as {}",
                    if assumed { "high speed" } else { "full speed" }
                );
                assumed
            }
        };
        let speed_from_options =
            speed.is_none() && !quirks.full_speed_only() && bus_speed != BusSpeed::Automatic;
        let controls = Controls::new(
            usb.clone(),
            function.version,
            function.control_interface,
            quirks.control_delay(),
        );
        let mut device = UacDevice {
            usb,
            descriptors,
            capabilities: Capabilities::default(),
            quirks,
            controls,
            raw,
            speed,
            high_speed,
            speed_from_options,
            clock_rates: Vec::new(),
            clock_ranges_raw: Vec::new(),
            ratios: Vec::new(),
            alt_rates: Vec::new(),
            volumes: Vec::new(),
            terminal: None,
            known: Arc::default(),
            claimed: Vec::new(),
            detached: Vec::new(),
            rate_read_errors: AtomicU8::new(0),
            function,
        };
        let probed = (|| -> Result<()> {
            device.claim()?;
            device.probe_clocks()?;
            device.probe_alt_rates()?;
            // A device whose speed follows from its rates, known only now.
            if device.speed.is_none()
                && bus_speed == BusSpeed::Automatic
                && device.quirks.high_speed_on_one_rate()
                && !device.high_speed
            {
                let mut rates: Vec<u32> = device
                    .alt_rates
                    .iter()
                    .flat_map(|(_, rates)| rates.iter().copied())
                    .collect();
                rates.sort_unstable();
                rates.dedup();
                if rates.len() == 1 {
                    info!("one rate only: taken as high speed");
                    device.high_speed = true;
                }
            }
            device.capabilities =
                Capabilities::derive(&device.function, &device.quirks, &device.alt_rates);
            info!("capabilities:");
            log_lines(&device.capabilities);
            let mut terminals: Vec<u8> = Vec::new();
            for alt in device.function.alts.iter().filter(|alt| alt.is_playback()) {
                if !terminals.contains(&alt.terminal_link) {
                    terminals.push(alt.terminal_link);
                }
            }
            for terminal in &terminals {
                if let Some(volume) = device.probe_volume(*terminal)? {
                    info!("hardware volume of terminal {terminal}: {volume:?}");
                    device.volumes.push(volume);
                }
            }
            device.choose_terminal(terminals.first().copied());
            Ok(())
        })();
        device.controls.summary("open");
        match probed {
            Err(error)
                if retry && device.quirks.retries_open() && !matches!(error, Error::DeviceLost) =>
            {
                warn!("device not opened ({error}): opened once more");
                let usb = device.usb.clone();
                drop(device);
                Self::connect(usb, bus_speed, false)
            }
            probed => probed.map(|()| device),
        }
    }

    fn claim(&mut self) -> Result<()> {
        for interface in self.function.interfaces() {
            match self.usb.claim_interface(interface) {
                Ok(()) => {}
                Err(error)
                    if error.raw_os_error() == Some(rustix::io::Errno::BUSY.raw_os_error()) =>
                {
                    self.usb
                        .detach_kernel_driver(interface)
                        .map_err(|error| Error::io("detach kernel driver", error))?;
                    info!("kernel driver detached from interface {interface}");
                    self.detached.push(interface);
                    self.usb
                        .claim_interface(interface)
                        .map_err(|error| Error::io("claim interface", error))?;
                }
                Err(error) => return Err(Error::io("claim interface", error)),
            }
            self.claimed.push(interface);
        }
        info!("claimed interfaces {:?}", self.claimed);
        if self.quirks.skip_interface_setup() {
            info!("streaming interfaces left as found");
            return Ok(());
        }
        for interface in self
            .function
            .interfaces()
            .into_iter()
            .filter(|i| *i != self.function.control_interface)
        {
            self.usb
                .set_interface(interface, 0)
                .map_err(|error| Error::io("idle streaming interface", error))?;
        }
        Ok(())
    }

    /// Reads the rates of the clock sources and the ratios of the clock
    /// multipliers of a USB Audio 2.0 function.
    fn probe_clocks(&mut self) -> Result<()> {
        if self.function.version != UacVersion::V2 {
            return Ok(());
        }
        for entity in self.function.entities.clone() {
            match entity {
                Entity::ClockSource { id, .. } => match self.controls.clock_rate_ranges_raw(id) {
                    Ok(raw) => {
                        info!("clock {id} rate range: {}", hex(&raw));
                        let rates = caps::expand_ranges(&parse_rate_ranges(&raw));
                        info!("clock {id} rates: {rates:?}");
                        self.clock_rates.push((id, rates));
                        self.clock_ranges_raw.push((id, raw));
                    }
                    Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                    Err(error) => match self.quirks.fixed_clock_rates() {
                        Some(rates) => {
                            info!(
                                "clock {id} rate range unreadable ({error}): {rates:?} for the device"
                            );
                            self.clock_rates.push((id, rates.to_vec()));
                        }
                        None => warn!("clock {id} rate range unreadable: {error}"),
                    },
                },
                Entity::ClockMultiplier {
                    id,
                    numerator,
                    denominator,
                    ..
                } => {
                    let ratio = if numerator.readable() && denominator.readable() {
                        match self.controls.clock_ratio(id) {
                            Ok((p, q)) if p > 0 && q > 0 => Some((p, q)),
                            Ok(ratio) => {
                                warn!("clock multiplier {id} reports the ratio {ratio:?}");
                                None
                            }
                            Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                            Err(error) => {
                                warn!("clock multiplier {id} unreadable: {error}");
                                None
                            }
                        }
                    } else {
                        None
                    };
                    match ratio {
                        Some(ratio) => {
                            info!("clock multiplier {id}: {}/{}", ratio.0, ratio.1);
                            self.ratios.push((id, ratio));
                        }
                        None => warn!("clock multiplier {id}: ratio unknown, taken as 1/1"),
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The clock rates of every playback alternate setting, as Linux
    /// takes them: on USB Audio 2.0, those of its clock that the alternate
    /// setting plays (`parse_uac2_sample_rate_range`), and, where the device
    /// asks for it, those at which its Valid Alternate Settings control
    /// reports it valid once each is written to the clock, all of them when
    /// none is (`validate_sample_rate_table_v2v3`).
    fn probe_alt_rates(&mut self) -> Result<()> {
        let alts: Vec<StreamingAlt> = self
            .function
            .alts
            .iter()
            .filter(|alt| alt.is_playback())
            .cloned()
            .collect();
        for alt in &alts {
            let rates = match self.function.version {
                UacVersion::V1 => self.quirks.uac1_rates(alt, caps::uac1_alt_rates(alt)),
                UacVersion::V2 => {
                    let rates = self
                        .function
                        .terminal_clock(alt.terminal_link)
                        .map(|clock| self.clock_entity_rates(clock, 0))
                        .unwrap_or_default();
                    let settings = 1 + self
                        .function
                        .alts
                        .iter()
                        .filter(|other| other.interface == alt.interface)
                        .count();
                    rates
                        .into_iter()
                        .filter(|rate| {
                            self.quirks.plays_rate(
                                alt.alt_setting,
                                settings,
                                alt.max_rate,
                                alt.valid_alts_readable(),
                                *rate,
                            )
                        })
                        .collect()
                }
            };
            self.alt_rates.push((
                (alt.interface, alt.alt_setting),
                self.quirks.playback_rates(rates),
            ));
        }
        if !self.quirks.validate_rates() || self.function.version != UacVersion::V2 {
            return Ok(());
        }
        for alt in alts.iter().filter(|alt| alt.valid_alts_readable()) {
            let path = match self.current_clock(alt) {
                Ok(path) => path,
                Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                Err(error) => {
                    warn!("alt {}: rates not validated: {error}", alt.alt_setting);
                    continue;
                }
            };
            let writable = matches!(
                self.function.entity(path.source),
                Some(Entity::ClockSource { frequency, .. }) if frequency.writable()
            );
            if let Err(error) = self.usb.set_interface(alt.interface, 0) {
                warn!("interface {} not idle: {error}", alt.interface);
            }
            let rates = self.alt_rates(alt).to_vec();
            let mut valid = Vec::new();
            for rate in rates.iter().copied() {
                let at_source = rate as u64 * path.denominator;
                if !at_source.is_multiple_of(path.numerator) {
                    continue;
                }
                let at_source = (at_source / path.numerator) as u32;
                let written = if self.quirks.swap_rates() {
                    clock::swapped(at_source)
                } else {
                    at_source
                };
                let checked = if writable {
                    self.controls.set_clock_rate(path.source, written)
                } else {
                    Ok(())
                }
                .and_then(|()| match self.controls.clock_rate(path.source) {
                    Err(Error::DeviceLost) => Err(Error::DeviceLost),
                    read => {
                        debug!("clock {} at {written}: {read:?}", path.source);
                        Ok(())
                    }
                })
                .and_then(|()| self.controls.valid_alt_settings(alt.interface));
                match checked {
                    Ok(settings) if settings.contains(&alt.alt_setting) => valid.push(rate),
                    Ok(_) => {}
                    Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                    Err(error) => debug!("alt {} at {rate} Hz: {error}", alt.alt_setting),
                }
            }
            if valid.is_empty() {
                warn!(
                    "interface {} alt {} valid at no rate: every rate kept",
                    alt.interface, alt.alt_setting
                );
                continue;
            }
            info!(
                "interface {} alt {} valid at {valid:?}",
                alt.interface, alt.alt_setting
            );
            if let Some((_, rates)) = self
                .alt_rates
                .iter_mut()
                .find(|(key, _)| *key == (alt.interface, alt.alt_setting))
            {
                *rates = valid;
            }
        }
        Ok(())
    }

    /// The clock rates of a playback alternate setting.
    pub(crate) fn alt_rates(&self, alt: &StreamingAlt) -> &[u32] {
        self.alt_rates
            .iter()
            .find(|(key, _)| *key == (alt.interface, alt.alt_setting))
            .map_or(&[], |(_, rates)| rates.as_slice())
    }

    fn choose_terminal(&mut self, terminal: Option<u8>) {
        self.terminal = terminal;
        self.known = Arc::new(Known::default());
    }

    /// Chooses the playback path of the stream that would play `format` on
    /// `channels` channels: the hardware volume and the units that
    /// [`UacDevice::open_path`] prepares are those of its terminal.
    pub fn select_path(&mut self, format: Format, channels: u8) -> Result<()> {
        let (stream, _) = self
            .capabilities
            .select(format, channels)
            .ok_or_else(|| Error::Unsupported(format!("{format} on {channels} channels")))?;
        let terminal = self.stream_alt(stream)?.terminal_link;
        if self.terminal != Some(terminal) {
            info!("playback path of terminal {terminal}");
            self.choose_terminal(Some(terminal));
        }
        self.controls.summary("path selection");
        Ok(())
    }

    pub fn descriptors(&self) -> &Descriptors {
        &self.descriptors
    }

    pub fn function(&self) -> &AudioFunction {
        &self.function
    }

    pub fn quirks(&self) -> &Quirks {
        &self.quirks
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// The descriptors as the kernel returned them.
    pub fn raw_descriptors(&self) -> &[u8] {
        &self.raw
    }

    /// Link speed, when the kernel reports it, as kernels from 4.11 do.
    pub fn speed(&self) -> Option<Speed> {
        self.speed
    }

    /// Whether the device runs at high speed or faster: as the kernel
    /// reports it, otherwise as the bus speed option or the descriptors
    /// suggest.
    pub fn high_speed(&self) -> bool {
        self.high_speed
    }

    /// Whether the bus speed option decided the speed the kernel does not
    /// report.
    pub fn speed_from_options(&self) -> bool {
        self.speed_from_options
    }

    /// The raw RANGE responses of the clock sources, for diagnostics.
    pub fn clock_ranges_raw(&self) -> &[(u8, Vec<u8>)] {
        &self.clock_ranges_raw
    }

    /// The hardware volume of the selected playback path.
    pub fn volume_control(&self) -> Option<VolumeControl> {
        self.volumes
            .iter()
            .find(|volume| Some(volume.terminal) == self.terminal)
            .cloned()
    }

    /// The capture alternate setting whose packets carry the rate of a sink,
    /// where Linux finds it (`audioformat_implicit_fb_quirk`): the device's
    /// own entry, the one the class names for a sink without a feedback
    /// endpoint, or, where the device asks for it, the capture interface
    /// next to the playback one. A device entry takes the place of a
    /// feedback endpoint. Of the capture alternate settings on its endpoint,
    /// the one taken plays the rate and the sample width of the playback
    /// one, on the same channels when one does
    /// (`snd_usb_find_implicit_fb_sync_format`); none of them is an error.
    fn implicit_source(&self, alt: &StreamingAlt, rate: u32) -> Result<Option<&StreamingAlt>> {
        let capture = |interface: u8, endpoint: Option<u8>| {
            let candidates = self.function.alts.iter().filter(move |capture| {
                !capture.is_playback()
                    && capture.interface == interface
                    && endpoint.is_none_or(|endpoint| capture.endpoint_address == endpoint)
            });
            candidates
                .clone()
                .find(|capture| capture.alt_setting == alt.alt_setting)
                .or_else(|| candidates.clone().next().filter(|_| endpoint.is_some()))
        };
        let asynchronous = alt.sync_type == SyncType::Asynchronous;
        let class = || {
            (asynchronous && alt.feedback.is_none() && self.function.version == UacVersion::V2)
                .then(|| capture(alt.interface.wrapping_add(1), None))
                .flatten()
                .filter(|capture| capture.usage_type == UsageType::ImplicitFeedbackData)
        };
        let Some(found) = (match self.quirks.implicit(self.function.version) {
            Implicit::Skip => None,
            Implicit::Fixed {
                endpoint,
                interface,
            } => capture(interface, Some(endpoint)),
            Implicit::Class => class(),
            Implicit::Generic => class().or_else(|| {
                [alt.interface.wrapping_add(1), alt.interface.wrapping_sub(1)]
                    .into_iter()
                    .filter(|_| asynchronous)
                    .find_map(|interface| {
                        capture(interface, None)
                            .filter(|capture| capture.sync_type == SyncType::Asynchronous)
                    })
            }),
        }) else {
            return Ok(None);
        };
        let plays = |capture: &StreamingAlt| match self.function.version {
            UacVersion::V1 => {
                caps::uac1_alt_rates(capture).contains(&rate)
                    || matches!(capture.uac1_rates, Some(Uac1Rates::Continuous { min, max }) if (min..=max).contains(&rate))
            }
            UacVersion::V2 => self
                .function
                .terminal_clock(capture.terminal_link)
                .is_some_and(|clock| self.clock_entity_rates(clock, 0).contains(&rate)),
        };
        let matching = self.function.alts.iter().filter(|capture| {
            !capture.is_playback()
                && capture.endpoint_address == found.endpoint_address
                && capture.channels > 0
                && capture.subslot == alt.subslot
                && plays(capture)
        });
        matching
            .clone()
            .find(|capture| capture.channels == alt.channels)
            .or_else(|| matching.clone().next())
            .map(Some)
            .ok_or_else(|| {
                Error::Unsupported(format!(
                    "no capture alternate setting on endpoint {:#04x} plays {rate} Hz for implicit feedback",
                    found.endpoint_address
                ))
            })
    }

    fn stream_alt(&self, stream: &StreamFormat) -> Result<&StreamingAlt> {
        self.function
            .alts
            .iter()
            .find(|alt| alt.interface == stream.interface && alt.alt_setting == stream.alt_setting)
            .ok_or_else(|| Error::Unsupported("alternate setting vanished".into()))
    }

    fn select_alt(&self, alt: &StreamingAlt) -> Result<()> {
        if self.quirks.idle_before_alt() {
            self.usb
                .set_interface(alt.interface, 0)
                .map_err(|error| Error::io("idle streaming interface", error))?;
        }
        self.usb
            .set_interface(alt.interface, alt.alt_setting)
            .map_err(|error| Error::io("select alternate setting", error))?;
        let delay = self.quirks.interface_delay();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        Ok(())
    }

    /// Starts playing `format` on `channels` channels from `source`, on the
    /// selected playback path.
    ///
    /// The clock is set to the rate of the format, as Linux sets it; the
    /// stream starts once the clock reads back that rate, when it reads one,
    /// and reports itself valid, when it reports validity. The source
    /// provides the samples in the wire format of the returned
    /// confirmation, and they go to the device as they are.
    ///
    /// While the stream runs the interrupt endpoint of the AudioControl
    /// interface is polled, when there is one: a change of the hardware
    /// volume the device reports is read back and handed to the `listener`.
    pub fn start(
        &self,
        format: Format,
        channels: u8,
        config: StreamConfig,
        source: Box<dyn Source>,
        listener: Option<VolumeListener>,
    ) -> Result<Stream> {
        let candidates = self.capabilities.candidates(format, channels);
        if candidates.is_empty() {
            return Err(Error::Unsupported(format!(
                "{format} on {channels} channels"
            )));
        }
        for (stream_format, clock_rate) in candidates {
            let alt = self.stream_alt(stream_format)?;
            if self
                .terminal
                .is_some_and(|terminal| terminal != alt.terminal_link)
            {
                debug!("alt {} is not on the selected path", alt.alt_setting);
                continue;
            }
            // On an error the interfaces go back to idle, which releases the
            // bus bandwidth reserved for the stream.
            let idle = |error: Error| {
                let implicit = self.implicit_source(alt, clock_rate).ok().flatten();
                for interface in std::iter::once(alt.interface).chain(implicit.map(|i| i.interface))
                {
                    if let Err(idle) = self.usb.set_interface(interface, 0) {
                        debug!("interface {interface} not idle: {idle}");
                    }
                }
                error
            };
            let Prepared { plan, confirmation } = self
                .prepare(
                    alt,
                    format,
                    stream_format.wire,
                    channels,
                    clock_rate,
                    &config,
                )
                .map_err(idle)?;
            let (plan, notifier) = self.interrupt_plan(plan, listener).map_err(idle)?;
            let ending = Ending {
                controls: self.controls.clone(),
                endpoint: alt.endpoint_address,
                overrun: alt.data_overrun.readable(),
                underrun: alt.data_underrun.readable(),
            };
            self.controls.summary("stream start");
            return Stream::start(
                self.usb.clone(),
                plan,
                confirmation,
                source,
                notifier,
                ending,
                config.runner.as_ref(),
            )
            .map_err(idle);
        }
        Err(Error::Unsupported(format!(
            "no alternate setting of the selected path is valid for {format} on {channels} channels"
        )))
    }

    /// Sets an alternate setting up for a stream: its mode, its clock and
    /// its alternate setting, in the order the device needs.
    fn prepare(
        &self,
        alt: &StreamingAlt,
        format: Format,
        wire: WireFormat,
        channels: u8,
        clock_rate: u32,
        config: &StreamConfig,
    ) -> Result<Prepared> {
        info!(
            "starting {format}: interface {} alt {} {wire:?}, clock {clock_rate} Hz",
            alt.interface, alt.alt_setting
        );
        let implicit = self.implicit_source(alt, clock_rate)?;
        if self.quirks.dsd_mode_switch() {
            let native = matches!(wire, WireFormat::Dsd { .. });
            self.usb
                .set_interface(alt.interface, 0)
                .map_err(|error| Error::io("idle streaming interface", error))?;
            std::thread::sleep(DSD_MODE_SETTLE);
            self.controls.set_dsd_mode(native)?;
            std::thread::sleep(DSD_MODE_SETTLE);
            info!(
                "device switched to {}",
                if native { "native DSD" } else { "PCM" }
            );
        }
        let version = self.function.version;
        let interface_first = version == UacVersion::V1 || self.quirks.interface_first();
        if interface_first {
            self.select_alt(alt)?;
            if let Some(capture) = implicit.filter(|_| version == UacVersion::V1) {
                self.select_alt(capture)?;
            }
        }
        // As Linux (`snd_usb_pcm_has_fixed_rate`): a device that asks for
        // it, and has the same single rate on every playback alternate
        // setting, keeps its clock as it is.
        let mut single = None;
        let fixed = self.quirks.fixed_rate()
            && self
                .function
                .alts
                .iter()
                .filter(|other| other.is_playback())
                .all(|other| {
                    !matches!(other.uac1_rates, Some(Uac1Rates::Continuous { .. }))
                        && match self.alt_rates(other) {
                            [] => true,
                            [rate] => *single.get_or_insert(*rate) == *rate,
                            _ => false,
                        }
                });
        let rate = match version {
            _ if fixed => {
                info!("clock left at its fixed rate {clock_rate} Hz");
                RateSet {
                    read: clock_rate,
                    read_back: false,
                    valid: None,
                }
            }
            UacVersion::V1 => self.set_rate_v1(alt, clock_rate, implicit)?,
            UacVersion::V2 => self.set_rate_v2(alt, clock_rate)?,
        };
        if !interface_first {
            self.select_alt(alt)?;
            if rate.read_back {
                let again = self.read_rate(alt)?;
                if again != Some(clock_rate) {
                    return Err(Error::RateNotConfirmed {
                        requested: clock_rate,
                        reported: again,
                    });
                }
            }
        }
        let active_alt_setting = self.confirm_active_alt(alt)?;
        if let Some(capture) = implicit.filter(|_| !(interface_first && version == UacVersion::V1))
        {
            self.select_alt(capture)?;
        }
        if alt.pitch.writable() {
            match self.controls.enable_pitch(alt.endpoint_address) {
                Ok(()) => info!("pitch control of endpoint {:#04x} on", alt.endpoint_address),
                Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                Err(error) => warn!("pitch control not set: {error}"),
            }
        }
        let plan = self.plan(alt, wire, clock_rate, implicit, config)?;
        let feedback = match (&plan.feedback, &plan.implicit) {
            (Some(feedback), _) => FeedbackMode::Explicit {
                endpoint: feedback.endpoint,
            },
            (None, Some(implicit)) => FeedbackMode::Implicit {
                endpoint: implicit.endpoint,
            },
            _ => FeedbackMode::None,
        };
        let urb_duration =
            caps::packet_interval(self.high_speed, plan.interval_shift) * plan.urb_packets as u32;
        let confirmation = Confirmation {
            format,
            wire,
            channels,
            interface: alt.interface,
            alt_setting: alt.alt_setting,
            clock_rate,
            clock_rate_read: rate.read,
            clock_read_back: rate.read_back,
            clock_valid: rate.valid,
            active_alt_setting,
            high_speed: self.high_speed,
            feedback,
            urb_duration,
            queue: urb_duration * plan.urbs as u32,
        };
        info!("confirmed: {confirmation:?}");
        Ok(Prepared { plan, confirmation })
    }

    /// The alternate setting a USB Audio 2.0 interface reports active, when
    /// it has the control.
    fn confirm_active_alt(&self, alt: &StreamingAlt) -> Result<Option<u8>> {
        if self.function.version != UacVersion::V2 || !alt.active_alt_readable() {
            return Ok(None);
        }
        match self.controls.active_alt_setting(alt.interface) {
            Ok(active) => {
                if active != alt.alt_setting {
                    warn!(
                        "device reports alt {active} active instead of {}",
                        alt.alt_setting
                    );
                }
                Ok(Some(active))
            }
            Err(Error::DeviceLost) => Err(Error::DeviceLost),
            Err(error) => {
                warn!("active alternate setting unreadable: {error}");
                Ok(None)
            }
        }
    }

    /// Polls the interrupt endpoint of the AudioControl interface, when
    /// there is one, for the changes of the hardware volume.
    fn interrupt_plan(
        &self,
        mut plan: Plan,
        listener: Option<VolumeListener>,
    ) -> Result<(Plan, Option<(Notifier, Waker)>)> {
        let Some(interrupt) = self.function.interrupt else {
            return Ok((plan, None));
        };
        plan.interrupt = Some(InterruptPlan {
            endpoint: interrupt.address,
            packet_bytes: (interrupt.max_packet_size & 0x07FF) as usize,
        });
        let volume = self.volume_control();
        info!(
            "interrupt endpoint {:#04x} polled for the hardware volume {:?}",
            interrupt.address,
            volume.as_ref().map(|volume| volume.unit)
        );
        let watch = Watch {
            controls: self.controls.clone(),
            version: self.function.version,
            volume,
        };
        let notifier = Notifier::spawn(watch, self.known.clone(), listener)?;
        Ok((plan, Some(notifier)))
    }

    fn plan(
        &self,
        alt: &StreamingAlt,
        wire: WireFormat,
        clock_rate: u32,
        implicit: Option<&StreamingAlt>,
        config: &StreamConfig,
    ) -> Result<Plan> {
        let shift = |interval: u8| caps::interval_shift(self.high_speed, interval);
        let frame_bytes = wire.frame_bytes(alt.channels as usize);
        let interval_shift = shift(alt.interval);
        let max_frames = caps::max_frames(alt, frame_bytes, &self.quirks);
        // As Linux (`data_ep_set_params`): the feedback may raise the rate by
        // half, as far as the packets hold it.
        let nominal = nominal_q16(clock_rate, self.high_speed);
        let mut freq_max = nominal + nominal / 2;
        let header = if self.quirks.tx_length() { 4 } else { 0 };
        let largest = ((((freq_max as u64) << interval_shift) + 0xffff) >> 16) as usize
            * frame_bytes
            + header;
        if alt.max_payload > 0 && alt.max_payload < largest {
            freq_max = max_frames << (16 - interval_shift);
        }
        // The queue of the configuration, in URBs as long as the
        // configuration asks, as far as the packets of a URB go; the capture
        // URBs of implicit feedback as long as the OUT URBs, so that each
        // tells the sizes of one, and the feedback URBs at least as long.
        let packets = |shift: u32, time: Duration| {
            let interval = caps::packet_interval(self.high_speed, shift);
            (time.as_micros() / interval.as_micros()).clamp(1, MAX_ISO_PACKETS as u128) as usize
        };
        let interval = caps::packet_interval(self.high_speed, interval_shift);
        let buffer = config.buffer.duration(clock_rate);
        let urbs_of = |urb_packets: usize| {
            buffer
                .as_micros()
                .div_ceil(interval.as_micros() * urb_packets as u128)
                .max(2) as usize
        };
        let packet_bytes = (max_frames as usize * frame_bytes).max(1);
        let default = || {
            let urb_packets = (DEFAULT_URB_BYTES / (packet_bytes + header)).clamp(
                packets(interval_shift, DEFAULT_URB_SHORTEST),
                packets(interval_shift, DEFAULT_URB_LONGEST),
            );
            (urb_packets, urbs_of(urb_packets))
        };
        let (urb_packets, urbs) = match config.packets {
            Packets::Default => default(),
            Packets::Large => {
                let urb_packets = (32768 / packet_bytes).clamp(1, 115);
                let urbs = urbs_of(urb_packets);
                let most = if interval_shift > 0 { 400 } else { 32 };
                if urbs <= most {
                    (urb_packets, urbs)
                } else {
                    default()
                }
            }
            Packets::One => (1, urbs_of(1).min(800)),
            Packets::Two => (2, urbs_of(2).min(800)),
        };
        let urb_time = interval * urb_packets as u32;
        let feedback = alt.feedback.filter(|_| implicit.is_none()).map(|feedback| {
            let packet_bytes = (feedback.max_packet_size & 0x07FF) as usize;
            // As Linux: bRefresh when it is 1 to 9, else every 2 frames at
            // full speed, else bInterval.
            let interval_shift = match feedback.refresh {
                Some(refresh @ 1..=9) => u32::from(refresh),
                _ if !self.high_speed => 1,
                _ => match feedback.interval {
                    interval @ 1..=16 => u32::from(interval) - 1,
                    _ => 3,
                },
            };
            FeedbackPlan {
                endpoint: feedback.address,
                packet_bytes,
                interval_shift,
                urb_packets: packets(interval_shift, urb_time.max(FEEDBACK_URB_SHORTEST)),
                fix: self.quirks.feedback_fix(packet_bytes),
                skipped: self.quirks.skipped_feedback(),
            }
        });
        let implicit = implicit.map(|capture| {
            let shift = shift(capture.interval);
            ImplicitPlan {
                interface: capture.interface,
                endpoint: capture.endpoint_address,
                packet_bytes: capture.max_payload,
                frame_bytes: capture.frame_bytes().max(1),
                interval_shift: shift,
                urb_packets: packets(shift, urb_time),
                skipped: self.quirks.skipped_capture(),
                silence_on_empty: self.quirks.implicit_silence_on_empty(),
            }
        });
        if feedback.is_none() && implicit.is_none() && alt.sync_type == SyncType::Asynchronous {
            warn!("asynchronous endpoint without feedback: playing at the nominal rate");
        }
        let lock_delay = match alt.lock_delay {
            Some(LockDelay::Milliseconds(ms)) => Duration::from_millis(ms.into()),
            Some(LockDelay::Samples(samples)) => {
                Duration::from_secs_f64(f64::from(samples) / f64::from(clock_rate.max(1)))
            }
            None => Duration::ZERO,
        };
        Ok(Plan {
            interface: alt.interface,
            endpoint: alt.endpoint_address,
            frame_bytes,
            channels: alt.channels as usize,
            wire,
            high_speed: self.high_speed,
            interval_shift,
            max_frames,
            // As Linux: the frames of implicit feedback take precedence.
            fill_max: implicit.is_none() && self.quirks.max_packets_only(alt.max_packets_only),
            urbs,
            urb_packets,
            rate: clock_rate,
            nominal,
            freq_max,
            length_prefix: self.quirks.tx_length(),
            lock_delay,
            warm_up_frames: (self.quirks.warm_up(config.warm_up).as_micros()
                * u128::from(clock_rate)
                / 1_000_000) as u64,
            feedback,
            implicit,
            interrupt: None,
        })
    }
}

impl Drop for UacDevice {
    fn drop(&mut self) {
        for interface in self.claimed.iter().rev() {
            if *interface != self.function.control_interface
                && let Err(error) = self.usb.set_interface(*interface, 0)
            {
                debug!("idle interface {interface}: {error}");
            }
            if let Err(error) = self.usb.release_interface(*interface) {
                debug!("release interface {interface}: {error}");
            }
        }
        for interface in &self.detached {
            match self.usb.attach_kernel_driver(*interface) {
                Ok(()) => info!("kernel driver attached to interface {interface} again"),
                Err(error) => warn!("attach kernel driver to interface {interface}: {error}"),
            }
        }
    }
}

/// Whether a device whose link speed the kernel does not report runs at
/// high speed: a feedback endpoint of 4 bytes carries the Q16.16 format of
/// high speed, and a USB 2.0 device with a USB Audio 2.0 function is almost
/// always high speed.
fn assumed_high_speed(descriptors: &Descriptors, function: &AudioFunction) -> bool {
    function
        .alts
        .iter()
        .any(|alt| alt.feedback.is_some_and(|f| f.max_packet_size >= 4))
        || descriptors.device.usb_version >= 0x0200 && function.version == UacVersion::V2
}

/// Logs a multi-line description one record per line, so that loggers that
/// bound the size of a record keep all of it.
fn log_lines(text: &impl std::fmt::Display) {
    for line in text.to_string().lines() {
        info!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use luxoutput_pack::DsdWord;

    use super::*;
    use crate::audio::InterruptEndpoint;
    use crate::stream::Fill;
    use crate::usbfs::fake::{FakeDac, Script, repeated};

    #[test]
    fn e1da_is_assumed_high_speed() {
        let descriptors =
            Descriptors::parse(include_bytes!("../tests/fixtures/e1da-9039s.bin")).unwrap();
        let quirks = Quirks::lookup(0x2fc6, 0x6013, 0x0201, None);
        let function =
            AudioFunction::parse(&descriptors.configurations[0], false, &quirks).unwrap();
        assert!(assumed_high_speed(&descriptors, &function));
    }

    const PCM: Format = Format::Pcm {
        rate: 96_000,
        bits: 24,
    };

    #[test]
    fn a_late_source_plays_silence_that_counts_as_an_underrun() {
        let dac = FakeDac::e1da();
        let mut turn = 0;
        let source = Script(move |out: &mut [u8]| {
            turn += 1;
            let half = out.len() / 2;
            out.fill(0x11);
            match turn {
                2 => Fill::Data(half),
                4 => Fill::End(half),
                _ => Fill::Data(out.len()),
            }
        });
        let stream = dac
            .open()
            .start(PCM, 2, StreamConfig::default(), Box::new(source), None)
            .unwrap();
        let report = stream.wait().unwrap();
        let sent = std::mem::take(&mut dac.state().sent);
        let half = sent.len() / 8;
        let played: Vec<bool> = sent
            .chunks(half)
            .map(|audio| {
                assert!(audio.iter().all(|byte| *byte == audio[0]));
                audio[0] == 0x11
            })
            .collect();
        assert_eq!(
            played,
            [true, true, true, false, true, true, true, false],
            "the audio goes on after the gap"
        );
        assert_eq!(report.frames, (6 * half / 6) as u64);
        // The silence after the end of the audio is none.
        assert_eq!(report.underrun_frames, (half / 6) as u64);
        assert_eq!((report.packet_errors, report.short_packets), (0, 0));
    }

    #[test]
    fn a_format_change_moves_the_clock_and_the_alternate_setting() {
        let dac = FakeDac::e1da();
        let device = dac.open();
        dac.state().selected.clear();
        let dsd = Format::Dsd { rate: 11_289_600 };
        for (format, sample, alt_setting, clock) in
            [(PCM, 0x11, 2, 96_000u32), (dsd, 0x96, 4, 352_800)]
        {
            let stream = device
                .start(
                    format,
                    2,
                    StreamConfig::default(),
                    repeated(sample, 3),
                    None,
                )
                .unwrap();
            stream.wait().unwrap();
            let state = &mut *dac.state();
            assert_eq!(
                std::mem::take(&mut state.selected),
                [(1, alt_setting), (1, 0)]
            );
            assert_eq!(state.held((5, 1, 0)), clock.to_le_bytes());
            let sent = std::mem::take(&mut state.sent);
            assert!(!sent.is_empty() && sent.iter().all(|byte| *byte == sample));
        }
    }

    #[test]
    fn a_dac_unplugged_while_it_plays_ends_the_stream_as_lost() {
        let dac = FakeDac::e1da();
        let device = dac.open();
        let stream = device
            .start(
                PCM,
                2,
                StreamConfig::default(),
                repeated(0x11, usize::MAX),
                None,
            )
            .unwrap();
        assert!(!stream.is_finished());
        dac.state().unplugged = true;
        assert!(matches!(stream.wait(), Err(Error::DeviceLost)));
        assert!(matches!(
            device.start(PCM, 2, StreamConfig::default(), repeated(0x11, 1), None),
            Err(Error::DeviceLost)
        ));
    }

    #[test]
    fn the_confirmation_and_the_report_tell_what_played() {
        let dac = FakeDac::e1da();
        let stream = dac
            .open()
            .start(PCM, 2, StreamConfig::default(), repeated(0x11, 20), None)
            .unwrap();
        // 42 packets of 129 frames of 6 bytes fill the 32 KiB of a URB; 13 URBs hold 64 ms.
        let confirmation = Confirmation {
            format: PCM,
            wire: WireFormat::Pcm {
                subslot: 3,
                bits: 24,
                big_endian: false,
            },
            channels: 2,
            interface: 1,
            alt_setting: 2,
            clock_rate: 96_000,
            clock_rate_read: 96_000,
            clock_read_back: true,
            clock_valid: Some(true),
            active_alt_setting: None,
            high_speed: true,
            feedback: FeedbackMode::Explicit { endpoint: 0x81 },
            urb_duration: Duration::from_micros(42 * 125),
            queue: Duration::from_micros(13 * 42 * 125),
        };
        assert_eq!(stream.confirmation(), &confirmation);
        let report = stream.wait().unwrap();
        let state = dac.state();
        assert_eq!(report.confirmation, confirmation);
        assert_eq!(state.most_queued, 13 * 42);
        assert_eq!(report.urbs, 20);
        assert_eq!(report.bytes, state.sent.len() as u64);
        assert_eq!(report.frames, 20 * 42 * 12);
    }

    /// The driver on `dac`, with an interrupt endpoint on its AudioControl interface.
    fn open_with_interrupt(dac: &FakeDac) -> UacDevice {
        let mut device = dac.open();
        device.function.interrupt = Some(InterruptEndpoint {
            address: 0x83,
            max_packet_size: 6,
            interval: 8,
        });
        device
    }

    #[test]
    fn a_volume_the_dac_changes_while_it_plays_reaches_the_listener() {
        let dac = FakeDac::e1da();
        let device = open_with_interrupt(&dac);
        dac.state().hold((3, 2, 0), &(-20i16 * 256).to_le_bytes());
        // The current volume of the master channel of unit 3 changed.
        let message = vec![0x00, 0x01, 0x00, 0x02, 0x00, 0x03];
        dac.state().replies.insert(0x83, [message].into());
        let (heard, changes) = std::sync::mpsc::channel();
        let stream = device
            .start(
                PCM,
                2,
                StreamConfig::default(),
                repeated(0x11, usize::MAX),
                Some(Box::new(move |change| heard.send(change.db).unwrap())),
            )
            .unwrap();
        assert_eq!(
            changes.recv_timeout(Duration::from_secs(10)),
            Ok(Some(-20.0))
        );
        stream.stop().unwrap();
    }

    #[test]
    fn a_refused_interrupt_endpoint_leaves_the_audio_playing() {
        let dac = FakeDac::e1da();
        let device = open_with_interrupt(&dac);
        dac.state().refusing = Some((0x83, 0, rustix::io::Errno::NOSPC));
        let stream = device
            .start(PCM, 2, StreamConfig::default(), repeated(0x11, 20), None)
            .unwrap();
        assert_eq!(stream.wait().unwrap().urbs, 20);
    }

    #[test]
    fn a_dsd_word_wider_than_the_subslot_stays_within_the_packets() {
        let device = FakeDac::e1da().open();
        let mut alt = device.function.alts[0].clone();
        alt.subslot = 3;
        let wire = WireFormat::Dsd {
            word: DsdWord::U32Be,
            bit_reversed: false,
        };
        let plan = device
            .plan(&alt, wire, 352_800, None, &StreamConfig::default())
            .unwrap();
        assert!(plan.max_frames as usize * plan.frame_bytes <= alt.max_payload);
    }
}
