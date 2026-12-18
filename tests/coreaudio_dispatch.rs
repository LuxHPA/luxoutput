// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Builds and runs the lifetime tests of the callback registry of the CoreAudio shim, a C
//! program in `coreaudio_dispatch.c`.
#![cfg(target_os = "macos")]
use std::{path::PathBuf, process::Command};

#[test]
fn coreaudio_registry_lifetime() {
    let program = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("coreaudio_dispatch");
    let status = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/coreaudio_dispatch.c"
        ))
        .args(["-framework", "AudioToolbox", "-framework", "CoreAudio"])
        .args(["-framework", "CoreFoundation", "-o"])
        .arg(&program)
        .status()
        .expect("run cc");
    assert!(status.success(), "coreaudio_dispatch.c does not build");
    let status = Command::new(&program)
        .status()
        .expect("run coreaudio_dispatch");
    assert!(status.success(), "coreaudio_dispatch failed");
}
