// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Devices that need handling the USB Audio Class does not describe, many
//! of them as the Linux `snd-usb-audio` driver lists them (`quirks.c`,
//! `implicit.c`, `endpoint.c`, `clock.c` and `mixer.c` of `sound/usb`).
//!
//! [`RULES`] lists them by USB vendor id, then product id. A rule covers
//! every product of a vendor, every product but some, a range of products or
//! a single one, and can ask for the manufacturer string too. A device takes
//! the needs of every rule that covers it.
//!
//! The needs that name a `QUIRK_FLAG_*` derive from `quirk_flags_table` of
//! Linux. There the first entry that matches the device decides, so a product
//! entry before the entry of its vendor replaces the flags of the vendor;
//! here that product is left out of the vendor rule and has a rule of its
//! own.
//!
//! Each need is one behaviour the driver changes, and the methods of
//! [`Quirks`] read them.

use std::time::Duration;

use luxoutput_pack::DsdWord;

use crate::audio::{StreamingAlt, Uac1Rates, UacVersion};
use crate::control::Subrange;

type Needs = u128;

// Opening and enumeration.

/// An audio interface that is not a DAC: not offered as an output.
const NOT_A_DAC: Needs = 1 << 0;
/// The audio of a dock: not offered as an output while the dock is attached.
const DOCK_AUDIO: Needs = 1 << 1;
/// Fails to start when its manufacturer string cannot be read.
const NEEDS_MANUFACTURER: Needs = 1 << 2;
/// Opened once more when its probe fails.
const REOPEN_AFTER_FAILED_PROBE: Needs = 1 << 3;
/// Runs in its second configuration only: the M-Audio Fast Track Pro plays
/// 24-bit audio there, with big-endian samples on some alternate settings.
const SECOND_CONFIGURATION: Needs = 1 << 4;
/// Its streaming interfaces are left as found when it is opened
/// (`QUIRK_FLAG_SKIP_IFACE_SETUP`).
const ALTS_UNTOUCHED_AT_OPEN: Needs = 1 << 5;
/// The rates of each alternate setting are checked against its Valid
/// Alternate Settings control (`QUIRK_FLAG_VALIDATE_RATES`).
const CHECK_VALID_ALTS: Needs = 1 << 6;

// Alternate settings.

/// The alternate settings of interface 2 do not play.
const NO_INTERFACE_2: Needs = 1 << 7;
/// Alternate settings 7 and 8 of USB Audio 2.0 do not play.
const NO_ALTS_7_8: Needs = 1 << 8;
/// USB Audio 2.0 alternate settings of 16 bits in 3 bytes do not play.
const NO_16_BIT_ON_SUBSLOT_3: Needs = 1 << 9;
/// USB Audio 2.0 alternate settings of 16 bits do not play.
const NO_16_BIT: Needs = 1 << 10;
/// USB Audio 1.0 alternate settings of 3 bytes carry 24 bits.
const SUBSLOT_3_IS_24_BIT: Needs = 1 << 11;
/// The USB Audio 1.0 endpoints have a sampling frequency control they do
/// not declare.
const RATE_CONTROL: Needs = 1 << 12;
/// An interface goes to alternate setting 0 before another is selected.
const IDLE_BEFORE_ALT: Needs = 1 << 13;
/// The alternate setting is selected before the rate is set
/// (`QUIRK_FLAG_SET_IFACE_FIRST`).
const ALT_BEFORE_RATE: Needs = 1 << 14;
/// The alternate setting is selected right after the rate, when the rate
/// changes family, before the clock is checked.
const ALT_RIGHT_AFTER_RATE: Needs = 1 << 15;
/// The interfaces stay on their alternate setting when a stream ends
/// (`QUIRK_FLAG_IFACE_SKIP_CLOSE`).
const KEEP_ALT_AFTER_STREAM: Needs = 1 << 16;
/// The interfaces go idle when a stream ends, whatever the setting says.
const RELEASE_BANDWIDTH: Needs = 1 << 17;
/// The interfaces go idle when a stream ends only by [`RELEASE_BANDWIDTH`]
/// or the product name, whatever the setting says.
const RELEASE_BY_DEVICE: Needs = 1 << 18;

// Control requests.

/// 20 ms after every class-specific control request (`QUIRK_FLAG_CTL_MSG_DELAY`).
const CONTROL_PAUSE_20MS: Needs = 1 << 19;
/// 6 ms after every class-specific control request
/// (`QUIRK_FLAG_CTL_MSG_DELAY_5M`).
const CONTROL_PAUSE_6MS: Needs = 1 << 20;
/// 2 ms after every class-specific control request
/// (`QUIRK_FLAG_CTL_MSG_DELAY_1M`).
const CONTROL_PAUSE_2MS: Needs = 1 << 21;
/// 50 ms after every alternate setting selected (`QUIRK_FLAG_IFACE_DELAY`).
const ALT_PAUSE_50MS: Needs = 1 << 22;

// Clock and rates.

/// The rate is set and not read back (`QUIRK_FLAG_GET_SAMPLE_RATE`).
const NO_RATE_READBACK: Needs = 1 << 23;
/// A clock selector found on a valid input is not set again
/// (`QUIRK_FLAG_SKIP_CLOCK_SELECTOR`).
const KEEP_CLOCK_SELECTOR: Needs = 1 << 24;
/// With no valid clock source the rate is not set
/// (`QUIRK_FLAG_IGNORE_CLOCK_SOURCE`).
const RATE_WITHOUT_VALID_CLOCK: Needs = 1 << 25;
/// The rate of an alternate setting with a single rate is not set
/// (`QUIRK_FLAG_FIXED_RATE`).
const SINGLE_RATE_UNSET: Needs = 1 << 26;
/// The rate is written even when the clock already runs at it
/// (`QUIRK_FLAG_ALWAYS_SET_RATE`).
const REWRITE_RATE: Needs = 1 << 27;
/// A rate of the 44.1 kHz family is set as its partner of the 48 kHz family,
/// and the other way round (`QUIRK_FLAG_SWAP_RATES`).
const SWAPPED_RATE_FAMILIES: Needs = 1 << 28;
/// Without a clock selector, every terminal runs on the first clock source.
const FIRST_CLOCK_SOURCE: Needs = 1 << 29;
/// A clock selector is set to input 1.
const CLOCK_INPUT_1: Needs = 1 << 30;
/// A clock that reports itself invalid takes seconds to settle: older MOTU
/// interfaces.
const CLOCK_SLOW_TO_SETTLE: Needs = 1 << 31;
/// A clock that answers no RANGE request runs at 48 kHz: Line6 Helix and
/// Pod Go, Rode Rodecaster Pro.
const CLOCK_48K_ONLY: Needs = 1 << 32;
/// A clock that answers no RANGE request runs at the rates up to 384 kHz:
/// ddHiFi TC44C.
const CLOCK_UP_TO_384K: Needs = 1 << 33;
/// Playback alternate settings play 48 kHz only.
const PLAYS_48K_ONLY: Needs = 1 << 34;
/// Playback alternate settings play 44.1 kHz only.
const PLAYS_44K_ONLY: Needs = 1 << 35;
/// Playback alternate settings play 44.1 to 96 kHz.
const PLAYS_UP_TO_96K: Needs = 1 << 36;
/// Playback alternate settings play the rates they report up to 192 kHz.
const PLAYS_UP_TO_192K: Needs = 1 << 37;
/// A USB Audio 1.0 alternate setting 5 of 392 bytes that lists 48 kHz
/// plays 96 kHz: C-Media CM6501 and CM6206, Ozone Z90.
const UAC1_ALT_5_IS_96K: Needs = 1 << 38;
/// USB Audio 1.0 playback plays 48 kHz only: Jabra Evolve 65.
const UAC1_PLAYS_48K_ONLY: Needs = 1 << 39;
/// Each alternate setting plays one family of rates, by its number: Presonus
/// Studio 1824, 1810c and 1824c, by their manuals.
const RATES_BY_ALT: Needs = 1 << 40;
/// The rates an alternate setting plays follow its maximum rate, the
/// Focusrite extension of the format descriptor, and its Valid Alternate
/// Settings control.
const RATES_BY_MAX_RATE: Needs = 1 << 41;

// Bus speed.

/// Runs at full speed, whatever it is taken to run at.
const ALWAYS_FULL_SPEED: Needs = 1 << 42;
/// Runs at full speed when the kernel does not report it.
const FULL_SPEED: Needs = 1 << 43;
/// Runs at high speed when the kernel does not report it.
const HIGH_SPEED: Needs = 1 << 44;
/// Runs at high speed on USB 2.0 when the kernel does not report it.
const HIGH_SPEED_ON_USB_2: Needs = 1 << 45;
/// Runs at high speed when it has a single rate.
const HIGH_SPEED_ON_ONE_RATE: Needs = 1 << 46;

// Streaming and feedback.

/// Silence before the audio when the configuration asks for none.
const WARM_UP: Needs = 1 << 47;
/// Every OUT packet starts with its length (`QUIRK_FLAG_TX_LENGTH`).
const LENGTH_PREFIX: Needs = 1 << 48;
/// The `MaxPacketsOnly` attribute is not taken as set.
const IGNORE_MAX_PACKETS_ONLY: Needs = 1 << 49;
/// The `MaxPacketsOnly` attribute is taken as set.
const FORCE_MAX_PACKETS_ONLY: Needs = 1 << 50;
/// No implicit feedback: the nominal rate (`QUIRK_FLAG_SKIP_IMPLICIT_FB`).
const NO_IMPLICIT_FEEDBACK: Needs = 1 << 51;
/// The rate comes from the capture endpoint next to the playback one
/// (`QUIRK_FLAG_GENERIC_IMPLICIT_FB`).
const FEEDBACK_FROM_NEXT_CAPTURE: Needs = 1 << 52;
/// On USB Audio 1.0 the rate comes from the capture packets.
const UAC1_FEEDBACK_FROM_CAPTURE: Needs = 1 << 53;
/// A capture URB with no data still sends an OUT URB, at the nominal rate
/// (`QUIRK_FLAG_IFB_SILENCE_ON_EMPTY`).
const SILENCE_ON_EMPTY_CAPTURE: Needs = 1 << 54;
/// 4-byte feedback values jump by one frame per interval at times: Tenor
/// 8802 chips.
const FEEDBACK_WRAPS: Needs = 1 << 55;
/// Feedback values stick one frame above the nominal rate.
const FEEDBACK_STICKS: Needs = 1 << 56;
/// Feedback values are Q16.16 as they come.
const FEEDBACK_UNSHIFTED: Needs = 1 << 57;
/// The first feedback values are wrong: Playback Designs devices.
const SKIP_EARLY_FEEDBACK: Needs = 1 << 58;
/// The latency settles only when the first capture URBs are dropped: the
/// M-Audio Fast Track C400 and C600.
const SKIP_EARLY_CAPTURE: Needs = 1 << 59;

// DSD.

/// Raw data alternate settings carry native DSD in 32-bit big-endian words
/// (`QUIRK_FLAG_DSD_RAW`).
const DSD_ON_RAW_DATA: Needs = 1 << 60;
/// An ITF-USB DSD DAC: the last alternate setting carries native DSD, and a
/// vendor request switches between PCM and native DSD
/// (`QUIRK_FLAG_ITF_USB_DSD_DAC`).
const DSD_BY_VENDOR_REQUEST: Needs = 1 << 61;
/// Alternate settings 2 and 3 carry native DSD, earliest bit last: Playback
/// Designs devices, whose alternate setting 1 is DoP.
const DSD_ON_ALTS_2_3_REVERSED: Needs = 1 << 62;
/// Alternate setting 2 carries native DSD.
const DSD_ON_ALT_2: Needs = 1 << 63;
/// Alternate setting 3 carries native DSD.
const DSD_ON_ALT_3: Needs = 1 << 64;
/// Alternate setting 2 carries native DSD in words that depend on the
/// firmware release: Amanero Combo384.
const DSD_BY_FIRMWARE: Needs = 1 << 65;
/// Native DSD up to DSD128: a Hegel DAC.
const DSD_UP_TO_128: Needs = 1 << 66;
/// Native DSD up to DSD64: a Hegel DAC.
const DSD_UP_TO_64: Needs = 1 << 67;
/// DoP on 24-bit samples only.
const DOP_24_BIT: Needs = 1 << 68;

// Volume.

/// The Feature Units have no volume control the device takes.
const NO_VOLUME_CONTROLS: Needs = 1 << 69;
/// The volume cannot be read back.
const VOLUME_WRITE_ONLY: Needs = 1 << 70;
/// The lowest value of the volume control mutes
/// (`QUIRK_FLAG_MIXER_PLAYBACK_MIN_MUTE`).
const MIN_VOLUME_MUTES: Needs = 1 << 71;
/// The volume control is linear in amplitude
/// (`QUIRK_FLAG_MIXER_PLAYBACK_LINEAR_VOL`).
const LINEAR_VOLUME: Needs = 1 << 72;
/// Unit 7 maps its raw values to dB by segments: the AudioQuest DragonFly.
const SEGMENTED_VOLUME: Needs = 1 << 73;

/// The products a rule covers.
#[derive(Clone, Copy)]
enum Products {
    Every,
    Except(&'static [u16]),
    /// From the first to the second, both included.
    Span(u16, u16),
}

/// What a rule asks of the manufacturer string.
#[derive(Clone, Copy)]
enum Maker {
    Any,
    Is(&'static str),
    IsNot(&'static str),
    Lacks(&'static str),
}

struct Rule {
    vendor: u16,
    products: Products,
    maker: Maker,
    needs: Needs,
}

impl Rule {
    fn covers(&self, vendor: u16, product: u16, manufacturer: Option<&str>) -> bool {
        let product = match self.products {
            Products::Every => true,
            Products::Except(products) => !products.contains(&product),
            Products::Span(first, last) => (first..=last).contains(&product),
        };
        let maker = match self.maker {
            Maker::Any => true,
            Maker::Is(name) => manufacturer.unwrap_or_default() == name,
            Maker::IsNot(name) => manufacturer.unwrap_or_default() != name,
            Maker::Lacks(name) => !manufacturer.is_some_and(|text| text.contains(name)),
        };
        self.vendor == vendor && product && maker
    }
}

const fn rule(vendor: u16, products: Products, maker: Maker, needs: Needs) -> Rule {
    Rule {
        vendor,
        products,
        maker,
        needs,
    }
}

const fn every(vendor: u16, needs: Needs) -> Rule {
    rule(vendor, Products::Every, Maker::Any, needs)
}

const fn except(vendor: u16, products: &'static [u16], needs: Needs) -> Rule {
    rule(vendor, Products::Except(products), Maker::Any, needs)
}

/// Every product but `products`, of every manufacturer but `maker`.
const fn except_maker(
    vendor: u16,
    products: &'static [u16],
    maker: &'static str,
    needs: Needs,
) -> Rule {
    rule(
        vendor,
        Products::Except(products),
        Maker::IsNot(maker),
        needs,
    )
}

const fn span(vendor: u16, first: u16, last: u16, needs: Needs) -> Rule {
    rule(vendor, Products::Span(first, last), Maker::Any, needs)
}

const fn one(vendor: u16, product: u16, needs: Needs) -> Rule {
    rule(vendor, Products::Span(product, product), Maker::Any, needs)
}

const fn one_made_by(vendor: u16, product: u16, maker: &'static str, needs: Needs) -> Rule {
    rule(
        vendor,
        Products::Span(product, product),
        Maker::Is(maker),
        needs,
    )
}

/// The product, unless its manufacturer string contains `maker`.
const fn one_not_made_by(vendor: u16, product: u16, maker: &'static str, needs: Needs) -> Rule {
    rule(
        vendor,
        Products::Span(product, product),
        Maker::Lacks(maker),
        needs,
    )
}

/// The rules, by vendor, then the rules of every product, then by product.
const RULES: &[Rule] = &[
    one(0x001f, 0x0b21, ALT_PAUSE_50MS),
    one(0x001f, 0x0b23, ALT_PAUSE_50MS),
    one(0x0020, 0x0b21, ALT_PAUSE_50MS),
    one(0x0124, 0x0c21, ALT_PAUSE_50MS),
    one(0x0124, 0x0c36, ALT_PAUSE_50MS),
    one(0x03f0, 0x0c56, SINGLE_RATE_UNSET),
    one(0x03f0, 0x654a, NO_RATE_READBACK),
    every(0x041e, FIRST_CLOCK_SOURCE),
    one(0x041e, 0x30d7, NO_INTERFACE_2),
    one(0x041e, 0x312b, RATE_CONTROL),
    one(0x041e, 0x3130, RATE_CONTROL),
    one(0x041e, 0x324d, MIN_VOLUME_MUTES),
    one(0x041e, 0x3256, CLOCK_INPUT_1 | HIGH_SPEED),
    one(0x041e, 0x4080, NO_RATE_READBACK),
    except(0x045e, &[0x070f, 0x083c], NO_RATE_READBACK),
    one(0x045e, 0x070f, MIN_VOLUME_MUTES),
    one(0x045e, 0x083c, NO_RATE_READBACK | CONTROL_PAUSE_20MS),
    except(
        0x046d,
        &[
            0x0802, 0x0807, 0x0808, 0x0809, 0x0819, 0x081b, 0x081d, 0x0825, 0x0826, 0x084c, 0x08ca,
            0x08e5, 0x094c, 0x0991, 0x09a2, 0x09a4, 0x0a8f, 0x0aba, 0x0af7,
        ],
        CONTROL_PAUSE_2MS,
    ),
    one(0x046d, 0x0802, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0807, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0808, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0809, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0819, CONTROL_PAUSE_2MS),
    one(0x046d, 0x081b, CONTROL_PAUSE_2MS),
    one(0x046d, 0x081d, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0825, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0826, CONTROL_PAUSE_2MS),
    one(0x046d, 0x084c, NO_RATE_READBACK | CONTROL_PAUSE_2MS),
    one(0x046d, 0x08ca, CONTROL_PAUSE_2MS),
    one(0x046d, 0x08e5, NO_RATE_READBACK),
    one(0x046d, 0x094c, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0991, CONTROL_PAUSE_2MS),
    one(0x046d, 0x09a2, CONTROL_PAUSE_2MS),
    one(0x046d, 0x09a4, CONTROL_PAUSE_2MS),
    one(0x046d, 0x0a8f, CONTROL_PAUSE_2MS | MIN_VOLUME_MUTES),
    one(0x046d, 0x0aba, MIN_VOLUME_MUTES),
    one(
        0x046d,
        0x0af7,
        CONTROL_PAUSE_2MS | ALTS_UNTOUCHED_AT_OPEN | ALT_PAUSE_50MS,
    ),
    one(0x046d, 0xc52b, NOT_A_DAC),
    one(0x046d, 0xc52f, NOT_A_DAC),
    every(0x047f, NO_RATE_READBACK | CONTROL_PAUSE_20MS),
    every(0x0480, NOT_A_DAC),
    one(0x0493, 0x4170, FEEDBACK_STICKS),
    every(0x0495, WARM_UP | RELEASE_BANDWIDTH),
    every(0x0499, UAC1_FEEDBACK_FROM_CAPTURE),
    one(0x0499, 0x1506, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x0499, 0x1509, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x0499, 0x150a, HIGH_SPEED),
    one(0x0499, 0x1516, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x0499, 0x1764, REWRITE_RATE),
    one(0x0499, 0x1773, REWRITE_RATE),
    one(0x0499, 0x3108, NO_RATE_READBACK),
    one(0x04d8, 0xfeea, NO_RATE_READBACK),
    one(
        0x04e8,
        0xa051,
        KEEP_CLOCK_SELECTOR | CONTROL_PAUSE_6MS | FULL_SPEED | RELEASE_BANDWIDTH,
    ),
    one(0x04e8, 0xa061, RELEASE_BANDWIDTH),
    one(0x0525, 0xa4ad, KEEP_ALT_AFTER_STREAM),
    one(0x054c, 0x0b8c, ALT_BEFORE_RATE),
    one(0x0556, 0x0014, NO_RATE_READBACK),
    one(0x0572, 0x1b08, MIN_VOLUME_MUTES),
    one(0x0572, 0x1b09, MIN_VOLUME_MUTES),
    one(0x0582, 0x0130, HIGH_SPEED),
    one(0x0582, 0x01d6, HIGH_SPEED),
    one(0x0582, 0x01d8, HIGH_SPEED),
    one(0x0582, 0x0221, HIGH_SPEED),
    one(0x05a3, 0x9420, NO_RATE_READBACK),
    one(0x05a7, 0x1020, NO_RATE_READBACK),
    one(0x05ac, 0x110a, FULL_SPEED),
    one_made_by(0x05ac, 0x110b, "JKY Technology", ALT_PAUSE_50MS),
    except(0x05c6, &[0x9605, 0x960b], NOT_A_DAC),
    except(0x05e1, &[0x202a], NOT_A_DAC),
    one(0x05fc, 0x0231, LINEAR_VOLUME | NO_RATE_READBACK),
    one(0x0624, 0x3d3f, ALT_PAUSE_50MS),
    // TEAC.
    every(0x0644, ALT_RIGHT_AFTER_RATE),
    except(
        0x0644,
        &[
            0x8043, 0x8044, 0x8047, 0x804a, 0x805f, 0x806b, 0x806c, 0x807d,
        ],
        CONTROL_PAUSE_20MS | ALT_PAUSE_50MS,
    ),
    one(0x0644, 0x8038, FEEDBACK_WRAPS), // Tenor 8802
    one(
        0x0644,
        0x8043,
        DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS | ALT_PAUSE_50MS,
    ),
    one(
        0x0644,
        0x8044,
        DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS | ALT_PAUSE_50MS,
    ),
    one(0x0644, 0x8047, CONTROL_PAUSE_20MS | ALT_PAUSE_50MS),
    one(
        0x0644,
        0x804a,
        DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS | ALT_PAUSE_50MS,
    ),
    one(
        0x0644,
        0x806b,
        DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS | ALT_PAUSE_50MS,
    ),
    one(
        0x0644,
        0x806c,
        DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS | ALT_PAUSE_50MS,
    ),
    one(
        0x0644,
        0x807d,
        DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS | ALT_PAUSE_50MS,
    ),
    one(0x0661, 0x0883, DSD_ON_RAW_DATA),
    one(0x0666, 0x0880, ALT_PAUSE_50MS | CONTROL_PAUSE_6MS),
    one(0x0711, 0x5800, NO_RATE_READBACK),
    one(0x074d, 0x3553, NO_RATE_READBACK),
    one(0x0763, 0x2012, SECOND_CONFIGURATION), // M-Audio Fast Track Pro
    // M-Audio Fast Track C400.
    one(
        0x0763,
        0x2030,
        FEEDBACK_FROM_NEXT_CAPTURE | SKIP_EARLY_CAPTURE,
    ),
    // M-Audio Fast Track C600.
    one(
        0x0763,
        0x2031,
        FEEDBACK_FROM_NEXT_CAPTURE | PLAYS_UP_TO_96K | SKIP_EARLY_CAPTURE,
    ),
    one(0x0763, 0x2080, FEEDBACK_FROM_NEXT_CAPTURE), // M-Audio FastTrack Ultra
    one(0x0763, 0x2081, FEEDBACK_FROM_NEXT_CAPTURE), // M-Audio FastTrack Ultra
    one(0x0763, 0x2084, NO_RATE_READBACK),
    except(0x07fd, &[0x000b], CHECK_VALID_ALTS),
    // MOTU MicroBook IIc, on its audio class interface.
    one(
        0x07fd,
        0x0004,
        IGNORE_MAX_PACKETS_ONLY | NO_IMPLICIT_FEEDBACK | CLOCK_SLOW_TO_SETTLE,
    ),
    one(0x07fd, 0x0005, CLOCK_SLOW_TO_SETTLE),
    one(
        0x07fd,
        0x000b,
        CONTROL_PAUSE_2MS | UAC1_FEEDBACK_FROM_CAPTURE,
    ),
    every(0x08bb, DOCK_AUDIO),
    one(0x08e4, 0x0165, RELEASE_BANDWIDTH),
    every(0x093a, NOT_A_DAC),
    one(0x0944, 0x0210, HIGH_SPEED),
    one(0x0951, 0x16ad, CONTROL_PAUSE_2MS),
    one(0x0a12, 0x1004, RATE_CONTROL),
    one(0x0a12, 0x1243, PLAYS_48K_ONLY),
    one(0x0a12, 0x1244, RATE_CONTROL | IGNORE_MAX_PACKETS_ONLY),
    span(0x0a12, 0x4003, 0x4007, RATE_CONTROL),
    one(0x0a12, 0x4908, RATE_CONTROL),
    every(0x0a5c, NOT_A_DAC),
    one(0x0a73, 0x003a, REWRITE_RATE),
    one(0x0b0e, 0x030b, UAC1_PLAYS_48K_ONLY),
    one(0x0b0e, 0x030c, UAC1_PLAYS_48K_ONLY),
    one(0x0b0e, 0x0349, CONTROL_PAUSE_2MS),
    one(0x0bb4, 0x03e0, HIGH_SPEED),
    every(0x0bc2, NOT_A_DAC),
    one(0x0bda, 0x492f, RELEASE_BANDWIDTH),
    one(0x0bda, 0x498a, MIN_VOLUME_MUTES),
    one(0x0bda, 0x4b95, RELEASE_BANDWIDTH),
    one(0x0bda, 0x4ba6, RELEASE_BANDWIDTH),
    one(0x0bda, 0x4c07, RELEASE_BANDWIDTH),
    one(0x0bda, 0x8808, ALT_PAUSE_50MS),
    one(0x0c45, 0x6340, NO_RATE_READBACK),
    one(0x0c45, 0x636b, NO_RATE_READBACK),
    one(0x0ccd, 0x00b1, UAC1_ALT_5_IS_96K),
    span(0x0cd4, 0x101e, 0xffff, RATE_CONTROL),
    one(0x0d8c, 0x000c, MIN_VOLUME_MUTES),
    one(0x0d8c, 0x0012, MIN_VOLUME_MUTES),
    one(0x0d8c, 0x0014, CONTROL_PAUSE_2MS | MIN_VOLUME_MUTES),
    one(0x0d8c, 0x0062, DSD_UP_TO_128),
    one(0x0d8c, 0x0078, UAC1_ALT_5_IS_96K),
    one(0x0d8c, 0x0102, NO_RATE_READBACK | UAC1_ALT_5_IS_96K),
    one(0x0d8c, 0x0103, PLAYS_44K_ONLY), // C-Media CM102-A+/102S+
    one(0x0d8c, 0x0158, HIGH_SPEED),
    one(0x0d8c, 0x0201, UAC1_ALT_5_IS_96K),
    one(0x0d8c, 0x0316, DSD_UP_TO_64 | DSD_ON_ALT_3), // Hegel HD12 DSD
    one(0x0db0, 0xa073, ALTS_UNTOUCHED_AT_OPEN),
    one(0x0e0b, 0xfa01, NO_RATE_READBACK | MIN_VOLUME_MUTES),
    every(0x0e41, UAC1_FEEDBACK_FROM_CAPTURE),
    one(0x0e41, 0x4241, CLOCK_48K_ONLY),
    one(0x0e41, 0x4242, CLOCK_48K_ONLY),
    one(0x0e41, 0x4244, CLOCK_48K_ONLY),
    one(0x0e41, 0x4246, CLOCK_48K_ONLY),
    one(0x0e41, 0x4247, CLOCK_48K_ONLY),
    one(0x0e41, 0x4248, CLOCK_48K_ONLY),
    one(0x0e41, 0x4249, CLOCK_48K_ONLY),
    one(0x0e41, 0x424a, CLOCK_48K_ONLY),
    one(0x0e41, 0x424b, CLOCK_48K_ONLY),
    one(0x0e41, 0x4253, CLOCK_48K_ONLY),
    one(0x0ecb, 0x205c, SINGLE_RATE_UNSET),
    one(0x0ecb, 0x2069, SINGLE_RATE_UNSET),
    one(0x0ecb, 0x2125, SINGLE_RATE_UNSET),
    one(0x0fd9, 0x0070, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x0fd9, 0x00a6, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x1038, 0x1294, MIN_VOLUME_MUTES),
    every(0x1058, NOT_A_DAC),
    one(0x10cb, 0x0103, DSD_ON_ALT_3), // The Bit Opus #3
    one(0x1101, 0x0003, NO_RATE_READBACK),
    one(0x1224, 0x2a25, NO_RATE_READBACK | FORCE_MAX_PACKETS_ONLY),
    every(0x1235, RATES_BY_MAX_RATE),
    except_maker(
        0x1235,
        &[0x8006, 0x800a, 0x800c, 0x8016, 0x801c],
        "MV-SILICON",
        KEEP_CLOCK_SELECTOR | ALTS_UNTOUCHED_AT_OPEN,
    ),
    one(0x1237, 0x17b8, ALT_PAUSE_50MS),
    one(0x12d1, 0x3a07, MIN_VOLUME_MUTES | ALT_PAUSE_50MS),
    one(0x1395, 0x740a, NO_RATE_READBACK),
    one(0x1397, 0x0004, NO_IMPLICIT_FEEDBACK), // Behringer FCA1616
    one(0x1397, 0x0507, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x1397, 0x0508, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x1397, 0x0509, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x1397, 0x050c, SILENCE_ON_EMPTY_CAPTURE),
    one(0x1397, 0x0510, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x139f, 0x5504, DSD_ON_ALT_2), // Nagra DAC
    every(0x1511, DSD_ON_RAW_DATA),
    except(0x152a, &[0x85dd, 0x880a], DSD_ON_RAW_DATA),
    one(0x152a, 0x85dd, DSD_ON_RAW_DATA | ALTS_UNTOUCHED_AT_OPEN),
    one(0x152a, 0x86ef, RELEASE_BANDWIDTH),
    one(0x152a, 0x880c, RELEASE_BANDWIDTH),
    every(0x152d, NOT_A_DAC),
    one(0x1532, 0x055e, MIN_VOLUME_MUTES),
    one(0x154e, 0x1002, DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS),
    one(0x154e, 0x1003, DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS),
    one(0x154e, 0x3005, DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS),
    one(0x154e, 0x3006, DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS),
    one(0x154e, 0x300b, DSD_ON_RAW_DATA),
    one(0x154e, 0x500e, RATE_WITHOUT_VALID_CLOCK),
    every(0x1686, RATE_CONTROL),
    one(0x1686, 0x00dd, LENGTH_PREFIX | CONTROL_PAUSE_2MS),
    one(0x1686, 0x05e5, SUBSLOT_3_IS_24_BIT),
    one(0x1686, 0xf02c, NO_16_BIT),
    one(0x16d0, 0x06b2, DSD_ON_ALT_3),    // NuPrime DAC-10
    one(0x16d0, 0x06b4, DSD_ON_ALT_3),    // NuPrime Audio HD-AVP/AVA
    one(0x16d0, 0x071a, DSD_BY_FIRMWARE), // Amanero Combo384
    one(0x16d0, 0x0733, DSD_ON_ALT_3),    // Furutech ADL Stratos
    one(0x16d0, 0x09d8, DSD_ON_ALT_3),    // NuPrime IDA-8
    one(0x16d0, 0x09db, DSD_ON_ALT_3),    // NuPrime Audio DAC-9
    one(0x16d0, 0x09dd, NO_VOLUME_CONTROLS | DSD_ON_ALT_3), // Encore mDSD
    one(0x16d0, 0x0a23, DSD_ON_ALT_2),
    one(0x16d0, 0x0ab1, DSD_ON_RAW_DATA | DSD_ON_ALT_3), // PureAudio APA DAC
    one(0x16d0, 0xeca1, DSD_ON_RAW_DATA | DSD_ON_ALT_3), // PureAudio Lotus DAC5, DAC5 SE, DAC5 Pro
    one(0x174c, 0x55aa, NOT_A_DAC),
    one(0x17ef, 0x3083, NO_RATE_READBACK),
    one(0x1852, 0x5034, FEEDBACK_WRAPS), // Tenor 8802
    one(0x1852, 0x5062, DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS),
    one(0x1852, 0x5065, DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS),
    one(0x1852, 0x50d2, NO_VOLUME_CONTROLS),
    every(0x18d1, DSD_ON_RAW_DATA),
    one(0x18d1, 0x5025, HIGH_SPEED_ON_USB_2),
    one(0x18d1, 0x5034, HIGH_SPEED_ON_USB_2),
    one(0x1901, 0x0191, NO_RATE_READBACK),
    one(0x1935, 0x1036, HIGH_SPEED),
    one(0x194f, 0x0107, RATES_BY_ALT),
    one(0x194f, 0x010c, RATES_BY_ALT),
    one(0x194f, 0x010d, RATES_BY_ALT),
    one(0x194f, 0x0301, NO_RATE_READBACK),
    every(0x1963, NO_16_BIT_ON_SUBSLOT_3 | RELEASE_BY_DEVICE),
    one(0x1963, 0x00d5, RELEASE_BANDWIDTH),
    one(0x1997, 0x9267, NOT_A_DAC),
    span(0x19b5, 0x0025, 0xffff, RATE_CONTROL),
    one(0x19f7, 0x0003, MIN_VOLUME_MUTES),
    one(0x19f7, 0x0011, CLOCK_48K_ONLY),
    one(0x19f7, 0x0035, NO_RATE_READBACK),
    one(0x1a86, 0x7523, NOT_A_DAC),
    one(0x1bcf, 0x2281, NO_RATE_READBACK),
    one(0x1bcf, 0x2283, NO_RATE_READBACK),
    one(0x1db5, 0x0003, DSD_ON_ALT_3), // Bryston BDA3
    every(0x1de7, NO_RATE_READBACK),
    one(0x1fc9, 0x81dc, HIGH_SPEED),
    one(0x1fc9, 0x8260, HIGH_SPEED),
    one(0x1ff7, 0x0f81, NO_RATE_READBACK),
    one(0x20a0, 0x4143, DSD_ON_ALT_3), // WaveIO USB Audio 2.0
    except(0x20b1, &[0x2009], DSD_ON_RAW_DATA),
    one(0x20b1, 0x2009, NO_IMPLICIT_FEEDBACK | DSD_ON_RAW_DATA),
    one(0x20b1, 0x3008, NEEDS_MANUFACTURER),
    one(0x20b1, 0x301f, RELEASE_BANDWIDTH),
    one_not_made_by(0x20b1, 0x302e, "Shanling", PLAYS_UP_TO_192K),
    one(0x20b1, 0x3089, DSD_ON_ALT_2), // Mola-Mola DAC
    every(0x21b4, ALWAYS_FULL_SPEED),
    one(0x21b4, 0x0081, NO_RATE_READBACK | SEGMENTED_VOLUME), // AudioQuest DragonFly
    one(0x21b4, 0x0230, DSD_ON_RAW_DATA),
    one(0x21b4, 0x0232, DSD_ON_RAW_DATA),
    every(0x21ed, DSD_ON_RAW_DATA),
    every(0x22d9, DSD_ON_RAW_DATA),
    one(0x22e1, 0xca01, DSD_ON_ALT_3), // HDTA Serenade DSD
    one(0x22e1, 0xe202, HIGH_SPEED_ON_ONE_RATE),
    one(0x22e1, 0xe203, RELEASE_BANDWIDTH),
    one(0x22e1, 0xf009, RELEASE_BANDWIDTH),
    one(0x22e8, 0xca10, DSD_ON_RAW_DATA),
    every(0x2367, UAC1_FEEDBACK_FROM_CAPTURE),
    // Playback Designs.
    every(
        0x23ba,
        CONTROL_PAUSE_20MS | ALT_PAUSE_50MS | DSD_ON_RAW_DATA | SKIP_EARLY_FEEDBACK,
    ),
    span(0x23ba, 0x0000, 0x010f, DSD_ON_ALTS_2_3_REVERSED),
    one(0x2466, 0x0003, REOPEN_AFTER_FAILED_PROBE),
    one(0x2466, 0x8003, PLAYS_48K_ONLY),
    one(0x249c, 0x9326, DSD_ON_ALT_3), // M2Tech Young MkIII
    one(0x2522, 0x0007, ALT_BEFORE_RATE | DSD_ON_ALT_2), // LH Labs Geek Out 1V5
    one(0x2522, 0x0009, DSD_ON_ALT_2), // LH Labs Geek Pulse X Infinity 2V0
    one(0x2522, 0x0012, DSD_ON_ALT_2), // LH Labs VI DAC Infinity
    one(0x25aa, 0x600b, ALT_PAUSE_50MS),
    every(0x25ce, DSD_ON_RAW_DATA),
    one(0x2616, 0x0106, DSD_ON_ALT_3), // PS Audio NuWave DAC
    every(0x2622, DSD_ON_RAW_DATA),
    one(0x2622, 0x0041, DSD_ON_ALT_3), // Audiolab M-DAC+
    one(0x2622, 0x0061, DSD_ON_ALT_3), // LEAK Stereo 230
    one(0x262a, 0x0001, DSD_ON_RAW_DATA),
    one(0x262a, 0x1560, VOLUME_WRITE_ONLY),
    one(0x262a, 0x187a, RELEASE_BANDWIDTH),
    one(0x262a, 0x1a0b, DSD_ON_RAW_DATA),
    // ddHiFi TC44C.
    one(
        0x262a,
        0x9302,
        DSD_ON_RAW_DATA | RELEASE_BANDWIDTH | CLOCK_UP_TO_384K,
    ),
    one(0x2708, 0x0008, UAC1_FEEDBACK_FROM_CAPTURE),
    one(0x2752, 0x0016, CLOCK_INPUT_1),
    except(0x2772, &[0x0502], DSD_ON_RAW_DATA),
    one(0x2772, 0x0230, DSD_ON_ALT_2), // Pro-Ject Pre Box S2 Digital
    every(0x278b, DSD_ON_RAW_DATA),
    one(0x278b, 0x5100, DSD_ON_ALT_3), // Rotel RC-1590
    one(0x27f7, 0x3002, DSD_ON_ALT_3), // W4S DAC-2v2SE
    one(0x2912, 0x30c8, NO_RATE_READBACK),
    one(0x291a, 0x8178, FULL_SPEED),
    every(0x292b, DSD_ON_RAW_DATA),
    every(0x2972, DSD_ON_RAW_DATA),
    one(0x2972, 0x0003, FEEDBACK_UNSHIFTED),
    span(0x2972, 0x0037, 0x0040, RELEASE_BANDWIDTH),
    span(0x2972, 0x0044, 0x0047, RELEASE_BANDWIDTH),
    one(0x29a2, 0x0086, DSD_ON_ALT_3), // Mutec MC3+ USB
    every(0x2a45, IDLE_BEFORE_ALT | DOP_24_BIT),
    one(0x2a70, 0x1881, MIN_VOLUME_MUTES),
    every(0x2ab6, DSD_ON_RAW_DATA | RATE_CONTROL),
    every(0x2afd, DSD_ON_RAW_DATA),
    one(0x2b53, 0x0023, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x2b53, 0x0024, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x2b53, 0x0031, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x2b73, 0x0047, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x2b89, 0x012a, DOP_24_BIT),
    one(0x2bdf, 0x0280, CONTROL_PAUSE_2MS),
    every(0x2d87, DSD_ON_RAW_DATA),
    one(0x2d95, 0x8011, CONTROL_PAUSE_2MS),
    one(0x2d95, 0x8021, CONTROL_PAUSE_2MS),
    one(0x2d99, 0x0026, MIN_VOLUME_MUTES),
    one(0x2d99, 0xe058, RATE_CONTROL),
    one(0x2e50, 0x0006, RATE_CONTROL),
    except(0x2fc6, &[0xf06b, 0xf0b5, 0xf0b7], DSD_ON_RAW_DATA),
    one(0x2fc6, 0xf010, RELEASE_BANDWIDTH),
    one(0x2fc6, 0xf06b, CONTROL_PAUSE_20MS),
    one(0x2fc6, 0xf0b5, CONTROL_PAUSE_2MS),
    one(0x2fc6, 0xf0b7, CONTROL_PAUSE_2MS),
    one(0x30be, 0x1014, RELEASE_BANDWIDTH),
    one(0x30be, 0x1015, RELEASE_BANDWIDTH),
    every(0x3206, NOT_A_DAC),
    one(0x3255, 0x0000, DSD_BY_VENDOR_REQUEST | CONTROL_PAUSE_20MS),
    one(0x32bb, 0x0004, DSD_ON_RAW_DATA),
    one(0x32bb, 0x0082, RATE_CONTROL),
    one(0x32bb, 0x00c0, RELEASE_BANDWIDTH),
    every(0x3302, NO_ALTS_7_8),
    one(0x3302, 0x17c2, ALT_PAUSE_50MS),
    one(0x3302, 0x39c3, DSD_ON_RAW_DATA),
    every(0x3336, DSD_ON_RAW_DATA),
    every(0x3353, DSD_ON_RAW_DATA),
    one(0x339b, 0x3a07, MIN_VOLUME_MUTES),
    one(0x3443, 0x930d, NO_RATE_READBACK),
    every(0x3542, RATE_CONTROL),
    one(0x35d8, 0x011d, DSD_ON_RAW_DATA),
    every(0x35f4, DSD_ON_RAW_DATA),
    one(0x36f9, 0xc009, ALT_PAUSE_50MS),
    one(0x3703, 0x2000, SWAPPED_RATE_FAMILIES),
    every(0x3842, DSD_ON_RAW_DATA),
    one(0x3c20, 0x3d21, ALT_PAUSE_50MS),
    one(0x413c, 0xa506, NO_RATE_READBACK),
    one(0x6b42, 0x0042, DSD_ON_ALT_3), // MSB Technology
    one(0x84ef, 0x002a, FEEDBACK_FROM_NEXT_CAPTURE),
    one(0x84ef, 0x0082, LINEAR_VOLUME),
    one(0xa604, 0x0715, NOT_A_DAC),
    every(0xc502, DSD_ON_RAW_DATA),
    every(0xe5b7, RATE_CONTROL),
];

/// Devices whose playback takes its rate from a given capture endpoint:
/// vendor, product, endpoint address and interface (`implicit.c`).
const CAPTURE_FEEDBACK: &[(u16, u16, u8, u8)] = &[
    (0x0499, 0x172a, 0x86, 2), // Yamaha MODX
    (0x0499, 0x172f, 0x81, 2), // Steinberg UR22C
    (0x0763, 0x2030, 0x81, 3), // M-Audio Fast Track C400
    (0x0763, 0x2031, 0x81, 3), // M-Audio Fast Track C600
    (0x0763, 0x2080, 0x81, 2), // M-Audio FastTrack Ultra
    (0x0763, 0x2081, 0x81, 2), // M-Audio FastTrack Ultra
    (0x0d9a, 0x00df, 0x81, 2), // RTX6001
    (0x1686, 0xf029, 0x82, 2), // Zoom UAC-2
    (0x19f7, 0x000a, 0x84, 3), // RODE AI-1
    (0x22f0, 0x0006, 0x81, 3), // Allen&Heath Qu-16
    (0x2466, 0x8003, 0x86, 2), // Fractal Audio Axe-Fx II
    (0x2466, 0x8010, 0x81, 2), // Fractal Audio Axe-Fx III
    (0x31e9, 0x0001, 0x81, 2), // Solid State Logic SSL2
    (0x31e9, 0x0002, 0x81, 2), // Solid State Logic SSL2+
];

/// Where the rate of an asynchronous sink without a feedback endpoint comes
/// from (`implicit.c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Implicit {
    /// As the class says: a USB Audio 2.0 playback interface with one
    /// endpoint takes it from the next interface, same alternate setting.
    Class,
    /// As the class, else the capture endpoint next to the playback one,
    /// either side, same alternate setting (`QUIRK_FLAG_GENERIC_IMPLICIT_FB`).
    Generic,
    /// A capture endpoint on a given interface.
    Fixed { endpoint: u8, interface: u8 },
    /// None: the nominal rate.
    Skip,
}

/// What the device's feedback needs (`snd_usb_endpoint_start_quirk`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackFix {
    None,
    /// Tenor 8802 chips move a 4-byte value by ±0x1.0000 at times; values
    /// beyond nominal ±0x0.8000 are moved back by 0x0.F000.
    Tenor,
    /// The value can stick at nominal + 1 frame per interval; values beyond
    /// nominal ±1/128 are replaced by the nominal rate.
    Snap,
    /// The value is Q16.16 as it comes, and any value of at least one frame
    /// per interval is valid.
    Raw,
}

/// How the volume control of a device maps to dB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VolumeScale {
    /// 1/256 dB, as the class says.
    Db,
    /// The control is linear in amplitude from its minimum, silence, to its
    /// maximum, 0 dB (`QUIRK_FLAG_MIXER_PLAYBACK_LINEAR_VOL`).
    Linear,
    /// Raw values mapped to dB by segments: from the first to the second
    /// value, the third to the fourth dB, the measured scale of the
    /// AudioQuest DragonFly (`snd_dragonfly_quirk_db_scale`).
    Segments(&'static [(i16, i16, f64, f64)]),
    /// No dB scale: the raw values are linear in dB over the span the
    /// player gives them.
    Raw,
}

/// The measured dB of a volume control from 0 to 50: the AudioQuest
/// DragonFly 0..50 variant, hardware 1.2, from Linux.
const DRAGONFLY: &[(i16, i16, f64, f64)] = &[
    (0, 1, -53.00, -49.70),
    (2, 5, -47.10, -41.60),
    (6, 7, -38.84, -37.10),
    (8, 14, -34.43, -25.60),
    (15, 16, -24.75, -23.24),
    (17, 19, -22.28, -20.31),
    (20, 26, -19.10, -13.93),
    (27, 31, -13.22, -10.32),
    (32, 40, -9.68, -4.90),
    (41, 50, -4.41, 0.0),
];

/// Native DSD on a PCM alternate setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeDsd {
    pub word: DsdWord,
    /// The device takes the earliest bit of each byte in the least
    /// significant position.
    pub bit_reversed: bool,
}

/// What a device needs beyond the class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quirks {
    vendor: u16,
    product: u16,
    release: u16,
    needs: Needs,
    /// The manufacturer string starts with `MV-SILICON`.
    mv_silicon: bool,
    /// The product string starts with `ToneX`.
    tonex: bool,
}

impl Quirks {
    /// The quirks of a device, by its ids, `bcdDevice`, manufacturer and
    /// product strings.
    pub fn lookup(
        vendor: u16,
        product: u16,
        release: u16,
        manufacturer: Option<&str>,
        product_name: Option<&str>,
    ) -> Self {
        Quirks {
            vendor,
            product,
            release,
            needs: needs_of(vendor, product, manufacturer),
            mv_silicon: manufacturer.is_some_and(|name| name.starts_with("MV-SILICON")),
            tonex: product_name.is_some_and(|name| name.starts_with("ToneX")),
        }
    }

    /// Whether a USB device with an audio interface is not a DAC, and is not
    /// offered as an output; `attached` holds the ids of every device
    /// attached.
    pub fn excluded(vendor: u16, product: u16, attached: &[(u16, u16)]) -> bool {
        let needs = needs_of(vendor, product, None);
        needs & NOT_A_DAC != 0 || needs & DOCK_AUDIO != 0 && attached.contains(&(0x1519, 0x0443))
    }

    fn has(&self, need: Needs) -> bool {
        self.needs & need != 0
    }

    /// The device fails to start when its manufacturer string cannot be
    /// read.
    pub fn requires_manufacturer(&self) -> bool {
        self.has(NEEDS_MANUFACTURER)
    }

    /// The device is opened once more when its probe fails.
    pub fn retries_open(&self) -> bool {
        self.has(REOPEN_AFTER_FAILED_PROBE)
    }

    /// Alternate settings the device does not play right, taken as absent.
    pub fn skips_alt(&self, version: UacVersion, alt: &StreamingAlt) -> bool {
        let uac2 = version == UacVersion::V2;
        self.has(NO_INTERFACE_2) && alt.interface == 2
            || self.has(NO_ALTS_7_8) && uac2 && matches!(alt.alt_setting, 7 | 8)
            || self.has(NO_16_BIT_ON_SUBSLOT_3) && uac2 && alt.bits == 16 && alt.subslot == 3
            || self.has(NO_16_BIT) && uac2 && alt.bits == 16
    }

    /// Corrects what a USB Audio 1.0 alternate setting declares wrongly: a
    /// resolution that is 24 bits, a sampling frequency control the
    /// endpoint has, and samples that are big-endian (the M-Audio Fast
    /// Track Pro in its configuration 2, as Linux).
    pub fn fix_alt(&self, version: UacVersion, alt: &mut StreamingAlt) {
        if version != UacVersion::V1 {
            return;
        }
        if self.has(SUBSLOT_3_IS_24_BIT) && alt.subslot == 3 {
            alt.bits = 24;
        }
        if self.has(SECOND_CONFIGURATION)
            && matches!(alt.alt_setting, 2 | 3 | 5 | 6)
            && matches!(alt.subslot, 2 | 3)
        {
            alt.big_endian = true;
        }
        if self.has(RATE_CONTROL) {
            alt.rate_control = true;
        }
    }

    /// The Feature Units have no volume control the device takes: their
    /// volumes are left as found.
    pub fn skips_volume_controls(&self) -> bool {
        self.has(NO_VOLUME_CONTROLS)
    }

    /// The device answers no read of its volume: the volume is the level
    /// last written.
    pub fn volume_unreadable(&self) -> bool {
        self.has(VOLUME_WRITE_ONLY)
    }

    /// Without a clock selector, every terminal runs on the first clock
    /// source.
    pub fn first_clock_source(&self) -> bool {
        self.has(FIRST_CLOCK_SOURCE)
    }

    /// The input a clock selector is set to, whatever the validity of the
    /// clock sources.
    pub fn clock_input(&self) -> Option<u8> {
        self.has(CLOCK_INPUT_1).then_some(1)
    }

    /// Before an alternate setting is selected, its interface goes to
    /// alternate setting 0.
    pub fn idle_before_alt(&self) -> bool {
        self.has(IDLE_BEFORE_ALT)
    }

    /// The highest DSD multiple, 64 for DSD64, the device plays as native
    /// DSD: Hegel DACs stop at DSD128 or DSD64.
    pub fn native_dsd_multiple(&self) -> Option<u32> {
        if self.has(DSD_UP_TO_128) {
            Some(128)
        } else if self.has(DSD_UP_TO_64) {
            Some(64)
        } else {
            None
        }
    }

    /// The configuration the device must run in: the M-Audio Fast Track Pro
    /// plays 24-bit audio in its configuration 2 only.
    pub fn configuration(&self) -> Option<u8> {
        self.has(SECOND_CONFIGURATION).then_some(2)
    }

    /// DoP is played on 24-bit samples only.
    pub fn dop_24_bit(&self) -> bool {
        self.has(DOP_24_BIT)
    }

    /// The silence a stream plays before the audio, when `asked` is what
    /// the configuration asks: devices that drop the start of a stream need
    /// some.
    pub fn warm_up(&self, asked: Duration) -> Duration {
        if self.has(WARM_UP) && asked.is_zero() {
            Duration::from_millis(500)
        } else {
            asked
        }
    }

    /// The rates of a playback alternate setting, `rates` as the device
    /// reports them, for the devices that report rates they do not play.
    pub fn playback_rates(&self, rates: Vec<u32>) -> Vec<u32> {
        if self.has(PLAYS_48K_ONLY) {
            vec![48000]
        } else if self.has(PLAYS_44K_ONLY) {
            vec![44100]
        } else if self.has(PLAYS_UP_TO_96K) {
            vec![44100, 48000, 88200, 96000]
        } else if self.has(PLAYS_UP_TO_192K) {
            rates.into_iter().filter(|rate| *rate <= 192000).collect()
        } else {
            rates
        }
    }

    /// Raw data alternate settings carry native DSD in 32-bit big-endian
    /// words.
    pub fn raw_data_dsd(&self) -> bool {
        self.has(DSD_ON_RAW_DATA)
    }

    /// The native DSD a PCM alternate setting carries, by the number of the
    /// alternate setting and the last one of its interface
    /// (`snd_usb_interface_dsd_format_quirks`).
    pub fn native_dsd(&self, alt_setting: u8, last_alt: u8) -> Option<NativeDsd> {
        let native = |word| {
            Some(NativeDsd {
                word,
                bit_reversed: false,
            })
        };
        if self.has(DSD_ON_ALTS_2_3_REVERSED) {
            // Playback Designs: alternate setting 1 is DoP, which the class
            // covers.
            let word = match alt_setting {
                2 => DsdWord::U8,
                3 => DsdWord::U16Le,
                _ => return None,
            };
            return Some(NativeDsd {
                word,
                bit_reversed: true,
            });
        }
        if self.has(DSD_ON_ALT_2) {
            return (alt_setting == 2).then(|| native(DsdWord::U32Be)).flatten();
        }
        if self.has(DSD_ON_ALT_3) {
            return (alt_setting == 3).then(|| native(DsdWord::U32Be)).flatten();
        }
        if self.has(DSD_BY_FIRMWARE) {
            // Amanero Combo384, by firmware release.
            return match (alt_setting, self.release) {
                (2, 0x0199) => native(DsdWord::U32Le),
                (2, 0x019b | 0x0203) => native(DsdWord::U32Be),
                _ => None,
            };
        }
        (self.dsd_mode_switch() && alt_setting == last_alt)
            .then(|| native(DsdWord::U32Be))
            .flatten()
    }

    /// An ITF-USB DSD DAC: its last alternate setting carries native DSD,
    /// and a vendor request switches it between PCM and native DSD.
    pub fn dsd_mode_switch(&self) -> bool {
        self.has(DSD_BY_VENDOR_REQUEST)
    }

    /// Pause after every class-specific control request: 20 ms, or 1 to 2
    /// and 5 to 6 ms for the shorter ones, of which the longer end.
    pub fn control_delay(&self) -> Duration {
        Duration::from_millis(if self.has(CONTROL_PAUSE_20MS) {
            20
        } else if self.has(CONTROL_PAUSE_6MS) {
            6
        } else if self.has(CONTROL_PAUSE_2MS) {
            2
        } else {
            0
        })
    }

    /// Pause after every alternate setting selected.
    pub fn interface_delay(&self) -> Duration {
        Duration::from_millis(if self.has(ALT_PAUSE_50MS) { 50 } else { 0 })
    }

    /// The device runs at full speed, whatever it is taken to run at.
    pub fn full_speed_only(&self) -> bool {
        self.has(ALWAYS_FULL_SPEED)
    }

    /// The bus speed the device runs at, high speed or not, when it is known
    /// and the kernel does not report it; `usb_version` is its `bcdUSB`.
    pub fn high_speed(&self, usb_version: u16) -> Option<bool> {
        if self.has(FULL_SPEED) {
            Some(false)
        } else if self.has(HIGH_SPEED) || self.has(HIGH_SPEED_ON_USB_2) && usb_version == 0x0200 {
            Some(true)
        } else {
            None
        }
    }

    /// The device runs at high speed when it has a single rate.
    pub fn high_speed_on_one_rate(&self) -> bool {
        self.has(HIGH_SPEED_ON_ONE_RATE)
    }

    /// Whether the interfaces of a stream go idle when it ends, freeing the
    /// bus bandwidth they hold, when `asked` says whether they should: some
    /// devices need it, others break with it.
    pub fn release_bandwidth(&self, asked: bool) -> bool {
        if self.has(KEEP_ALT_AFTER_STREAM) {
            false
        } else if self.has(RELEASE_BY_DEVICE) {
            self.has(RELEASE_BANDWIDTH) || self.tonex
        } else {
            asked || self.has(RELEASE_BANDWIDTH)
        }
    }

    /// Select the alternate setting before setting the sample rate, as USB
    /// Audio 1.0 does, instead of after.
    pub fn interface_first(&self) -> bool {
        self.has(ALT_BEFORE_RATE)
    }

    /// The device misbehaves when its sample rate is read: the rate is set
    /// and not read back.
    pub fn skip_rate_readback(&self) -> bool {
        self.has(NO_RATE_READBACK)
    }

    /// A clock selector found on a valid input is not set again.
    pub fn skip_clock_selector(&self) -> bool {
        self.has(KEEP_CLOCK_SELECTOR)
    }

    /// The clock has fixed rates: with no valid clock source the rate is
    /// not set.
    pub fn ignore_clock_source(&self) -> bool {
        self.has(RATE_WITHOUT_VALID_CLOCK)
    }

    /// The rates of each alternate setting are checked against its Valid
    /// Alternate Settings control when the device is opened.
    pub fn validate_rates(&self) -> bool {
        self.has(CHECK_VALID_ALTS)
    }

    /// The rate of an alternate setting with a single rate is not set.
    pub fn fixed_rate(&self) -> bool {
        self.has(SINGLE_RATE_UNSET)
    }

    /// The rate is written even when the clock already runs at it.
    pub fn always_set_rate(&self) -> bool {
        self.has(REWRITE_RATE)
    }

    /// A TEAC device: when the rate changes family, the alternate setting is
    /// selected at once after the rate, before the clock is checked.
    pub fn immediate_interface(&self) -> bool {
        self.has(ALT_RIGHT_AFTER_RATE)
    }

    /// The rates a device takes from a clock that answers no RANGE request:
    /// Line6 Helix and Pod Go, Rode Rodecaster Pro, ddHiFi TC44C.
    pub fn fixed_clock_rates(&self) -> Option<&'static [u32]> {
        if self.has(CLOCK_UP_TO_384K) {
            Some(&[44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000])
        } else if self.has(CLOCK_48K_ONLY) {
            Some(&[48000])
        } else {
            None
        }
    }

    /// The rates of a USB Audio 1.0 alternate setting, `rates` as its
    /// format descriptor lists them, for the devices that list them wrong
    /// (`parse_audio_format_rates_v1` of Linux).
    pub fn uac1_rates(&self, alt: &StreamingAlt, rates: Vec<u32>) -> Vec<u32> {
        let single =
            matches!(&alt.uac1_rates, Some(Uac1Rates::Discrete(listed)) if listed.len() == 1);
        // C-Media CM6501 and CM6206, Ozone Z90: the 96 kHz alternate
        // setting says 48 kHz.
        if self.has(UAC1_ALT_5_IS_96K)
            && single
            && rates == [48000]
            && alt.alt_setting == 5
            && alt.max_payload == 392
        {
            return vec![96000];
        }
        // Jabra Evolve 65: only 48 kHz for playback.
        if self.has(UAC1_PLAYS_48K_ONLY) && !single {
            return vec![48000];
        }
        rates
    }

    /// Whether a USB Audio 2.0 playback alternate setting plays `rate`, for
    /// the devices that report every rate of their clock on each alternate
    /// setting but play only some (`parse_uac2_sample_rate_range` of
    /// Linux): `max_rate` is the highest rate of a 10-byte format
    /// descriptor, the Focusrite extension, `val_alt` whether the Valid
    /// Alternate Settings control is readable and `alts` how many alternate
    /// settings the interface has, the idle one included.
    pub fn plays_rate(
        &self,
        alt_setting: u8,
        alts: usize,
        max_rate: Option<u32>,
        val_alt: bool,
        rate: u32,
    ) -> bool {
        let pair = |rate: u32, max: u32| match max {
            48000 => rate == 44100 || rate == 48000,
            96000 => rate == 88200 || rate == 96000,
            192000 => rate == 176400 || rate == 192000,
            _ => true,
        };
        // Presonus Studio 1824, 1810c and 1824c, by their manuals.
        if self.has(RATES_BY_ALT) {
            return match alt_setting {
                1 => rate <= 48000,
                2 => rate == 88200 || rate == 96000,
                3 => rate >= 176400,
                _ => false,
            };
        }
        if !self.has(RATES_BY_MAX_RATE) {
            return true;
        }
        // The family of rates up to the maximum, without the control.
        let family = match rate {
            44100 | 48000 => 48000,
            88200 | 96000 => 96000,
            176400 | 192000 => 192000,
            _ => u32::MAX,
        };
        match (max_rate, val_alt) {
            (Some(max), true) => pair(rate, max),
            (Some(max @ (48000 | 96000 | 192000)), false) => family <= max,
            (Some(_), false) => true,
            (None, true) if alts > 2 => match alt_setting {
                1 => pair(rate, 48000),
                2 => pair(rate, 96000),
                3 => pair(rate, 192000),
                _ => true,
            },
            (None, _) => true,
        }
    }

    /// The streaming interfaces are not set to alternate setting 0 when the
    /// device is opened.
    pub fn skip_interface_setup(&self) -> bool {
        self.has(ALTS_UNTOUCHED_AT_OPEN)
    }

    /// The device swaps the 44.1 and 48 kHz families: a rate of one is set
    /// as its partner in the other.
    pub fn swap_rates(&self) -> bool {
        self.has(SWAPPED_RATE_FAMILIES)
    }

    /// Whether every packet is filled to the endpoint maximum: the
    /// `MaxPacketsOnly` attribute, which some devices set wrongly or leave
    /// out.
    pub fn max_packets_only(&self, attribute: bool) -> bool {
        attribute && !self.has(IGNORE_MAX_PACKETS_ONLY) || self.has(FORCE_MAX_PACKETS_ONLY)
    }

    /// Every OUT packet starts with its length in 4 bytes, little endian.
    pub fn tx_length(&self) -> bool {
        self.has(LENGTH_PREFIX)
    }

    /// Where the rate of an asynchronous sink without a feedback endpoint
    /// of a function of `version` comes from (`playback_implicit_fb_quirks`).
    pub fn implicit(&self, version: UacVersion) -> Implicit {
        // Among others the MOTU MicroBook IIc on its audio class interface,
        // and the Behringer FCA1616, whose capture takes its rate from the
        // playback.
        if self.has(NO_IMPLICIT_FEEDBACK) {
            return Implicit::Skip;
        }
        if let Some((.., endpoint, interface)) = CAPTURE_FEEDBACK
            .iter()
            .find(|(vendor, product, ..)| (*vendor, *product) == (self.vendor, self.product))
        {
            return Implicit::Fixed {
                endpoint: *endpoint,
                interface: *interface,
            };
        }
        if self.has(FEEDBACK_FROM_NEXT_CAPTURE)
            || version == UacVersion::V1 && self.has(UAC1_FEEDBACK_FROM_CAPTURE)
        {
            Implicit::Generic
        } else {
            Implicit::Class
        }
    }

    /// What the feedback of the device needs, for a feedback endpoint of
    /// `packet_bytes`.
    pub fn feedback_fix(&self, packet_bytes: usize) -> FeedbackFix {
        if self.has(FEEDBACK_WRAPS) && packet_bytes == 4 {
            FeedbackFix::Tenor
        } else if self.has(FEEDBACK_STICKS) {
            FeedbackFix::Snap
        } else if self.has(FEEDBACK_UNSHIFTED) {
            FeedbackFix::Raw
        } else {
            FeedbackFix::None
        }
    }

    /// Feedback packets to ignore at the start of a stream: Playback
    /// Designs devices send wrong values first.
    pub fn skipped_feedback(&self) -> u32 {
        if self.has(SKIP_EARLY_FEEDBACK) { 4 } else { 0 }
    }

    /// Capture URBs of an implicit feedback source to ignore at the start of
    /// a stream: the M-Audio Fast Track C400 and C600 keep a stable latency
    /// only so.
    pub fn skipped_capture(&self) -> u32 {
        if self.has(SKIP_EARLY_CAPTURE) { 16 } else { 0 }
    }

    /// A capture URB of an implicit feedback source with no data still
    /// sends an OUT URB, at the nominal rate.
    pub fn implicit_silence_on_empty(&self) -> bool {
        self.has(SILENCE_ON_EMPTY_CAPTURE)
    }

    /// A clock that reports itself invalid is asked again, 50 times every
    /// 100 ms: older MOTU interfaces take more than 2 seconds to switch
    /// their rate or clock source.
    pub fn slow_clock_validity(&self) -> bool {
        self.has(CLOCK_SLOW_TO_SETTLE)
    }

    /// The volume range the device should have reported, from the one it
    /// reported (`volume_control_quirks`).
    pub fn volume_range(&self, range: Subrange<i16>) -> Subrange<i16> {
        let mut range = range;
        match (self.vendor, self.product) {
            // Microsoft LifeChat LX-3000.
            (0x045e, 0x070f) => range.res = 192,
            // UDA1321/N101.
            (0x0471, 0x0101 | 0x0104 | 0x0105) | (0x0672, 0x1041) if range.min == -15616 => {
                range.max = -256
            }
            // ESS Technology Asus USB DAC.
            (0x0495, 0x3042) => {
                range.min >>= 8;
                range.max = 0;
                range.res = 1;
            }
            // M-Audio Fast Track C400 and C600.
            (0x0763, 0x2030 | 0x2031) => {
                range.min = 0xb5fb_u16 as i16;
                range.max = 0xfcfe_u16 as i16;
                range.res = 0x0073;
            }
            // C-Media CM102-A+/102S+.
            (0x0d8c, 0x0103) => range.min = -256,
            // PDP Riffmaster for PS4 and PS5: mute below.
            (0x0e6f, 0x024a | 0x0249) => range.min = -2560,
            // Huawei CM-Q3: mute below.
            (0x12d1, 0x3a07) => range.min = -11264,
            // Moondrop JU Jiu: mute below.
            (0x31b2, 0x0111) => range.min = -10880,
            // Moondrop Quark2: mute below.
            (0x3302, 0x12db) => range.min = -14208,
            _ => {}
        }
        range
    }

    /// How the volume control of unit `unit`, with `range` as reported,
    /// maps to dB (`snd_usb_mixer_fu_apply_quirk`).
    pub fn volume_scale(&self, unit: u8, range: Subrange<i16>) -> VolumeScale {
        let (min, max, res) = (range.min, range.max, range.res);
        if self.has(SEGMENTED_VOLUME) && unit == 7 {
            if min == 0 && max == 50 {
                return VolumeScale::Segments(DRAGONFLY);
            }
            if min == 0 && max <= 1000 {
                return VolumeScale::Raw;
            }
        }
        if self.has(LINEAR_VOLUME)
            || self.mv_silicon && !self.has(MIN_VOLUME_MUTES) && (min, max, res) == (0, 4096, 1)
        {
            VolumeScale::Linear
        } else {
            VolumeScale::Db
        }
    }

    /// The lowest value of the volume control mutes.
    pub fn minimum_mutes(&self) -> bool {
        self.has(MIN_VOLUME_MUTES)
    }

    /// The quirks that apply, for diagnostics.
    pub fn descriptions(&self) -> Vec<&'static str> {
        [
            (
                DSD_ON_RAW_DATA,
                "raw data alternate settings carry native DSD",
            ),
            (
                DSD_BY_VENDOR_REQUEST,
                "ITF-USB DSD DAC: native DSD on the last alternate setting, switched by a vendor request",
            ),
            (
                CONTROL_PAUSE_20MS | CONTROL_PAUSE_6MS | CONTROL_PAUSE_2MS,
                "pause after every control request",
            ),
            (
                ALT_PAUSE_50MS,
                "50 ms after every alternate setting selected",
            ),
            (
                ALT_BEFORE_RATE,
                "alternate setting selected before the rate",
            ),
            (NO_RATE_READBACK, "the rate is not read back"),
            (KEEP_CLOCK_SELECTOR, "the clock selector is not set again"),
            (
                RATE_WITHOUT_VALID_CLOCK,
                "fixed rates without a valid clock source",
            ),
            (
                CHECK_VALID_ALTS,
                "rates checked against the valid alternate settings",
            ),
            (SINGLE_RATE_UNSET, "a single rate is not set"),
            (
                ALTS_UNTOUCHED_AT_OPEN,
                "interfaces left as found at the open",
            ),
            (
                SWAPPED_RATE_FAMILIES,
                "the 44.1 and 48 kHz families swapped",
            ),
            (LENGTH_PREFIX, "packets start with their length"),
            (
                FEEDBACK_FROM_NEXT_CAPTURE,
                "implicit feedback from the capture interface next to the playback one",
            ),
            (NO_IMPLICIT_FEEDBACK, "no implicit feedback"),
            (MIN_VOLUME_MUTES, "the lowest volume mutes"),
            (LINEAR_VOLUME, "linear volume control"),
        ]
        .into_iter()
        .filter(|(need, _)| self.has(*need))
        .map(|(_, text)| text)
        .collect()
    }
}

/// The needs of every rule that covers a device.
fn needs_of(vendor: u16, product: u16, manufacturer: Option<&str>) -> Needs {
    RULES
        .iter()
        .filter(|rule| rule.covers(vendor, product, manufacturer))
        .fold(0, |needs, rule| needs | rule.needs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_rules_apply_to_every_product() {
        assert!(Quirks::lookup(0x2fc6, 0x6013, 0x0201, None, None).raw_data_dsd());
        assert_eq!(
            Quirks::lookup(0x0644, 0x1234, 0, None, None).interface_delay(),
            Duration::from_millis(50)
        );
    }

    #[test]
    fn products_left_out_of_the_vendor_rule_keep_their_own_needs() {
        let moonriver = Quirks::lookup(0x2fc6, 0xf06b, 0x0100, None, None);
        assert!(!moonriver.raw_data_dsd());
        assert_eq!(moonriver.control_delay(), Duration::from_millis(20));
        assert!(Quirks::lookup(0x152a, 0x85dd, 0, None, None).raw_data_dsd());
        assert!(!Quirks::lookup(0x152a, 0x880a, 0, None, None).raw_data_dsd());
        assert!(!Quirks::lookup(0x2772, 0x0502, 0, None, None).raw_data_dsd());
    }

    #[test]
    fn dsd_alternate_settings() {
        let hegel = Quirks::lookup(0x0d8c, 0x0316, 0, None, None);
        assert_eq!(
            hegel.native_dsd(3, 3).map(|dsd| dsd.word),
            Some(DsdWord::U32Be)
        );
        assert_eq!(hegel.native_dsd(2, 3), None);
        let amanero =
            |release| Quirks::lookup(0x16d0, 0x071a, release, None, None).native_dsd(2, 2);
        assert_eq!(amanero(0x0199).map(|dsd| dsd.word), Some(DsdWord::U32Le));
        assert_eq!(amanero(0x0203).map(|dsd| dsd.word), Some(DsdWord::U32Be));
        assert_eq!(amanero(0x0100), None);
        let teac = Quirks::lookup(0x0644, 0x8043, 0, None, None);
        assert_eq!(
            teac.native_dsd(3, 3).map(|dsd| dsd.word),
            Some(DsdWord::U32Be)
        );
        assert!(
            Quirks::lookup(0x23ba, 0x0100, 0, None, None)
                .native_dsd(2, 3)
                .unwrap()
                .bit_reversed
        );
    }

    #[test]
    fn unknown_devices_follow_the_class() {
        let unknown = Quirks::lookup(0x1234, 0x5678, 0, None, None);
        assert!(unknown.descriptions().is_empty());
        assert_eq!(unknown.implicit(UacVersion::V2), Implicit::Class);
        assert!(Quirks::lookup(0x2522, 0x0007, 0, None, None).interface_first());
    }
}
