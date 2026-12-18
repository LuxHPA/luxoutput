// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! luxoutput, the native audio output of LuxHPA: CoreAudio on macOS, ALSA on Linux, OSS on
//! FreeBSD, WASAPI and ASIO on Windows, the drivers of LuxDroid on Android, behind the C
//! interface of `include/luxoutput.h`.
//!
//! An open output owns its audio thread, which empties a ring the application fills: the
//! application keeps the timing, the packing and the software volume, the library adapts the
//! frames to the device, writes silence when the ring is empty and reports the position.
pub mod abi;
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
mod android;
pub mod events;
pub mod format;
pub mod output;
pub mod stream;
