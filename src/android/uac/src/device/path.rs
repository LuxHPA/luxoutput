// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The playback path of a streaming terminal: the hardware volume on it,
//! the other volumes and mutes of its Feature Units, which playback brings
//! to 0 dB and unmutes as the Linux player does, and the other units, which
//! it leaves as found and reports when they may change the samples.

use std::ops::RangeInclusive;

use log::{info, warn};

use super::UacDevice;
use crate::audio::{AudioFunction, Entity, FeatureControl, ProcessingKind, TERMINAL_USB_STREAMING};
use crate::control::Subrange;
use crate::descriptor::hex;
use crate::error::{Error, Result};
use crate::quirks::{Quirks, VolumeScale};

/// The lowest value of a volume control below which the class reserves
/// 0x8000 for silence: −128 dB.
const SILENCE: i16 = i16::MIN;

/// A volume whose maximum is at or below −96 dB has no dB scale (Linux
/// `get_min_max_with_quirks`).
const BOGUS_MAX: i16 = -96 * 256;

/// The span in dB that a volume without a dB scale covers, linear in its
/// raw values, as the Linux player maps it.
const RAW_SPAN_DB: f64 = 72.0;

/// The hardware volume of a playback path: a Feature Unit.
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeControl {
    /// The streaming input terminal of the path.
    pub terminal: u8,
    pub unit: u8,
    /// Channels whose volume is set: the master channel alone when it has
    /// a volume control, otherwise every channel that has one.
    pub channels: Vec<u8>,
    /// Range of the raw values, as the device reported it and its quirks
    /// correct it; none when it is unreadable or empty, which leaves the
    /// volume unwritten.
    pub range: Option<Subrange<i16>>,
    pub scale: VolumeScale,
    /// The device answers a read of the volume; otherwise the volume reads
    /// as the level last written.
    pub readable: bool,
    /// The lowest value mutes.
    pub minimum_mutes: bool,
    /// Channels whose mute is set: the master channel alone when it has a
    /// mute control, otherwise every channel that has one.
    pub mute_channels: Vec<u8>,
}

impl VolumeControl {
    /// The dB of a raw value.
    pub fn db(&self, raw: i16) -> f64 {
        let fraction = |range: Subrange<i16>| {
            (raw as f64 - range.min as f64) / (range.max as f64 - range.min as f64)
        };
        match (self.scale, self.range) {
            (VolumeScale::Linear, Some(range)) if range.max > range.min => {
                20.0 * fraction(range).max(1e-5).log10()
            }
            (VolumeScale::Raw, Some(range)) if range.max > range.min => {
                RAW_SPAN_DB * (fraction(range) - 1.0)
            }
            (VolumeScale::Segments(table), _) => {
                let raw = raw as f64;
                table
                    .iter()
                    .find(|(_, last, ..)| raw <= *last as f64)
                    .or(table.last())
                    .map_or(0.0, |&(first, last, low, high)| {
                        let span = (last - first).max(1) as f64;
                        low + (high - low) * ((raw - first as f64) / span).clamp(0.0, 1.0)
                    })
            }
            _ => raw as f64 / 256.0,
        }
    }

    /// The steps of the range, from the lowest raw value to the highest, which
    /// is a step even where `res` does not lead to it; for a linear scale from
    /// the step above silence.
    pub fn steps(&self) -> Option<RangeInclusive<i64>> {
        let range = self.range?;
        let span = range.max.abs_diff(range.min);
        let highest = i64::from(span.div_ceil(range.res.max(1).unsigned_abs()));
        let lowest = i64::from(self.scale == VolumeScale::Linear).min(highest);
        Some(lowest..=highest)
    }

    /// The raw value of a step of [`VolumeControl::steps`].
    fn step_raw(range: Subrange<i16>, step: i64) -> i16 {
        let raw = i64::from(range.min) + step * i64::from(range.res.max(1));
        raw.min(i64::from(range.max)) as i16
    }

    /// The dB of a step of [`VolumeControl::steps`].
    pub fn step_level(&self, step: i64) -> Option<f64> {
        self.range.map(|range| self.db(Self::step_raw(range, step)))
    }

    /// The highest raw value of the range whose level is at or below `db`;
    /// the lowest one when every value is above it.
    pub fn raw(&self, db: f64) -> Option<i16> {
        let range = self.range?;
        if !db.is_finite() {
            return None;
        }
        let raw = (0..=*self.steps()?.end())
            .rev()
            .map(|step| Self::step_raw(range, step))
            .find(|raw| self.db(*raw) <= db);
        Some(raw.unwrap_or(range.min))
    }

    /// The lowest level of the range in dB; for a linear scale the step
    /// above silence.
    pub fn min_db(&self) -> Option<f64> {
        self.step_level(*self.steps()?.start())
    }

    /// The highest level of the range in dB.
    pub fn max_db(&self) -> Option<f64> {
        self.range.map(|range| self.db(range.max))
    }

    /// The step in dB, when the scale has one.
    pub fn step_db(&self) -> Option<f64> {
        match self.scale {
            VolumeScale::Db => self.range.map(|range| range.res as f64 / 256.0),
            _ => None,
        }
    }
}

/// A control that the preparation of the path wrote, and the value it
/// held before.
#[derive(Clone, Debug, PartialEq)]
struct Written {
    entity: u8,
    selector: u8,
    channel: u8,
    found: Vec<u8>,
}

/// How the path was left for playback.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathReport {
    /// The hardware volume read back after it was set.
    pub volume_db: Option<f64>,
    /// The hardware mute read back after it was set.
    pub muted: Option<bool>,
    /// The controls that may still change the samples on their way to the
    /// outputs, as found.
    pub active: Vec<String>,
    /// The channels of the hardware volume, as found.
    driven: Vec<Written>,
    /// The other controls written, in order, as found.
    written: Vec<Written>,
}

/// The volume range a device reported, as its quirks correct it, and how
/// it maps to dB, as Linux takes them (`get_min_max_with_quirks`,
/// `snd_usb_mixer_fu_apply_quirk`, `check_insane_volume_range`); none when
/// the range is empty, which leaves the volume unwritten.
fn valid_range(
    quirks: &Quirks,
    unit: u8,
    reported: Subrange<i16>,
) -> Option<(Subrange<i16>, VolumeScale)> {
    let mut range = quirks.volume_range(reported);
    range.res = range.res.max(1);
    if range.max <= range.min {
        warn!("unit {unit}: volume range {reported:?} is empty: the volume is not written");
        return None;
    }
    let mut scale = quirks.volume_scale(unit, range);
    if scale == VolumeScale::Db && range.max <= BOGUS_MAX {
        warn!("unit {unit}: volume range {reported:?} has bogus dB values: taken without dB");
        scale = VolumeScale::Raw;
    }
    if scale == VolumeScale::Db {
        let span = range.max as i32 - range.min as i32;
        let threshold = if range.min < 0 && range.max >= 0 {
            24576
        } else if range.max < 0 {
            1024
        } else {
            384
        };
        if span < 256 || span / range.res as i32 > threshold {
            warn!("unit {unit}: volume range {reported:?} is unlikely, linear or of a wrong step");
        }
    }
    Some((range, scale))
}

/// Whether the signal of `from` reaches `to`.
fn reaches(function: &AudioFunction, from: u8, to: u8, depth: usize) -> bool {
    from == to
        || depth <= function.entities.len()
            && function
                .consumers(from)
                .any(|consumer| reaches(function, consumer.id(), to, depth + 1))
}

/// Whether the signal of `from` reaches an output terminal other than a
/// streaming one without going through `through`.
fn escapes(function: &AudioFunction, from: u8, through: u8, depth: usize) -> bool {
    if from == through || depth > function.entities.len() {
        return false;
    }
    match function.entity(from) {
        Some(Entity::OutputTerminal { terminal_type, .. }) => {
            *terminal_type != TERMINAL_USB_STREAMING
        }
        _ => function
            .consumers(from)
            .any(|consumer| escapes(function, consumer.id(), through, depth + 1)),
    }
}

/// The address of a control, entity, selector and channel, and whether it
/// may go from the value read to its target.
type Writable<'a> = ((u8, u8, u8), &'a dyn Fn(&[u8]) -> bool);

impl UacDevice {
    /// The hardware volume of the paths from a streaming terminal: the
    /// Feature Unit nearest an output with a volume control, otherwise
    /// with a mute control.
    pub(crate) fn probe_volume(&self, terminal: u8) -> Result<Option<VolumeControl>> {
        let paths = self.function.playback_paths(terminal);
        let units = paths.iter().flat_map(|(_, path)| path.iter());
        let feature = |wanted: FeatureControl| {
            units
                .clone()
                .find_map(|id| match self.function.entity(*id) {
                    Some(Entity::FeatureUnit { id, channels, .. })
                        if channels
                            .iter()
                            .any(|controls| controls.get(wanted).writable()) =>
                    {
                        Some((*id, channels))
                    }
                    _ => None,
                })
        };
        let Some((unit, channels)) =
            feature(FeatureControl::Volume).or_else(|| feature(FeatureControl::Mute))
        else {
            return Ok(None);
        };
        let writable = |control: FeatureControl| -> Vec<u8> {
            if channels
                .first()
                .is_some_and(|master| master.get(control).writable())
            {
                vec![0]
            } else {
                (1..channels.len() as u8)
                    .filter(|channel| channels[*channel as usize].get(control).writable())
                    .collect()
            }
        };
        let volume_channels = writable(FeatureControl::Volume);
        let mut scale = VolumeScale::Db;
        let range = match volume_channels.first() {
            Some(channel) => match self.controls.volume_range(unit, *channel) {
                Ok(reported) => valid_range(&self.quirks, unit, reported).map(|(range, found)| {
                    scale = found;
                    range
                }),
                Err(Error::DeviceLost) => return Err(Error::DeviceLost),
                Err(error) => {
                    warn!("unit {unit}: volume range unreadable: {error}");
                    None
                }
            },
            None => None,
        };
        Ok(Some(VolumeControl {
            terminal,
            unit,
            channels: volume_channels,
            range,
            scale,
            readable: !self.quirks.volume_unreadable(),
            minimum_mutes: self.quirks.minimum_mutes(),
            mute_channels: writable(FeatureControl::Mute),
        }))
    }

    /// Reads a control and, when it is off `target`, writes `target` to
    /// it when `write` gives its address and lets it go there from the
    /// value read, then reads it back. A control that stays off target is
    /// reported as active.
    fn settle(
        &self,
        report: &mut PathReport,
        what: &str,
        read: &dyn Fn() -> Result<Vec<u8>>,
        target: &[u8],
        write: Option<Writable>,
    ) -> Result<()> {
        let current = match read() {
            Ok(current) => current,
            Err(Error::DeviceLost) => return Err(Error::DeviceLost),
            Err(error) => {
                report.active.push(format!("{what}: unreadable ({error})"));
                return Ok(());
            }
        };
        if current == target {
            return Ok(());
        }
        let Some(((entity, selector, channel), _)) = write.filter(|(_, allowed)| allowed(&current))
        else {
            warn!("{what}: {} left as found", hex(&current));
            report
                .active
                .push(format!("{what}: {} left as found", hex(&current)));
            return Ok(());
        };
        let applied = self
            .controls
            .set(entity, selector, channel, target)
            .and_then(|()| read());
        report.written.push(Written {
            entity,
            selector,
            channel,
            found: current.clone(),
        });
        match applied {
            Ok(read) if read == target => {
                info!("{what}: {} set to {}", hex(&current), hex(target));
                Ok(())
            }
            Ok(read) => {
                report.active.push(format!(
                    "{what}: set to {}, reads {}",
                    hex(target),
                    hex(&read)
                ));
                Ok(())
            }
            Err(Error::DeviceLost) => Err(Error::DeviceLost),
            Err(error) => {
                report.active.push(format!("{what}: not set ({error})"));
                Ok(())
            }
        }
    }

    /// Prepares the path of the selected terminal for playback, as the
    /// Linux player does: the hardware volume goes to `db` and its mute to
    /// `mute` when given; every other volume of the Feature Units on the
    /// paths to the outputs goes to the level of its range nearest 0 dB, and
    /// every other mute off. Every other control and unit stays as found, and
    /// is reported when it may change the samples.
    ///
    /// Nothing plays louder than the level asked for: the hardware volume
    /// goes to its minimum first, and only once it reads it back the other
    /// volumes and mutes go up, those whose every route to an output goes
    /// through it. Without a hardware volume they go up only with
    /// `samples_attenuated`, when the player attenuates the samples. The
    /// hardware volume goes to `db` last. Other changes are lowering ones.
    /// On an error what was written is put back as found.
    pub fn open_path(
        &self,
        db: Option<f64>,
        mute: Option<bool>,
        samples_attenuated: bool,
    ) -> Result<PathReport> {
        let mut report = PathReport::default();
        let prepared = (|| -> Result<()> {
            let control = self.volume_control();
            let terminal = self.terminal.unwrap_or_default();
            let driven = match (&control, db) {
                (Some(control), Some(db)) if !control.channels.is_empty() => {
                    control.range.map(|range| (control, range, db))
                }
                _ => None,
            };
            let mut at_minimum = false;
            if let Some((control, range, _)) = driven {
                for channel in &control.channels {
                    // A volume that is not read is put back at its minimum.
                    let found = if control.readable {
                        self.controls.volume(control.unit, *channel)?
                    } else {
                        range.min
                    };
                    report.driven.push(Written {
                        entity: control.unit,
                        selector: FeatureControl::Volume.selector(),
                        channel: *channel,
                        found: found.to_le_bytes().to_vec(),
                    });
                    self.controls
                        .set_volume(control.unit, *channel, range.min)?;
                }
                at_minimum = control.readable;
                for channel in control.channels.iter().filter(|_| control.readable) {
                    at_minimum &= self.controls.volume(control.unit, *channel)? == range.min;
                }
                if !at_minimum {
                    warn!("the hardware volume does not read back its minimum: nothing is raised");
                }
            }
            let unit = control.as_ref().map(|control| control.unit);
            let may_raise = |id: u8| match (driven, unit) {
                (Some(_), Some(unit)) => {
                    at_minimum
                        && (reaches(&self.function, unit, id, 0)
                            || !escapes(&self.function, id, unit, 0))
                }
                _ => samples_attenuated,
            };
            let version = self.function.version;
            let mut visited = Vec::new();
            for (_, path) in self.function.playback_paths(terminal) {
                for (position, id) in path.iter().enumerate() {
                    if visited.contains(id) {
                        continue;
                    }
                    visited.push(*id);
                    let upstream = path.get(position + 1).copied().unwrap_or(terminal);
                    let raise = may_raise(*id);
                    match self.function.entity(*id) {
                        Some(Entity::FeatureUnit { id, channels, .. }) => {
                            let id = *id;
                            for (channel, controls) in (0u8..).zip(channels) {
                                for (feature, access) in controls.present() {
                                    let hardware_control =
                                        control.as_ref().is_some_and(|control| {
                                            control.unit == id
                                                && (feature == FeatureControl::Volume
                                                    && control.channels.contains(&channel)
                                                    || feature == FeatureControl::Mute
                                                        && control.mute_channels.contains(&channel))
                                        });
                                    if hardware_control {
                                        continue;
                                    }
                                    let selector = feature.selector();
                                    let size = if feature == FeatureControl::GraphicEqualizer {
                                        36
                                    } else {
                                        feature.size(version)
                                    };
                                    let read = || -> Result<Vec<u8>> {
                                        let mut data = vec![0u8; size];
                                        let done =
                                            self.controls.get(id, selector, channel, &mut data)?;
                                        data.truncate(done);
                                        Ok(data)
                                    };
                                    let what = format!("unit {id} channel {channel} {feature:?}");
                                    let mut target = vec![0u8; feature.size(version)];
                                    match feature {
                                        FeatureControl::GraphicEqualizer => match read() {
                                            Ok(current) if current.len() >= 4 => {
                                                target = current;
                                                target[4..].fill(0);
                                            }
                                            _ => {}
                                        },
                                        FeatureControl::Volume
                                            if self.quirks.volume_unreadable() =>
                                        {
                                            report
                                                .active
                                                .push(format!("{what}: not read on this device"));
                                            continue;
                                        }
                                        FeatureControl::Volume => {
                                            let level =
                                                match self.controls.volume_range(id, channel) {
                                                    Ok(reported) => {
                                                        valid_range(&self.quirks, id, reported)
                                                    }
                                                    Err(Error::DeviceLost) => {
                                                        return Err(Error::DeviceLost);
                                                    }
                                                    Err(error) => {
                                                        warn!("{what}: range unreadable: {error}");
                                                        None
                                                    }
                                                }
                                                .map(|(range, scale)| VolumeControl {
                                                    terminal,
                                                    unit: id,
                                                    channels: vec![channel],
                                                    range: Some(range),
                                                    scale,
                                                    readable: true,
                                                    minimum_mutes: false,
                                                    mute_channels: Vec::new(),
                                                });
                                            let Some(level) = level else {
                                                report.active.push(format!("{what}: no range"));
                                                continue;
                                            };
                                            let range = level.range.unwrap_or(Subrange {
                                                min: 0,
                                                max: 0,
                                                res: 1,
                                            });
                                            target = level
                                                .raw(level.db(range.min).max(0.0))
                                                .unwrap_or(range.max)
                                                .to_le_bytes()
                                                .to_vec();
                                        }
                                        _ => {}
                                    }
                                    let volume_target = i16::from_le_bytes([
                                        target.first().copied().unwrap_or(0),
                                        target.get(1).copied().unwrap_or(0),
                                    ]);
                                    let allowed = |current: &[u8]| {
                                        access.writable()
                                            && (raise
                                                || feature == FeatureControl::Volume
                                                    && current.len() == 2
                                                    && i16::from_le_bytes([current[0], current[1]])
                                                        > volume_target)
                                    };
                                    let write = matches!(
                                        feature,
                                        FeatureControl::Volume | FeatureControl::Mute
                                    )
                                    .then_some((
                                        (id, selector, channel),
                                        &allowed as &dyn Fn(&[u8]) -> bool,
                                    ));
                                    self.settle(&mut report, &what, &read, &target, write)?;
                                }
                            }
                        }
                        Some(Entity::MixerUnit {
                            id,
                            sources,
                            channels: outputs,
                            controls,
                        }) => {
                            let id = *id;
                            let pin = sources.iter().position(|source| *source == upstream);
                            let mut first = 1u8;
                            let mut inputs = Vec::new();
                            for (index, source) in sources.iter().enumerate() {
                                let count = self.function.cluster_channels(*source).unwrap_or(0);
                                inputs.push((index, first, count));
                                first = first.saturating_add(count);
                            }
                            for (index, first, count) in inputs {
                                for input in first..first.saturating_add(count) {
                                    for output in 1..=*outputs {
                                        let bit = (input as usize - 1) * *outputs as usize
                                            + output as usize
                                            - 1;
                                        let programmable = controls
                                            .get(bit / 8)
                                            .is_some_and(|byte| byte & (0x80 >> (bit % 8)) != 0);
                                        if !programmable {
                                            continue;
                                        }
                                        let target =
                                            if Some(index) == pin && input - first + 1 == output {
                                                0i16
                                            } else {
                                                SILENCE
                                            };
                                        let read = || {
                                            self.controls
                                                .mixer(id, input, output, *outputs)
                                                .map(|value| value.to_le_bytes().to_vec())
                                        };
                                        self.settle(
                                            &mut report,
                                            &format!("mixer {id} input {input} to output {output}"),
                                            &read,
                                            &target.to_le_bytes(),
                                            None,
                                        )?;
                                    }
                                }
                            }
                        }
                        Some(Entity::SelectorUnit { id, sources, .. }) => {
                            let id = *id;
                            let Some(pin) = sources.iter().position(|source| *source == upstream)
                            else {
                                continue;
                            };
                            let read = || self.controls.selector_unit(id).map(|pin| vec![pin]);
                            self.settle(
                                &mut report,
                                &format!("selector {id}"),
                                &read,
                                &[pin as u8 + 1],
                                None,
                            )?;
                        }
                        Some(Entity::ProcessingUnit {
                            id,
                            kind,
                            process,
                            enable,
                            ..
                        }) => {
                            let id = *id;
                            let name = match kind {
                                ProcessingKind::Processing => "processing",
                                ProcessingKind::Extension => "extension",
                                ProcessingKind::Effect => "effect",
                            };
                            let what = format!("{name} unit {id} ({process:#06x})");
                            if !enable.iter().any(|access| access.readable()) {
                                report.active.push(format!("{what}: no Enable control"));
                                continue;
                            }
                            for (channel, access) in (0u8..).zip(enable) {
                                if !access.readable() {
                                    continue;
                                }
                                let read =
                                    || self.controls.enabled(id, channel).map(|on| vec![on as u8]);
                                self.settle(
                                    &mut report,
                                    &format!("{what} channel {channel} enabled"),
                                    &read,
                                    &[0],
                                    None,
                                )?;
                            }
                        }
                        Some(Entity::SampleRateConverter { id, .. }) => {
                            report.active.push(format!("sample rate converter {id}"));
                        }
                        _ => {}
                    }
                }
            }
            if let Some((_, _, db)) = driven {
                report.volume_db = Some(self.set_volume_db(db)?);
            }
            if let (Some(control), Some(mute)) = (&control, mute)
                && !control.mute_channels.is_empty()
            {
                for channel in &control.mute_channels {
                    report.written.push(Written {
                        entity: control.unit,
                        selector: FeatureControl::Mute.selector(),
                        channel: *channel,
                        found: vec![self.controls.mute(control.unit, *channel)? as u8],
                    });
                }
                report.muted = Some(self.set_mute(mute)?);
            }
            if report.active.is_empty() {
                info!("playback path of terminal {terminal}: nothing on it changes the samples");
            } else {
                warn!("playback path of terminal {terminal}: {:?}", report.active);
            }
            Ok(())
        })();
        match prepared {
            Ok(()) => Ok(report),
            Err(Error::DeviceLost) => Err(Error::DeviceLost),
            Err(error) => {
                if let Err(restore) = self.restore_path(&report) {
                    warn!("playback path not restored: {restore}");
                }
                Err(error)
            }
        }
    }

    /// Puts back what [`UacDevice::open_path`] wrote, as it found it. The
    /// hardware volume goes to its minimum first and back to the level found
    /// last, so that the DAC never plays louder than it was found.
    pub fn restore_path(&self, report: &PathReport) -> Result<()> {
        if let Some(range) = self.volume_control().and_then(|control| control.range) {
            for written in &report.driven {
                self.controls
                    .set_volume(written.entity, written.channel, range.min)?;
            }
        }
        for written in report.written.iter().rev().chain(&report.driven) {
            self.controls.set(
                written.entity,
                written.selector,
                written.channel,
                &written.found,
            )?;
        }
        info!("playback path restored as found");
        self.controls.summary("path restore");
        Ok(())
    }

    fn volume_or_unsupported(&self) -> Result<VolumeControl> {
        self.volume_control()
            .ok_or_else(|| Error::Unsupported("no hardware volume".into()))
    }

    /// Current volume in dB, of the first controlled channel.
    pub fn volume_db(&self) -> Result<f64> {
        let volume = self.volume_or_unsupported()?;
        let channel = *volume
            .channels
            .first()
            .ok_or_else(|| Error::Unsupported("no volume control".into()))?;
        let value = if volume.readable {
            let value = self.controls.volume(volume.unit, channel)?;
            self.known.volume(value);
            value
        } else {
            self.known
                .last_volume()
                .ok_or_else(|| Error::Unsupported("volume not written yet".into()))?
        };
        Ok(volume.db(value))
    }

    /// Sets the volume to the highest step of the device at or below `db`,
    /// within its range, and returns the level the device reads back. A
    /// volume without a valid range is unsupported.
    pub fn set_volume_db(&self, db: f64) -> Result<f64> {
        let volume = self.volume_or_unsupported()?;
        if !db.is_finite() {
            return Err(Error::Unsupported(format!("volume of {db} dB")));
        }
        let value = volume
            .raw(db)
            .ok_or_else(|| Error::Unsupported("volume range unknown".into()))?;
        for channel in &volume.channels {
            self.controls.set_volume(volume.unit, *channel, value)?;
        }
        if !volume.readable {
            self.known.volume(value);
        }
        self.volume_db()
    }

    /// Current mute: muted when every mute channel is.
    pub fn mute(&self) -> Result<bool> {
        let volume = self.volume_or_unsupported()?;
        if volume.mute_channels.is_empty() {
            return Err(Error::Unsupported("no mute control".into()));
        }
        let mut muted = true;
        for channel in &volume.mute_channels {
            muted &= self.controls.mute(volume.unit, *channel)?;
        }
        self.known.mute(muted);
        Ok(muted)
    }

    /// Mutes or unmutes, and returns the state the device reads back.
    pub fn set_mute(&self, mute: bool) -> Result<bool> {
        let volume = self.volume_or_unsupported()?;
        for channel in &volume.mute_channels {
            self.controls.set_mute(volume.unit, *channel, mute)?;
        }
        let read = self.mute()?;
        info!("mute set to {mute}, read back {read}");
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usbfs::fake::{FakeDac, Written};

    /// The volumes of the feature unit of the DAC: the master channel, which is the hardware
    /// volume, and the left and right ones.
    const MASTER: (u8, u8, u8) = (3, 2, 0);
    const LEFT: (u8, u8, u8) = (3, 2, 1);
    const RIGHT: (u8, u8, u8) = (3, 2, 2);

    /// The volumes `dac` was asked to take, in order, in 1/256 dB.
    fn volumes(dac: &FakeDac) -> Vec<((u8, u8, u8), i16)> {
        let volume = |Written { control, value }: &Written| {
            (control.1 == 2).then(|| (*control, i16::from_le_bytes([value[0], value[1]])))
        };
        dac.state().writes.iter().filter_map(volume).collect()
    }

    #[test]
    fn the_other_volumes_rise_with_the_hardware_volume_at_its_minimum() {
        let dac = FakeDac::e1da();
        for channel in [LEFT, RIGHT] {
            dac.state().hold(channel, &(-20i16 * 256).to_le_bytes());
        }
        let report = dac.open().open_path(Some(-60.0), None, false).unwrap();
        assert_eq!(report.volume_db, Some(-60.0));
        assert_eq!(report.active, Vec::<String>::new());
        assert_eq!(
            volumes(&dac),
            [
                (MASTER, -127 * 256),
                (LEFT, 0),
                (RIGHT, 0),
                (MASTER, -60 * 256)
            ]
        );
    }

    #[test]
    fn restoring_the_path_ends_with_the_hardware_volume() {
        let dac = FakeDac::e1da();
        dac.state().hold(MASTER, &(-50i16 * 256).to_le_bytes());
        dac.state().hold(LEFT, &(-20i16 * 256).to_le_bytes());
        let device = dac.open();
        let report = device.open_path(Some(-60.0), None, false).unwrap();
        dac.state().writes.clear();
        device.restore_path(&report).unwrap();
        assert_eq!(
            volumes(&dac),
            [(MASTER, -127 * 256), (LEFT, -20 * 256), (MASTER, -50 * 256)]
        );
    }

    #[test]
    fn a_volume_above_0_db_goes_to_its_lowest_level() {
        let dac = FakeDac::e1da();
        dac.state().volume_range(LEFT, 3 * 256, 12 * 256, 256);
        dac.state().hold(LEFT, &(6i16 * 256).to_le_bytes());
        dac.open().open_path(Some(-60.0), None, false).unwrap();
        assert_eq!(dac.state().held(LEFT), (3i16 * 256).to_le_bytes());
    }

    #[test]
    fn nothing_rises_unless_the_hardware_volume_is_at_its_minimum() {
        let dac = FakeDac::e1da();
        dac.state().stuck = Some(MASTER);
        dac.state().hold(LEFT, &(-20i16 * 256).to_le_bytes());
        let report = dac.open().open_path(Some(-60.0), None, false).unwrap();
        assert_eq!(dac.state().held(LEFT), (-20i16 * 256).to_le_bytes());
        assert_eq!(report.active.len(), 1, "{:?}", report.active);
    }

    #[test]
    fn without_a_hardware_volume_the_others_rise_only_over_attenuated_samples() {
        for (samples_attenuated, left) in [(false, -20i16 * 256), (true, 0)] {
            let dac = FakeDac::e1da();
            dac.state().hold(LEFT, &(-20i16 * 256).to_le_bytes());
            dac.open()
                .open_path(None, None, samples_attenuated)
                .unwrap();
            assert_eq!(dac.state().held(LEFT), left.to_le_bytes());
        }
    }

    #[test]
    fn a_path_that_fails_goes_back_to_the_volume_found() {
        let dac = FakeDac::e1da();
        dac.state().hold(MASTER, &(-50i16 * 256).to_le_bytes());
        dac.state().unreadable_once_written = Some(MASTER);
        assert!(dac.open().open_path(Some(-60.0), None, false).is_err());
        assert_eq!(dac.state().held(MASTER), (-50i16 * 256).to_le_bytes());
    }

    /// A volume in 1/256 dB over `min..=max` in steps of `res`.
    fn db_volume(min: i16, max: i16, res: i16) -> VolumeControl {
        VolumeControl {
            terminal: 1,
            unit: 2,
            channels: vec![0],
            range: Some(Subrange { min, max, res }),
            scale: VolumeScale::Db,
            readable: true,
            minimum_mutes: false,
            mute_channels: vec![],
        }
    }

    #[test]
    fn a_level_on_a_step_lands_on_that_step() {
        for volume in [
            db_volume(-32767, 0, 128),
            db_volume(-25600, 0, 96),
            db_volume(-12800, 1536, 3),
            db_volume(-24397, 0, 128),
        ] {
            let range = volume.range.unwrap();
            let (min_db, step_db) = (volume.min_db().unwrap(), volume.step_db().unwrap());
            let steps = (i32::from(range.max) - i32::from(range.min)) / i32::from(range.res);
            assert_eq!(volume.raw(12.0), Some(range.max));
            for step in 0..=steps {
                // The level of a step as an application computes it from the range it reads.
                let db = min_db + f64::from(step) * step_db;
                assert_eq!(
                    volume.raw(db).map(i32::from),
                    Some(i32::from(range.min) + step * i32::from(range.res)),
                    "{db} dB of {range:?}"
                );
            }
        }
    }
}
