// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the tests of the C shims share.
use std::{path::PathBuf, process::Command};

/// Builds the C program `tests/<name>.c`, which includes the source of a shim, linked with
/// `libraries`, and runs it.
pub fn run_c_program(name: &str, libraries: &[&str]) {
    let program = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let status = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror"])
        .arg(format!("{}/tests/{name}.c", env!("CARGO_MANIFEST_DIR")))
        .args(libraries)
        .arg("-o")
        .arg(&program)
        .status()
        .expect("run cc");
    assert!(status.success(), "{name}.c does not build");
    let status = Command::new(&program).status().expect("run the program");
    assert!(status.success(), "{name} failed");
}
