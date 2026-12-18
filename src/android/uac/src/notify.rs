// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The notifications of the AudioControl interface: the status words of USB
//! Audio 1.0 and the interrupt data messages of USB Audio 2.0 that the audio
//! function sends on its interrupt endpoint when one of its controls
//! changes, and the thread that reads back what they concern: the hardware
//! volume, whose changes it reports.
//!
//! The streaming thread reaps the interrupt URB with the isochronous ones,
//! decodes it and raises what to read; the notifier thread issues the
//! control requests, which block.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::thread::{JoinHandle, Thread};

use log::{debug, warn};

use crate::audio::UacVersion;
use crate::control::{Controls, FU_MUTE, FU_VOLUME};
use crate::device::VolumeControl;
use crate::error::{Error, Result};

/// Size of a USB Audio 1.0 status word.
const UAC1_STATUS_BYTES: usize = 2;
/// Size of a USB Audio 2.0 interrupt data message.
const UAC2_MESSAGE_BYTES: usize = 6;

/// `bStatusType` of USB Audio 1.0: the memory of the originator changed.
const UAC1_MEMORY_CHANGED: u8 = 0x40;
/// `bStatusType` of USB Audio 1.0: the originator, an entity of the
/// AudioControl interface, an AudioStreaming interface or an AudioStreaming
/// endpoint.
const UAC1_ORIGINATOR: u8 = 0x0F;
const UAC1_ORIGINATOR_CONTROL: u8 = 0x00;

/// `bInfo` of USB Audio 2.0: a vendor-specific message.
const UAC2_VENDOR: u8 = 0x01;
/// `bInfo` of USB Audio 2.0: the message comes from an endpoint.
const UAC2_ENDPOINT: u8 = 0x02;
/// `bAttribute` of USB Audio 2.0: the current setting changed.
const UAC2_CUR: u8 = 0x01;

/// Read the volume and the mute back: a device may change both with one
/// key and report one of them.
const READ: u8 = 0x01;
/// Answer a USB Audio 1.0 status interrupt of an entity with a Get Status
/// request.
const GET_STATUS: u8 = 0x02;

/// A message of the interrupt endpoint of the AudioControl interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    /// A USB Audio 1.0 status word.
    Status { status_type: u8, originator: u8 },
    /// A USB Audio 2.0 interrupt data message: `wValue` carries the control
    /// selector and the channel, `wIndex` the entity and the interface.
    Data {
        info: u8,
        attribute: u8,
        value: u16,
        index: u16,
    },
}

impl Message {
    /// The messages of one transfer, which may carry several.
    pub(crate) fn parse(version: UacVersion, bytes: &[u8]) -> impl Iterator<Item = Message> + '_ {
        let size = match version {
            UacVersion::V1 => UAC1_STATUS_BYTES,
            UacVersion::V2 => UAC2_MESSAGE_BYTES,
        };
        bytes.chunks_exact(size).map(move |chunk| match version {
            UacVersion::V1 => Message::Status {
                status_type: chunk[0],
                originator: chunk[1],
            },
            UacVersion::V2 => Message::Data {
                info: chunk[0],
                attribute: chunk[1],
                value: u16::from_le_bytes([chunk[2], chunk[3]]),
                index: u16::from_le_bytes([chunk[4], chunk[5]]),
            },
        })
    }

    /// What the message asks to read back, as Linux takes it
    /// (`snd_usb_mixer_interrupt`): of the Feature Unit of the hardware
    /// volume, `unit`.
    ///
    /// A status word of USB Audio 1.0 names the originator only: the
    /// Feature Unit calls for a Get Status request, which clears its
    /// interrupt pending bit, then for the controls. A change of memory,
    /// whose layout belongs to the vendor, and the other originators call
    /// for nothing. A message of USB Audio 2.0 names the control: a change
    /// of the current volume or mute of the unit calls for the controls.
    /// Vendor-specific messages and those of an endpoint call for nothing.
    fn reads(self, unit: Option<u8>) -> u8 {
        match self {
            Message::Status {
                status_type,
                originator,
            } => {
                let control = status_type & UAC1_ORIGINATOR == UAC1_ORIGINATOR_CONTROL
                    && status_type & UAC1_MEMORY_CHANGED == 0;
                if control && Some(originator) == unit {
                    GET_STATUS | READ
                } else {
                    0
                }
            }
            Message::Data {
                info,
                attribute,
                value,
                index,
            } => {
                let control = info & (UAC2_VENDOR | UAC2_ENDPOINT) == 0;
                let selector = (value >> 8) as u8;
                if control
                    && Some((index >> 8) as u8) == unit
                    && attribute == UAC2_CUR
                    && matches!(selector, FU_VOLUME | FU_MUTE)
                {
                    READ
                } else {
                    0
                }
            }
        }
    }
}

/// The hardware volume as the device last reported it, shared by the
/// requests of the device and the notifier: a notification of a value the
/// host set itself is not a change.
#[derive(Debug)]
pub(crate) struct Known {
    /// Volume, raw, `UNKNOWN_VOLUME` until read.
    volume: AtomicI32,
    /// 0 or 1, `UNKNOWN_MUTE` until read.
    mute: AtomicU8,
}

const UNKNOWN_VOLUME: i32 = i32::MIN;
const UNKNOWN_MUTE: u8 = u8::MAX;

impl Default for Known {
    fn default() -> Self {
        Known {
            volume: AtomicI32::new(UNKNOWN_VOLUME),
            mute: AtomicU8::new(UNKNOWN_MUTE),
        }
    }
}

impl Known {
    /// Records a volume read; returns whether it differs from the last.
    pub(crate) fn volume(&self, value: i16) -> bool {
        self.volume.swap(value.into(), Ordering::AcqRel) != i32::from(value)
    }

    /// The volume last recorded.
    pub(crate) fn last_volume(&self) -> Option<i16> {
        i16::try_from(self.volume.load(Ordering::Acquire)).ok()
    }

    /// Records a mute read; returns whether it differs from the last.
    pub(crate) fn mute(&self, muted: bool) -> bool {
        self.mute.swap(muted.into(), Ordering::AcqRel) != u8::from(muted)
    }
}

/// A change of the hardware volume the device reported on its own, and the
/// level it left.
#[derive(Clone, Debug, PartialEq)]
pub struct VolumeChange {
    /// The Feature Unit of the hardware volume.
    pub unit: u8,
    /// The volume read back, in dB, when the unit has one.
    pub db: Option<f64>,
    /// The mute read back, when the unit has one.
    pub muted: Option<bool>,
    /// The volume changed.
    pub volume_changed: bool,
    /// The mute changed.
    pub mute_changed: bool,
}

/// Hears the changes of the hardware volume, on the notifier thread.
pub type VolumeListener = Box<dyn FnMut(&VolumeChange) + Send>;

/// What the notifications of a stream concern.
pub(crate) struct Watch {
    pub controls: Controls,
    pub version: UacVersion,
    /// The hardware volume of the path.
    pub volume: Option<VolumeControl>,
}

/// What the streaming thread hands to the notifier thread.
#[derive(Debug, Default)]
struct Shared {
    reads: AtomicU8,
    done: AtomicBool,
}

/// The side of the notifier the streaming thread holds: it decodes the
/// messages and wakes the notifier without waiting for it.
pub(crate) struct Waker {
    watch: Arc<Watch>,
    shared: Arc<Shared>,
    thread: Thread,
}

impl Waker {
    /// Takes the bytes of a completed interrupt transfer; the messages that ask for nothing to
    /// read, which the end of the stream counts.
    pub(crate) fn take(&self, bytes: &[u8]) -> u64 {
        let mut reads = 0;
        let mut ignored = 0;
        let unit = self.watch.volume.as_ref().map(|volume| volume.unit);
        for message in Message::parse(self.watch.version, bytes) {
            match message.reads(unit) {
                0 => ignored += 1,
                wanted => reads |= wanted,
            }
        }
        if reads != 0 {
            self.shared.reads.fetch_or(reads, Ordering::AcqRel);
            self.thread.unpark();
        }
        ignored
    }
}

/// The thread that reads back what the device reports.
pub(crate) struct Notifier {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

impl Notifier {
    /// Starts the thread.
    pub(crate) fn spawn(
        watch: Watch,
        known: Arc<Known>,
        mut listener: Option<VolumeListener>,
    ) -> Result<(Notifier, Waker)> {
        let shared = Arc::new(Shared::default());
        let watch = Arc::new(watch);
        let thread = std::thread::Builder::new()
            .name("luxdroid-uac-notify".into())
            .spawn({
                let shared = shared.clone();
                let watch = watch.clone();
                move || {
                    while !shared.done.load(Ordering::Acquire) {
                        std::thread::park();
                        let reads = shared.reads.swap(0, Ordering::AcqRel);
                        if reads == 0 {
                            continue;
                        }
                        match answer(&watch, &known, reads) {
                            Ok(Some(change)) => {
                                debug!("unit {} changed: {change:?}", change.unit);
                                if let Some(listener) = &mut listener {
                                    listener(&change);
                                }
                            }
                            Ok(None) => debug!("notified, nothing changed"),
                            Err(Error::DeviceLost) => return,
                            Err(error) => warn!("notification not read back: {error}"),
                        }
                    }
                }
            })
            .map_err(|error| Error::io("spawn the notifier thread", error))?;
        let waker = Waker {
            watch,
            shared: shared.clone(),
            thread: thread.thread().clone(),
        };
        Ok((Notifier { shared, thread }, waker))
    }

    /// Ends the thread once the stream has ended.
    pub(crate) fn stop(self) {
        self.shared.done.store(true, Ordering::Release);
        self.thread.thread().unpark();
        if self.thread.join().is_err() {
            warn!("the notifier thread panicked");
        }
    }
}

/// Answers a notification and reads back what it concerns: the change of
/// the hardware volume, when there is one.
fn answer(watch: &Watch, known: &Known, reads: u8) -> Result<Option<VolumeChange>> {
    let controls = &watch.controls;
    let Some(volume) = &watch.volume else {
        return Ok(None);
    };
    let unit = volume.unit;
    if reads & GET_STATUS != 0 {
        match controls.status(unit) {
            Err(Error::DeviceLost) => return Err(Error::DeviceLost),
            Err(error) => debug!("unit {unit}: no status: {error}"),
            Ok(()) => {}
        }
    }
    if reads & READ == 0 {
        return Ok(None);
    }
    let value = match volume.channels.first().filter(|_| volume.readable) {
        Some(channel) => Some(controls.volume(unit, *channel)?),
        None => None,
    };
    let muted = if volume.mute_channels.is_empty() {
        None
    } else {
        let mut muted = true;
        for channel in &volume.mute_channels {
            muted &= controls.mute(unit, *channel)?;
        }
        Some(muted)
    };
    let volume_changed = value.is_some_and(|value| known.volume(value));
    let mute_changed = muted.is_some_and(|muted| known.mute(muted));
    Ok((volume_changed || mute_changed).then(|| VolumeChange {
        unit,
        db: value.map(|value| volume.db(value)),
        muted,
        volume_changed,
        mute_changed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(version: UacVersion, bytes: &[u8]) -> Message {
        let mut messages = Message::parse(version, bytes);
        let message = messages.next().unwrap();
        assert_eq!(messages.next(), None);
        message
    }

    /// Table 6-1 of USB Audio 2.0: bInfo, bAttribute, wValue (CS in the high
    /// byte, CN in the low byte) and wIndex (entity in the high byte,
    /// interface in the low byte), little endian.
    #[test]
    fn decodes_uac2_messages() {
        // CUR of FU_VOLUME_CONTROL, master channel, Feature Unit 10 of
        // interface 0.
        let volume = one(UacVersion::V2, &[0x00, 0x01, 0x00, 0x02, 0x00, 0x0A]);
        assert_eq!(
            volume,
            Message::Data {
                info: 0,
                attribute: 0x01,
                value: 0x0200,
                index: 0x0A00
            }
        );
        assert_eq!(volume.reads(Some(10)), READ);
        assert_eq!(volume.reads(Some(11)), 0);
        // CUR of FU_MUTE_CONTROL on channel 2.
        let mute = one(UacVersion::V2, &[0x00, 0x01, 0x02, 0x01, 0x00, 0x0A]);
        assert_eq!(mute.reads(Some(10)), READ);
        // The range of the volume, the bass control, a vendor-specific
        // message and one from endpoint 0x83.
        for bytes in [
            [0x00, 0x02, 0x00, 0x02, 0x00, 0x0A],
            [0x00, 0x01, 0x00, 0x03, 0x00, 0x0A],
            [0x01, 0x01, 0x00, 0x02, 0x00, 0x0A],
            [0x02, 0x01, 0x00, 0x02, 0x83, 0x00],
        ] {
            assert_eq!(
                one(UacVersion::V2, &bytes).reads(Some(10)),
                0,
                "{bytes:02x?}"
            );
        }
        // Two messages in one transfer, and a trailing partial one.
        let bytes = [
            0x00, 0x01, 0x00, 0x02, 0x00, 0x0A, 0x00, 0x01, 0x00, 0x01, 0x00, 0x0A, 0x00,
        ];
        let reads = Message::parse(UacVersion::V2, &bytes)
            .map(|message| message.reads(Some(10)))
            .collect::<Vec<_>>();
        assert_eq!(reads, [READ, READ]);
    }

    /// Table 3-1 of USB Audio 1.0: bStatusType (D7 interrupt pending, D6
    /// memory contents changed, D3..0 originator) and bOriginator.
    #[test]
    fn decodes_uac1_status_words() {
        let unit = one(UacVersion::V1, &[0x80, 0x0A]);
        assert_eq!(
            unit,
            Message::Status {
                status_type: 0x80,
                originator: 0x0A
            }
        );
        assert_eq!(unit.reads(Some(10)), GET_STATUS | READ);
        assert_eq!(unit.reads(Some(5)), 0);
        // A change of memory, an AudioStreaming interface and an
        // AudioStreaming endpoint as originators.
        for bytes in [[0xC0, 0x0A], [0x81, 0x0A], [0x82, 0x0A]] {
            assert_eq!(
                one(UacVersion::V1, &bytes).reads(Some(10)),
                0,
                "{bytes:02x?}"
            );
        }
        let reads = Message::parse(UacVersion::V1, &[0x80, 0x0A, 0x00, 0x03])
            .map(|message| message.reads(Some(3)))
            .collect::<Vec<_>>();
        assert_eq!(reads, [0, GET_STATUS | READ]);
    }

    #[test]
    fn a_value_the_host_set_is_no_change() {
        let known = Known::default();
        assert!(known.volume(-16384));
        assert!(!known.volume(-16384));
        assert!(known.volume(-15872));
        assert!(known.mute(true));
        assert!(!known.mute(true));
        assert!(known.mute(false));
    }
}
