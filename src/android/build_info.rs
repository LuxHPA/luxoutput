//! Identity of the compiled library.

/// Version of the library, from the crate manifest.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Describes the build: version, target architecture and OS, build profile.
pub fn describe() -> String {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    format!(
        "luxoutput {VERSION} ({}-{}, {profile})",
        std::env::consts::ARCH,
        std::env::consts::OS
    )
}
