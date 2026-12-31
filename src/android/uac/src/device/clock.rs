// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The clock of a stream: the clock source behind the terminal of an
//! alternate setting, through clock selectors and multipliers, and its
//! rate, as Linux finds and sets it (`clock.c`).

use std::sync::atomic::Ordering;
use std::time::Duration;

use log::{info, warn};

use super::UacDevice;
use crate::audio::{Entity, StreamingAlt, UacVersion};
use crate::error::{Error, Result};

/// The clock source behind a terminal, and the ratio of the multipliers
/// between them: the terminal runs at the rate of the source times
/// `numerator / denominator`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockPath {
    pub source: u8,
    pub numerator: u64,
    pub denominator: u64,
}

/// What the device confirmed of the rate it was set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RateSet {
    /// The rate of the terminal, as the device read it back.
    pub read: u32,
    /// The device read the rate back.
    pub read_back: bool,
    /// The validity of the clock, when the device reports one.
    pub valid: Option<bool>,
}

/// What a clock source reports of its validity, as Linux takes it
/// (`uac_clock_source_is_valid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Validity {
    /// The source cannot tell: it is valid.
    Unreported,
    Valid,
    /// Reported invalid, taken as valid: an internal source of a single
    /// rate that drives the terminal directly, which some Denon DJ
    /// controllers always report invalid.
    Presumed,
    Invalid,
}

/// The partner of a rate in the other family, for the devices that swap
/// them (`QUIRK_FLAG_SWAP_RATES`).
pub(super) fn swapped(rate: u32) -> u32 {
    match rate {
        44100 => 48000,
        48000 => 44100,
        88200 => 96000,
        96000 => 88200,
        176400 => 192000,
        192000 => 176400,
        rate => rate,
    }
}

impl UacDevice {
    /// The rates a clock entity runs at: those of its sources, through the
    /// ratio of the multipliers on the way. A multiplier whose ratio is
    /// unknown counts as 1:1, as Linux takes it.
    pub(crate) fn clock_entity_rates(&self, clock: u8, depth: usize) -> Vec<u32> {
        if depth > self.function.entities.len() {
            return Vec::new();
        }
        let mut rates: Vec<u32> = match self.function.entity(clock) {
            Some(Entity::ClockSource { id, .. }) => self
                .clock_rates
                .iter()
                .find(|(source, _)| source == id)
                .map(|(_, rates)| rates.clone())
                .unwrap_or_default(),
            Some(Entity::ClockSelector { sources, .. }) => {
                let inputs = match self.quirks.clock_input() {
                    Some(pin) => sources.get(pin as usize - 1).map(std::slice::from_ref),
                    None => Some(sources.as_slice()),
                };
                inputs
                    .unwrap_or_default()
                    .iter()
                    .flat_map(|input| self.clock_entity_rates(*input, depth + 1))
                    .collect()
            }
            Some(Entity::ClockMultiplier { id, source, .. }) => {
                let (numerator, denominator) = self.ratio(*id);
                self.clock_entity_rates(*source, depth + 1)
                    .into_iter()
                    .filter_map(|rate| {
                        let scaled = rate as u64 * numerator;
                        scaled
                            .is_multiple_of(denominator)
                            .then(|| u32::try_from(scaled / denominator).ok())
                            .flatten()
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        rates.sort_unstable();
        rates.dedup();
        rates
    }

    fn ratio(&self, multiplier: u8) -> (u64, u64) {
        self.ratios
            .iter()
            .find(|(id, _)| *id == multiplier)
            .map_or((1, 1), |(_, (p, q))| (*p as u64, *q as u64))
    }

    /// Whether a clock source reports a valid clock, as Linux takes it
    /// (`uac_clock_source_is_valid`): a validity that cannot be read is
    /// invalid.
    fn source_valid(&self, source: u8, alt: &StreamingAlt) -> Result<Validity> {
        let Some(Entity::ClockSource {
            attributes,
            validity,
            ..
        }) = self.function.entity(source)
        else {
            return Err(Error::NotAudio(format!(
                "clock {source} is not a clock source"
            )));
        };
        if !validity.readable() {
            return Ok(Validity::Unreported);
        }
        let read = || match self.controls.clock_valid(source) {
            Ok(valid) => Ok(Some(valid)),
            Err(Error::DeviceLost) => Err(Error::DeviceLost),
            Err(error) => {
                warn!("clock {source} validity unreadable: {error}");
                Ok(None)
            }
        };
        match read()? {
            Some(true) => return Ok(Validity::Valid),
            Some(false) => {}
            None => return Ok(Validity::Invalid),
        }
        let single_internal = self.alt_rates(alt).len() == 1
            && self.function.terminal_clock(alt.terminal_link) == Some(source)
            && attributes & 0x03 != 0;
        if single_internal {
            warn!("clock {source} reports itself invalid: taken as valid, internal of one rate");
            return Ok(Validity::Presumed);
        }
        if self.quirks.slow_clock_validity() {
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(100));
                match read()? {
                    Some(true) => return Ok(Validity::Valid),
                    Some(false) => {}
                    None => return Ok(Validity::Invalid),
                }
            }
        }
        Ok(Validity::Invalid)
    }

    /// Walks from a clock entity to its clock source.
    ///
    /// With `validate`, the source must be valid; a selector whose current
    /// input fails moves, when it can, to another input that passes.
    /// Without, the walk follows the current inputs. With `write`, a selector
    /// is set again to the input found, unless the device asks to skip it,
    /// and read back; without, the walk only reads.
    pub(crate) fn find_source(
        &self,
        alt: &StreamingAlt,
        clock: u8,
        validate: bool,
        write: bool,
        ratio: (u64, u64),
        depth: usize,
    ) -> Result<Option<ClockPath>> {
        if depth > self.function.entities.len() {
            return Err(Error::NotAudio("clock loop".into()));
        }
        match self.function.entity(clock) {
            Some(Entity::ClockSource { id, .. }) => {
                let path = ClockPath {
                    source: *id,
                    numerator: ratio.0,
                    denominator: ratio.1,
                };
                Ok(
                    (!validate || self.source_valid(*id, alt)? != Validity::Invalid)
                        .then_some(path),
                )
            }
            Some(Entity::ClockMultiplier { id, source, .. }) => {
                let (numerator, denominator) = self.ratio(*id);
                let ratio = (ratio.0 * numerator, ratio.1 * denominator);
                self.find_source(alt, *source, validate, write, ratio, depth + 1)
            }
            Some(Entity::ClockSelector {
                id,
                sources,
                selector,
            }) => {
                let id = *id;
                let set = |pin: u8| -> Result<bool> {
                    self.controls.set_clock_selector(id, pin)?;
                    let read = self.controls.clock_selector(id)?;
                    info!("clock selector {id} set to input {pin}, read back {read}");
                    Ok(read == pin)
                };
                // A device that needs it stays on its input.
                if let Some(pin) = self.quirks.clock_input().filter(|_| write) {
                    let input = *sources.get(pin as usize - 1).ok_or_else(|| {
                        Error::NotAudio(format!("clock selector {id} has no input {pin}"))
                    })?;
                    if selector.writable() && !set(pin)? {
                        return Err(Error::Unsupported(format!(
                            "clock selector {id} does not stay on input {pin}"
                        )));
                    }
                    return self.find_source(alt, input, validate, write, ratio, depth + 1);
                }
                // As Linux with automatic clock selection: a selector that
                // cannot tell its input, or tells one it does not have,
                // moves to another input whose source is valid.
                let searching = validate && write;
                let current = if sources.len() == 1 {
                    1
                } else {
                    match self.controls.clock_selector(id) {
                        Ok(pin) if (1..=sources.len()).contains(&(pin as usize)) => pin,
                        Ok(pin) if searching => {
                            warn!("clock selector {id} reports the input {pin}");
                            0
                        }
                        Ok(pin) => {
                            return Err(Error::NotAudio(format!(
                                "clock selector {id} on input {pin}"
                            )));
                        }
                        Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                        Err(error) if searching => {
                            warn!("clock selector {id} unreadable: {error}");
                            0
                        }
                        Err(error) => return Err(error),
                    }
                };
                if current != 0 {
                    let input = sources[current as usize - 1];
                    let found =
                        match self.find_source(alt, input, validate, write, ratio, depth + 1) {
                            Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                            Err(error) if searching => {
                                warn!("clock selector {id} input {current}: {error}");
                                None
                            }
                            found => found?,
                        };
                    if found.is_some() {
                        let again = write
                            && selector.writable()
                            && sources.len() > 1
                            && !self.quirks.skip_clock_selector();
                        if again && !set(current)? {
                            return Err(Error::Unsupported(format!(
                                "clock selector {id} does not stay on input {current}"
                            )));
                        }
                        return Ok(found);
                    }
                    if !validate {
                        return Ok(None);
                    }
                }
                if !write || !selector.writable() {
                    return Ok(None);
                }
                for (pin, input) in (1u8..).zip(sources) {
                    if pin == current {
                        continue;
                    }
                    let found =
                        match self.find_source(alt, *input, validate, write, ratio, depth + 1) {
                            Ok(Some(found)) => found,
                            Ok(None) => continue,
                            Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                            Err(error) => {
                                warn!("clock selector {id} input {pin}: {error}");
                                continue;
                            }
                        };
                    match set(pin) {
                        Ok(true) => return Ok(Some(found)),
                        Ok(false) => {}
                        Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                        Err(error) => warn!("clock selector {id} input {pin}: {error}"),
                    }
                }
                Ok(None)
            }
            _ => Err(Error::NotAudio(format!("clock entity {clock} missing"))),
        }
    }

    /// The clock path of an alternate setting as the device has it now,
    /// without changing it.
    pub(crate) fn current_clock(&self, alt: &StreamingAlt) -> Result<ClockPath> {
        let clock = self
            .function
            .terminal_clock(alt.terminal_link)
            .ok_or_else(|| {
                Error::NotAudio(format!("terminal {} has no clock", alt.terminal_link))
            })?;
        self.find_source(alt, clock, false, false, (1, 1), 0)?
            .ok_or_else(|| Error::NotAudio(format!("no clock source behind clock {clock}")))
    }

    /// The rate of the terminal of an alternate setting, as the device
    /// reads it now.
    pub(crate) fn read_rate(&self, alt: &StreamingAlt) -> Result<Option<u32>> {
        match self.function.version {
            UacVersion::V1 => self.controls.endpoint_rate(alt.endpoint_address),
            UacVersion::V2 => {
                let path = self.current_clock(alt)?;
                let read = self.controls.clock_rate(path.source)?;
                let read = if self.quirks.swap_rates() {
                    read.map(swapped)
                } else {
                    read
                };
                Ok(
                    read.map(|rate| {
                        (rate as u64 * path.numerator / path.denominator.max(1)) as u32
                    }),
                )
            }
        }
    }

    /// Sets the sampling frequency of the endpoint of a USB Audio 1.0
    /// alternate setting, and of the capture endpoint whose packets carry
    /// its rate, and reads them back, as Linux does (`set_sample_rate_v1`):
    /// an endpoint without the control keeps its rate, and a rate that
    /// cannot be read leaves it unconfirmed; after three failed reads, or a
    /// read of no rate, the device is not asked again.
    pub(crate) fn set_rate_v1(
        &self,
        alt: &StreamingAlt,
        rate: u32,
        implicit: Option<&StreamingAlt>,
    ) -> Result<RateSet> {
        let mut read_back = true;
        for endpoint_alt in std::iter::once(alt).chain(implicit) {
            let endpoint = endpoint_alt.endpoint_address;
            if !endpoint_alt.rate_control {
                info!("endpoint {endpoint:#04x} has no sampling frequency control");
                read_back = false;
                continue;
            }
            self.controls.set_endpoint_rate(endpoint, rate)?;
            if self.quirks.skip_rate_readback() {
                warn!(
                    "endpoint {endpoint:#04x} rate set to {rate}, not read back: the device does not take it"
                );
                read_back = false;
                continue;
            }
            if self.rate_read_errors.load(Ordering::Relaxed) > 2 {
                info!("endpoint {endpoint:#04x} rate set to {rate}, not read back: reads failed");
                read_back = false;
                continue;
            }
            match self.controls.endpoint_rate(endpoint) {
                Ok(Some(read)) if read == rate => {
                    info!("endpoint {endpoint:#04x} rate set to {rate}, read back {read}");
                }
                Ok(Some(read)) if read != 0 => {
                    return Err(Error::RateNotConfirmed {
                        requested: rate,
                        reported: Some(read),
                    });
                }
                Ok(_) => {
                    warn!(
                        "endpoint {endpoint:#04x} rate set to {rate}, reads no rate: not asked again"
                    );
                    self.rate_read_errors.store(3, Ordering::Relaxed);
                    read_back = false;
                }
                Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                Err(error) => {
                    warn!("endpoint {endpoint:#04x} rate set to {rate}, unreadable: {error}");
                    self.rate_read_errors.fetch_add(1, Ordering::Relaxed);
                    read_back = false;
                }
            }
        }
        Ok(RateSet {
            read: rate,
            read_back,
            valid: None,
        })
    }

    /// Sets the clock of a USB Audio 2.0 alternate setting as Linux does
    /// (`set_sample_rate_v2v3`): finds a valid clock source, moving
    /// selectors where it must, sets it unless it already runs at the rate
    /// and reads it back, then checks that it reports itself valid.
    pub(crate) fn set_rate_v2(&self, alt: &StreamingAlt, rate: u32) -> Result<RateSet> {
        let clock = self
            .function
            .terminal_clock(alt.terminal_link)
            .ok_or_else(|| {
                Error::NotAudio(format!("terminal {} has no clock", alt.terminal_link))
            })?;
        let found = match self.find_source(alt, clock, true, true, (1, 1), 0)? {
            Some(path) => path,
            // An external source may report itself invalid until it runs at
            // the rate: the current one is set, then checked.
            None => {
                let current = self.find_source(alt, clock, false, true, (1, 1), 0);
                if self.quirks.ignore_clock_source() {
                    warn!("no valid clock source plays {rate} Hz: the device has fixed rates");
                    return Ok(RateSet {
                        read: rate,
                        read_back: false,
                        valid: None,
                    });
                }
                current?.ok_or(Error::ClockInvalid { clock })?
            }
        };
        let source = found.source;
        let at_source = rate as u64 * found.denominator;
        if !at_source.is_multiple_of(found.numerator) {
            return Err(Error::Unsupported(format!(
                "{rate} Hz is not a multiple of the clock multiplier ratio {}/{}",
                found.numerator, found.denominator
            )));
        }
        let at_source = (at_source / found.numerator) as u32;
        let written = if self.quirks.swap_rates() {
            swapped(at_source)
        } else {
            at_source
        };
        let Some(Entity::ClockSource { frequency, .. }) = self.function.entity(source) else {
            return Err(Error::NotAudio(format!(
                "clock {source} is not a clock source"
            )));
        };
        let read = || match self.controls.clock_rate(source) {
            Ok(read) => Ok(read.filter(|read| *read != 0)),
            Err(Error::DeviceLost) => Err(Error::DeviceLost),
            Err(error) => {
                warn!("clock {source} rate unreadable: {error}");
                Ok(None)
            }
        };
        let previous = if self.quirks.always_set_rate() {
            None
        } else {
            read()?
        };
        let read = if previous == Some(written) {
            info!("clock {source} already at {written}");
            previous
        } else {
            let read = if frequency.writable() {
                self.controls.set_clock_rate(source, written)?;
                read()?
            } else {
                info!("clock {source} has a fixed rate");
                previous
            };
            info!("clock {source} set to {written}, read back {read:?}");
            // TEAC devices take the interface right after a change of the
            // family of rates.
            let family = |rate: u32| rate.is_multiple_of(48000);
            if self.quirks.immediate_interface()
                && family(at_source) != family(previous.unwrap_or(0))
            {
                self.select_alt(alt)?;
            }
            read
        };
        if read.is_some_and(|read| read != written) {
            return Err(Error::RateNotConfirmed {
                requested: rate,
                reported: read
                    .map(|read| (read as u64 * found.numerator / found.denominator) as u32),
            });
        }
        let validity = self.source_valid(source, alt)?;
        if validity == Validity::Invalid {
            return Err(Error::ClockInvalid { clock: source });
        }
        Ok(RateSet {
            read: rate,
            read_back: read.is_some(),
            valid: (validity == Validity::Valid).then_some(true),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::BusSpeed;
    use crate::usbfs::fake::FakeDac;

    #[test]
    fn a_rate_that_cannot_be_read_back_plays_unconfirmed() {
        let dac = FakeDac::e1da();
        dac.state().unreadable_once_written = Some((5, 1, 0));
        let device = UacDevice::connect(Arc::new(dac.plug()), BusSpeed::Automatic, false).unwrap();
        let set = device
            .set_rate_v2(&device.function.alts[0], 96_000)
            .unwrap();
        assert_eq!(dac.state().held((5, 1, 0)), 96_000u32.to_le_bytes());
        assert_eq!(set.read, 96_000);
        assert!(!set.read_back);
    }
}
