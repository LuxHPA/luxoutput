// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! PCM sample formats a driver can be fed with.

/// A PCM sample format of a driver stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampleFormat {
    I16,
    I24Packed,
    I32,
    F32,
}

impl SampleFormat {
    pub(crate) fn bytes(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24Packed => 3,
            Self::I32 | Self::F32 => 4,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::I16 => "16-bit integer",
            Self::I24Packed => "24-bit integer, packed",
            Self::I32 => "32-bit integer",
            Self::F32 => "32-bit float",
        }
    }

    /// Whether every sample of `bits` bits is carried exactly.
    #[cfg(target_os = "android")]
    pub(crate) fn carries(self, bits: u32) -> bool {
        match self {
            Self::I16 => bits <= 16,
            Self::I24Packed | Self::F32 => bits <= 24,
            Self::I32 => bits <= 32,
        }
    }

    /// Bits of a sample of the format.
    #[cfg(target_os = "android")]
    pub(crate) fn bits(self) -> u32 {
        match self {
            Self::I16 => 16,
            Self::I24Packed => 24,
            Self::I32 | Self::F32 => 32,
        }
    }
}
