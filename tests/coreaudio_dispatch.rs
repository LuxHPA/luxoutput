// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Builds and runs the lifetime tests of the callback registry of the CoreAudio shim, a C
//! program in `coreaudio_dispatch.c`.
#![cfg(target_os = "macos")]
mod support;

#[test]
fn coreaudio_registry_lifetime() {
    support::run_c_program(
        "coreaudio_dispatch",
        &[
            "-framework",
            "AudioToolbox",
            "-framework",
            "CoreAudio",
            "-framework",
            "CoreFoundation",
        ],
        &[],
    );
}
