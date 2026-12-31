// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the library opens and reports: the sample representations of the ring, the
//! capabilities a device query finds, the gains and levels of hardware volume, and the
//! silence of each representation.

use std::ops::Range;

/// PCM storage of one sample of one channel; conversion applies no dither.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PcmFormat {
    /// 16 bits, little-endian.
    S16Le,
    /// 16 bits, big-endian.
    S16Be,
    /// 24 bits in three bytes, little-endian.
    S24PackedLe,
    /// 24 bits in three bytes, big-endian.
    S24PackedBe,
    /// 24 bits right-aligned and sign-extended in four bytes, little-endian.
    S24In32Le,
    /// 32 bits, little-endian.
    S32Le,
    /// 32 bits, big-endian.
    S32Be,
    /// 32-bit float in [-1, 1), carrying 24 bits exactly.
    F32Le,
}
impl PcmFormat {
    /// The format of `lux_pcm_format` code `code`.
    pub fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::S16Le,
            2 => Self::S16Be,
            3 => Self::S24PackedLe,
            4 => Self::S24PackedBe,
            5 => Self::S24In32Le,
            6 => Self::S32Le,
            7 => Self::S32Be,
            8 => Self::F32Le,
            _ => return None,
        })
    }
    /// The `lux_pcm_format` code.
    pub fn code(self) -> u32 {
        match self {
            Self::S16Le => 1,
            Self::S16Be => 2,
            Self::S24PackedLe => 3,
            Self::S24PackedBe => 4,
            Self::S24In32Le => 5,
            Self::S32Le => 6,
            Self::S32Be => 7,
            Self::F32Le => 8,
        }
    }
    /// Bytes of one sample of one channel, padding included.
    pub const fn sample_bytes(self) -> u32 {
        match self {
            Self::S16Le | Self::S16Be => 2,
            Self::S24PackedLe | Self::S24PackedBe => 3,
            Self::S24In32Le | Self::S32Le | Self::S32Be | Self::F32Le => 4,
        }
    }
    /// The bits that carry the signal and the bits of the container; a float sample
    /// carries the 24 bits of its mantissa.
    pub const fn bits(self) -> (u16, u16) {
        match self {
            Self::S16Le | Self::S16Be => (16, 16),
            Self::S24PackedLe | Self::S24PackedBe => (24, 24),
            Self::S24In32Le | Self::F32Le => (24, 32),
            Self::S32Le | Self::S32Be => (32, 32),
        }
    }
}

/// How DSD reaches the device: native frames of 8, 16 or 32 bits per channel, or DoP, 16
/// bits per channel inside a PCM carrier frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BitstreamMode {
    Native8,
    Native16,
    Native32,
    Dop,
}
impl BitstreamMode {
    /// DSD bits per channel carried by one device frame.
    pub const fn quantum(self) -> u32 {
        match self {
            Self::Native8 => 8,
            Self::Native16 | Self::Dop => 16,
            Self::Native32 => 32,
        }
    }
}

/// Per-channel storage of a DSD stream. Each variant fixes both the bitstream mode and
/// the container.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DsdFormat {
    /// Native8, one byte, first chronological bit in the most significant position.
    U8,
    /// Native8, first chronological bit in the least significant position.
    U8Lsb,
    /// Native16 as a little-endian 16-bit word, earliest byte most significant.
    U16Le,
    /// Native16 as a big-endian 16-bit word, earliest byte first.
    U16Be,
    /// Native32 as a little-endian 32-bit word, earliest byte most significant.
    U32Le,
    /// Native32 as a big-endian 32-bit word, earliest byte first.
    U32Be,
    /// Native32 bytes in chronological order, first bit of each byte in the least
    /// significant position (ASIO DSDInt8LSB1).
    U32BeLsb,
    /// Native8 payload in the high byte of a zero-padded 16-bit LE container.
    U8In16Le,
    /// Native8 payload in the high byte of a zero-padded 24-bit LE container.
    U8In24Le,
    /// Native8 payload in the high byte of a zero-padded 32-bit LE container.
    U8In32Le,
    /// Native16 payload in the high two bytes of a zero-padded 24-bit LE container.
    U16In24Le,
    /// Native16 payload in the high two bytes of a zero-padded 32-bit LE container.
    U16In32Le,
    /// DoP as packed 24-bit LE: the marker in the high byte, then the two DSD bytes.
    DopPacked24Le,
    /// DoP 24-bit word left-aligned in a 32-bit LE container, low byte zero.
    DopS32LeftLe,
    /// DoP 24-bit word right-aligned in a 32-bit LE container, sign-extended.
    Dop24In32Le,
    /// DoP as packed 24-bit BE: the marker first, then the two DSD bytes.
    DopPacked24Be,
    /// DoP 24-bit word left-aligned in a 32-bit BE container, low byte zero.
    DopS32LeftBe,
}
impl DsdFormat {
    /// The format of `lux_dsd_format` code `code`.
    pub fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::U8,
            2 => Self::U8Lsb,
            3 => Self::U16Le,
            4 => Self::U16Be,
            5 => Self::U32Le,
            6 => Self::U32Be,
            7 => Self::U32BeLsb,
            8 => Self::U8In16Le,
            9 => Self::U8In24Le,
            10 => Self::U8In32Le,
            11 => Self::U16In24Le,
            12 => Self::U16In32Le,
            13 => Self::DopPacked24Le,
            14 => Self::DopS32LeftLe,
            15 => Self::Dop24In32Le,
            16 => Self::DopPacked24Be,
            17 => Self::DopS32LeftBe,
            _ => return None,
        })
    }
    /// The `lux_dsd_format` code.
    pub fn code(self) -> u32 {
        match self {
            Self::U8 => 1,
            Self::U8Lsb => 2,
            Self::U16Le => 3,
            Self::U16Be => 4,
            Self::U32Le => 5,
            Self::U32Be => 6,
            Self::U32BeLsb => 7,
            Self::U8In16Le => 8,
            Self::U8In24Le => 9,
            Self::U8In32Le => 10,
            Self::U16In24Le => 11,
            Self::U16In32Le => 12,
            Self::DopPacked24Le => 13,
            Self::DopS32LeftLe => 14,
            Self::Dop24In32Le => 15,
            Self::DopPacked24Be => 16,
            Self::DopS32LeftBe => 17,
        }
    }
    /// Bitstream mode this storage carries.
    pub const fn mode(self) -> BitstreamMode {
        match self {
            Self::U8 | Self::U8Lsb | Self::U8In16Le | Self::U8In24Le | Self::U8In32Le => {
                BitstreamMode::Native8
            }
            Self::U16Le | Self::U16Be | Self::U16In24Le | Self::U16In32Le => {
                BitstreamMode::Native16
            }
            Self::U32Le | Self::U32Be | Self::U32BeLsb => BitstreamMode::Native32,
            Self::DopPacked24Le
            | Self::DopS32LeftLe
            | Self::Dop24In32Le
            | Self::DopPacked24Be
            | Self::DopS32LeftBe => BitstreamMode::Dop,
        }
    }
    /// Bytes per channel of one device frame, padding included.
    pub const fn sample_bytes(self) -> u32 {
        match self {
            Self::U8 | Self::U8Lsb => 1,
            Self::U16Le | Self::U16Be | Self::U8In16Le => 2,
            Self::DopPacked24Le | Self::DopPacked24Be | Self::U8In24Le | Self::U16In24Le => 3,
            Self::U32Le
            | Self::U32Be
            | Self::U32BeLsb
            | Self::U8In32Le
            | Self::U16In32Le
            | Self::DopS32LeftLe
            | Self::DopS32LeftBe
            | Self::Dop24In32Le => 4,
        }
    }
    /// The word of one channel for DSD `payload` bytes in chronological order and DoP
    /// `marker`, laid out for this storage.
    pub fn word(self, payload: [u8; 4], marker: u8) -> [u8; 4] {
        let [b0, b1, b2, b3] = payload;
        match self {
            Self::U8 => [b0, 0, 0, 0],
            Self::U8Lsb => [b0.reverse_bits(), 0, 0, 0],
            Self::U16Le => [b1, b0, 0, 0],
            Self::U16Be => [b0, b1, 0, 0],
            Self::U32Le => [b3, b2, b1, b0],
            Self::U32Be => [b0, b1, b2, b3],
            Self::U32BeLsb => [
                b0.reverse_bits(),
                b1.reverse_bits(),
                b2.reverse_bits(),
                b3.reverse_bits(),
            ],
            Self::U8In16Le => [0, b0, 0, 0],
            Self::U8In24Le => [0, 0, b0, 0],
            Self::U8In32Le => [0, 0, 0, b0],
            Self::U16In24Le => [0, b1, b0, 0],
            Self::U16In32Le => [0, 0, b1, b0],
            Self::DopPacked24Le => [b1, b0, marker, 0],
            Self::DopS32LeftLe => [0, b1, b0, marker],
            Self::Dop24In32Le => [b1, b0, marker, if marker == 0xfa { 0xff } else { 0 }],
            Self::DopPacked24Be => [marker, b0, b1, 0],
            Self::DopS32LeftBe => [marker, b0, b1, 0],
        }
    }
    /// Offset of the DoP marker byte inside one channel word, for a DoP storage.
    pub const fn marker_offset(self) -> Option<usize> {
        match self {
            Self::DopPacked24Le | Self::Dop24In32Le => Some(2),
            Self::DopS32LeftLe => Some(3),
            Self::DopPacked24Be | Self::DopS32LeftBe => Some(0),
            _ => None,
        }
    }
}

/// The two DoP markers, which alternate frame by frame.
pub const DOP_MARKERS: [u8; 2] = [0x05, 0xfa];
/// The DSD silence pattern.
pub const DSD_SILENCE: u8 = 0x69;

/// How the frames of the ring are stored: PCM, or DSD as DoP or native.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Representation {
    Pcm(PcmFormat),
    Dsd(DsdFormat),
}
impl Representation {
    /// Bytes of one sample of one channel, padding included.
    pub const fn sample_bytes(self) -> u32 {
        match self {
            Self::Pcm(f) => f.sample_bytes(),
            Self::Dsd(f) => f.sample_bytes(),
        }
    }
    /// Bytes of one stereo frame.
    pub const fn frame_bytes(self) -> u32 {
        self.sample_bytes() * 2
    }
    /// Writes `frames` stereo frames of silence into `bytes`: zeros for PCM, 0x69 for
    /// native DSD, and DoP whose markers start at `marker`. Returns the marker that
    /// follows them.
    pub fn silence(self, bytes: &mut [u8], marker: u8) -> u8 {
        let width = self.sample_bytes() as usize;
        match self {
            Self::Pcm(_) => {
                bytes.fill(0);
                marker
            }
            Self::Dsd(format) => {
                let mut next = marker;
                for frame in bytes.chunks_exact_mut(width * 2) {
                    let word = format.word([DSD_SILENCE; 4], next);
                    frame[..width].copy_from_slice(&word[..width]);
                    frame[width..].copy_from_slice(&word[..width]);
                    next = if next == DOP_MARKERS[0] {
                        DOP_MARKERS[1]
                    } else {
                        DOP_MARKERS[0]
                    };
                }
                next
            }
        }
    }
}

/// Device access: through the system mixer, or held by the player alone.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Access {
    #[default]
    Shared,
    Exclusive,
}

/// Native DSD words a device query reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DsdWord {
    U8,
    U16Le,
    U16Be,
    U32Le,
    U32Be,
}
impl DsdWord {
    /// The `lux_dsd_word` code.
    pub fn code(self) -> u32 {
        match self {
            Self::U8 => 1,
            Self::U16Le => 2,
            Self::U16Be => 3,
            Self::U32Le => 4,
            Self::U32Be => 5,
        }
    }
}

/// The lowest and highest rate a device declares.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RateRange {
    pub min_hz: u32,
    pub max_hz: u32,
}
/// A stereo PCM sample the device takes, and at which rates, for `access` or any when
/// `None`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PcmSupport {
    pub sample: PcmFormat,
    pub access: Option<Access>,
    /// Standard rates, ascending.
    pub rates_hz: Vec<u32>,
    pub range: Option<RateRange>,
}
/// A stereo native DSD word the device takes, and at which bit rates per channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeDsdSupport {
    pub word: DsdWord,
    pub access: Option<Access>,
    pub bit_rates_hz: Vec<u32>,
}
/// DSD over PCM the device can carry: it takes `carrier` at a sixteenth of each bit rate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DopSupport {
    pub carrier: PcmFormat,
    pub access: Option<Access>,
    pub bit_rates_hz: Vec<u32>,
}
/// What the device itself takes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Capabilities {
    pub pcm: Vec<PcmSupport>,
    pub native_dsd: Vec<NativeDsdSupport>,
    pub dop: Vec<DopSupport>,
}
/// What a device reports about itself, read without keeping it open.
#[derive(Clone, Debug)]
pub struct DeviceQuery {
    /// The device the backend resolved, when the configured one names the default.
    pub id: Option<String>,
    /// The name the system shows for the device.
    pub name: Option<String>,
    pub capabilities: Capabilities,
    /// Whether the device has the hardware volume control that `-g hardware` with this
    /// configuration drives.
    pub hardware_volume: bool,
    /// The lowest level of that control in dB, for an Android USB DAC that declares it.
    pub hardware_volume_min_db: Option<f64>,
    /// The highest level of that control in dB, for an Android USB DAC that declares it.
    pub hardware_volume_max_db: Option<f64>,
}

/// Signed 16.16 fixed-point gain; zero mutes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FixedGain(i32);
impl FixedGain {
    /// Gain 1.0, 0 dB.
    pub const UNITY: Self = Self(0x10000);
    /// Zero gain.
    pub const ZERO: Self = Self(0);
    /// Gain from its signed 16.16 value, where `0x10000` is unity.
    pub const fn from_raw(raw: i32) -> Self {
        Self(raw)
    }
    /// Signed 16.16 value.
    pub const fn raw(self) -> i32 {
        self.0
    }
    /// The gain in decibels: negative infinity at zero.
    pub fn decibels(self) -> f64 {
        20.0 * (f64::from(self.0) / f64::from(Self::UNITY.0)).log10()
    }
    /// The levels in decibels this gain stands for: a player rounds a level down to the gain, so
    /// they run from the decibels of this gain to those of the next one.
    pub fn levels(self) -> Range<f64> {
        // Room for the levels a system reports as 32-bit floats.
        const ROUNDING: f64 = 1e-5;
        let raw = self.0.max(0);
        Self(raw).decibels() - ROUNDING..Self(raw.saturating_add(1)).decibels() + ROUNDING
    }
}

/// The level a hardware control holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareLevel {
    /// A control with a decibel scale, per channel in hundredths of a dB; `None` is minus
    /// infinity.
    Decibels {
        left: Option<i32>,
        right: Option<i32>,
        muted: bool,
    },
    /// A control without a decibel scale: its raw steps within its range.
    Steps {
        left: i32,
        right: i32,
        minimum: i32,
        maximum: i32,
        muted: bool,
    },
}
impl HardwareLevel {
    /// A decibel level per channel, rounded to hundredths of a dB.
    #[cfg(any(
        target_os = "macos",
        windows,
        target_os = "android",
        all(test, target_os = "linux")
    ))]
    pub(crate) fn decibels(left: f64, right: f64, muted: bool) -> Self {
        let centi = |db: f64| db.is_finite().then(|| (db * 100.0).round() as i32);
        Self::Decibels {
            left: centi(left),
            right: centi(right),
            muted,
        }
    }
}

/// What a hardware volume write left on the control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeWrite {
    /// The level the control holds, when it reads back.
    pub level: Option<HardwareLevel>,
    /// The device rejected the write: the control stays at a level of its own.
    pub refused: bool,
}

/// Why a hardware volume write was refused or failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeError {
    /// The device offers no hardware volume.
    Unavailable,
    /// The gain is negative.
    Negative,
    /// The control reports an unusable range.
    Range,
    /// The device call failed.
    Native,
    /// The level read back is outside the control's range.
    Readback,
}

/// A level a hardware control took outside the player: the gains the player adopts for it,
/// never above it, the level itself, and the range of the control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Followed {
    pub left: FixedGain,
    pub right: FixedGain,
    pub level: HardwareLevel,
    /// The bottom of the control's range in hundredths of a dB, at least -9600: the lowest
    /// level a 16.16 gain tells apart from mute. A player maps its neutral volume 0 here.
    pub minimum_centi_db: i32,
    /// The top of the control's range in hundredths of a dB, at most 0. A player maps its
    /// neutral volume 100 here.
    pub maximum_centi_db: i32,
}

#[cfg(test)]
mod tests {
    use super::{DOP_MARKERS, DsdFormat, PcmFormat, Representation};

    #[test]
    fn codes_round_trip() {
        for code in 1..=8 {
            assert_eq!(PcmFormat::from_code(code).map(PcmFormat::code), Some(code));
        }
        for code in 1..=17 {
            assert_eq!(DsdFormat::from_code(code).map(DsdFormat::code), Some(code));
        }
        assert!(PcmFormat::from_code(0).is_none() && DsdFormat::from_code(18).is_none());
    }

    #[test]
    fn dop_silence_continues_the_marker_alternation() {
        let representation = Representation::Dsd(DsdFormat::DopS32LeftLe);
        let mut bytes = [0u8; 24];
        let next = representation.silence(&mut bytes, DOP_MARKERS[1]);
        assert_eq!(next, DOP_MARKERS[0]);
        assert_eq!(&bytes[..8], &[0, 0x69, 0x69, 0xfa, 0, 0x69, 0x69, 0xfa]);
        assert_eq!(&bytes[8..16], &[0, 0x69, 0x69, 0x05, 0, 0x69, 0x69, 0x05]);
        let mut native = [0u8; 4];
        Representation::Dsd(DsdFormat::U16Le).silence(&mut native, DOP_MARKERS[0]);
        assert_eq!(native, [0x69; 4]);
        let mut pcm = [1u8; 8];
        Representation::Pcm(PcmFormat::S32Le).silence(&mut pcm, DOP_MARKERS[0]);
        assert_eq!(pcm, [0; 8]);
    }
}
