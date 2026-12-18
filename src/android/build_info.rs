// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Identity of the compiled library.

/// Describes the build: git commit of the library, target architecture and OS, build profile.
pub fn describe() -> String {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    format!(
        "luxoutput {} ({}-{}, {profile})",
        env!("LUXOUTPUT_COMMIT"),
        std::env::consts::ARCH,
        std::env::consts::OS
    )
}
