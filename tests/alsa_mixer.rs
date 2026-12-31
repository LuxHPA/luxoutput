// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Builds and runs the volume test of the ALSA shim, a C program in `alsa_mixer.c`.
#![cfg(target_os = "linux")]
mod support;

#[test]
fn alsa_volume_takes_the_step_asked_for() {
    support::run_c_program("alsa_mixer", &["-lasound"], &[]);
}
