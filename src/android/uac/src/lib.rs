// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A user-space USB Audio Class 1.0 and 2.0 driver for bit-perfect
//! playback, over the usbfs interface of the Linux kernel.
//!
//! The driver takes a file descriptor of an open usbfs device: on Android
//! the one `UsbDeviceConnection.getFileDescriptor()` returns once the app
//! holds the USB permission, on Linux one opened from `/dev/bus/usb`. It
//! claims the audio interfaces, detaching the kernel driver where needed,
//! and drives the DAC itself:
//!
//! - it parses the descriptors and asks the clocks which rates they run at,
//!   and derives the formats the device plays: PCM, DoP and native DSD
//!   ([`Capabilities`]);
//! - it sets the clock to the rate of the stream and reads it back, and
//!   refuses to play when the device reads back another rate or reports
//!   the clock invalid;
//! - it streams isochronous URBs whose packet sizes follow the rate the DAC
//!   reports through its feedback endpoint, or through an implicit feedback
//!   capture stream ([`Stream`]);
//! - it drives the hardware volume and mute of the Feature Unit on the
//!   playback path and brings the other units of the path to neutral, and
//!   while it streams reports the changes the device makes to the volume,
//!   and ends the stream when its clock fails, as the AudioControl
//!   interface notifies on its interrupt endpoint.
//!
//! The [`Source`] fills each URB in the wire format of the stream, which
//! `luxoutput-pack` produces, and the driver sends its samples as they are.
//!
//! The crate logs through `log`: the descriptors, the derived capabilities,
//! every control request at debug level, the confirmation of each stream
//! and its statistics.

mod audio;
mod caps;
mod control;
mod descriptor;
mod device;
mod error;
mod feedback;
mod notify;
mod quirks;
mod stream;
mod usbfs;

pub use audio::{
    Access, AudioFunction, ChannelControls, Entity, FeatureControl, FeedbackEndpoint,
    InterruptEndpoint, LockDelay, ProcessingKind, StreamingAlt, UacVersion,
};
pub use caps::{Capabilities, Format, StreamFormat, dsd_multiple};
pub use control::{Subrange, parse_rate_ranges};
pub use descriptor::{
    Configuration, Descriptors, DeviceDescriptor, Endpoint, Interface, SyncType, UsageType,
};
pub use device::{BusSpeed, PathReport, UacDevice, VolumeControl};
pub use error::{Error, Result};
pub use notify::{VolumeChange, VolumeListener};
pub use quirks::{Quirks, VolumeScale};
pub use stream::{
    Buffer, Confirmation, FeedbackMode, Fill, Packets, Report, Runner, Source, Stream,
    StreamConfig, ThreadRunner,
};
pub use usbfs::Speed;
