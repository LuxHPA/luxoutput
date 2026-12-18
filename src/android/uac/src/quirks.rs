// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Devices that need handling the USB Audio Class does not describe, as the
//! Linux `snd-usb-audio` driver lists them (`quirks.c`, `implicit.c`,
//! `endpoint.c`, `clock.c` and `mixer.c` of `sound/usb`).
//!
//! The flags table follows `quirk_flags_table` of Linux entry by entry, in
//! its order: the first entry that matches the device decides, so a product
//! entry before the entry of its vendor replaces the flags of the vendor.
//! The flags of Linux that concern capture, the mixer interface of ALSA or
//! the power management of the kernel stay in the table, as Linux has them,
//! and have no effect here. These playback flags have no effect either:
//!
//! - `PLAYBACK_FIRST`: with implicit feedback the stream submits its OUT
//!   URBs before the capture ones, at the rate in use until the capture
//!   packets tell it, for every device;
//! - `FORCE_IFACE_RESET`: every stream selects its alternate setting
//!   again;
//! - `ALIGN_TRANSFER` and `PLAYBACK_URB_FIXUP`, which fix up the URBs of
//!   ALSA periods.

use std::time::Duration;

use luxoutput_pack::DsdWord;

use crate::audio::{StreamingAlt, Uac1Rates, UacVersion};
use crate::control::Subrange;

const NONE: u64 = 0;
const GET_SAMPLE_RATE: u64 = 1 << 0;
const SHARE_MEDIA_DEVICE: u64 = 1 << 1;
const ALIGN_TRANSFER: u64 = 1 << 2;
const TX_LENGTH: u64 = 1 << 3;
const PLAYBACK_FIRST: u64 = 1 << 4;
const SKIP_CLOCK_SELECTOR: u64 = 1 << 5;
const IGNORE_CLOCK_SOURCE: u64 = 1 << 6;
const ITF_USB_DSD_DAC: u64 = 1 << 7;
const CTL_MSG_DELAY: u64 = 1 << 8;
const CTL_MSG_DELAY_1M: u64 = 1 << 9;
const CTL_MSG_DELAY_5M: u64 = 1 << 10;
const IFACE_DELAY: u64 = 1 << 11;
const VALIDATE_RATES: u64 = 1 << 12;
const DISABLE_AUTOSUSPEND: u64 = 1 << 13;
const IGNORE_CTL_ERROR: u64 = 1 << 14;
const DSD_RAW: u64 = 1 << 15;
const SET_IFACE_FIRST: u64 = 1 << 16;
const GENERIC_IMPLICIT_FB: u64 = 1 << 17;
const SKIP_IMPLICIT_FB: u64 = 1 << 18;
const IFACE_SKIP_CLOSE: u64 = 1 << 19;
const FORCE_IFACE_RESET: u64 = 1 << 20;
const FIXED_RATE: u64 = 1 << 21;
const MIC_RES_16: u64 = 1 << 22;
const MIC_RES_384: u64 = 1 << 23;
const MIXER_PLAYBACK_MIN_MUTE: u64 = 1 << 24;
const MIXER_CAPTURE_MIN_MUTE: u64 = 1 << 25;
const SKIP_IFACE_SETUP: u64 = 1 << 26;
const MIXER_PLAYBACK_LINEAR_VOL: u64 = 1 << 27;
const MIXER_CAPTURE_LINEAR_VOL: u64 = 1 << 28;
const IFB_SILENCE_ON_EMPTY: u64 = 1 << 29;
const MIXER_GET_CUR_OK: u64 = 1 << 30;
const PLAYBACK_URB_FIXUP: u64 = 1 << 31;
const ALWAYS_SET_RATE: u64 = 1 << 32;
const SWAP_RATES: u64 = 1 << 33;

/// `quirk_flags_table` of Linux: vendor, product (none for every product of
/// the vendor), the manufacturer string the entry asks for, matched whole,
/// and flags.
const FLAGS: &[(u16, Option<u16>, Option<&str>, u64)] = &[
    (
        0x05ac,
        Some(0x110b),
        Some("JKY Technology"),
        FORCE_IFACE_RESET | IFACE_DELAY,
    ),
    (0x001f, Some(0x0b21), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x001f, Some(0x0b23), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x0020, Some(0x0b21), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x0124, Some(0x0c21), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x0124, Some(0x0c36), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x03f0, Some(0x0c56), None, FIXED_RATE),
    (0x03f0, Some(0x654a), None, GET_SAMPLE_RATE | MIC_RES_16),
    (0x041e, Some(0x3000), None, IGNORE_CTL_ERROR),
    (0x041e, Some(0x324d), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x041e, Some(0x4080), None, GET_SAMPLE_RATE),
    (
        0x045e,
        Some(0x083c),
        None,
        GET_SAMPLE_RATE | CTL_MSG_DELAY | DISABLE_AUTOSUSPEND,
    ),
    (0x045e, Some(0x070f), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x046d, Some(0x0802), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x0807), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x0808), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x0809), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x0819), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x081b), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x081d), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x0825), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x0826), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (
        0x046d,
        Some(0x084c),
        None,
        GET_SAMPLE_RATE | CTL_MSG_DELAY_1M,
    ),
    (0x046d, Some(0x08ca), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (0x046d, Some(0x08e5), None, GET_SAMPLE_RATE),
    (0x046d, Some(0x094c), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (
        0x046d,
        Some(0x0991),
        None,
        CTL_MSG_DELAY_1M | IGNORE_CTL_ERROR | MIC_RES_384,
    ),
    (0x046d, Some(0x09a2), None, CTL_MSG_DELAY_1M | MIC_RES_384),
    (
        0x046d,
        Some(0x09a4),
        None,
        CTL_MSG_DELAY_1M | IGNORE_CTL_ERROR,
    ),
    (
        0x046d,
        Some(0x0a8f),
        None,
        CTL_MSG_DELAY_1M | MIXER_PLAYBACK_MIN_MUTE,
    ),
    (
        0x046d,
        Some(0x0aba),
        None,
        MIXER_GET_CUR_OK | MIXER_PLAYBACK_MIN_MUTE,
    ),
    (
        0x046d,
        Some(0x0af7),
        None,
        CTL_MSG_DELAY_1M | SKIP_IFACE_SETUP | IFACE_DELAY,
    ),
    (0x0499, Some(0x1506), None, GENERIC_IMPLICIT_FB),
    (0x0499, Some(0x1509), None, GENERIC_IMPLICIT_FB),
    (0x0499, Some(0x1516), None, GENERIC_IMPLICIT_FB),
    (0x0499, Some(0x1764), None, ALWAYS_SET_RATE),
    (0x0499, Some(0x1773), None, ALWAYS_SET_RATE),
    (0x0499, Some(0x3108), None, GET_SAMPLE_RATE),
    (0x04d8, Some(0xfeea), None, GET_SAMPLE_RATE),
    (
        0x04e8,
        Some(0xa051),
        None,
        SKIP_CLOCK_SELECTOR | CTL_MSG_DELAY_5M,
    ),
    (0x0525, Some(0xa4ad), None, IFACE_SKIP_CLOSE),
    (0x054c, Some(0x0b8c), None, SET_IFACE_FIRST),
    (0x0556, Some(0x0014), None, GET_SAMPLE_RATE),
    (0x0572, Some(0x1b08), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x0572, Some(0x1b09), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x05a3, Some(0x9420), None, GET_SAMPLE_RATE),
    (0x05a7, Some(0x1020), None, GET_SAMPLE_RATE),
    (0x05e1, Some(0x0408), None, ALIGN_TRANSFER),
    (
        0x05e1,
        Some(0x0480),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x05fc,
        Some(0x0231),
        None,
        MIXER_PLAYBACK_LINEAR_VOL | MIXER_CAPTURE_LINEAR_VOL | GET_SAMPLE_RATE,
    ),
    (0x0624, Some(0x3d3f), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (
        0x0644,
        Some(0x8043),
        None,
        ITF_USB_DSD_DAC | CTL_MSG_DELAY | IFACE_DELAY,
    ),
    (
        0x0644,
        Some(0x8044),
        None,
        ITF_USB_DSD_DAC | CTL_MSG_DELAY | IFACE_DELAY | FORCE_IFACE_RESET,
    ),
    (
        0x0644,
        Some(0x8047),
        None,
        CTL_MSG_DELAY | IFACE_DELAY | FORCE_IFACE_RESET,
    ),
    (
        0x0644,
        Some(0x804a),
        None,
        ITF_USB_DSD_DAC | CTL_MSG_DELAY | IFACE_DELAY,
    ),
    (0x0644, Some(0x805f), None, FORCE_IFACE_RESET),
    (
        0x0644,
        Some(0x806b),
        None,
        ITF_USB_DSD_DAC | CTL_MSG_DELAY | IFACE_DELAY | FORCE_IFACE_RESET,
    ),
    (
        0x0644,
        Some(0x807d),
        None,
        ITF_USB_DSD_DAC | CTL_MSG_DELAY | IFACE_DELAY | FORCE_IFACE_RESET,
    ),
    (
        0x0644,
        Some(0x806c),
        None,
        ITF_USB_DSD_DAC | CTL_MSG_DELAY | IFACE_DELAY | FORCE_IFACE_RESET,
    ),
    (0x0661, Some(0x0883), None, DSD_RAW),
    (
        0x0666,
        Some(0x0880),
        None,
        FORCE_IFACE_RESET | IFACE_DELAY | CTL_MSG_DELAY_5M,
    ),
    (0x06f8, Some(0xb000), None, IGNORE_CTL_ERROR),
    (0x06f8, Some(0xd002), None, IGNORE_CTL_ERROR),
    (0x0711, Some(0x5800), None, GET_SAMPLE_RATE),
    (0x074d, Some(0x3553), None, GET_SAMPLE_RATE),
    (0x0763, Some(0x2030), None, GENERIC_IMPLICIT_FB),
    (0x0763, Some(0x2031), None, GENERIC_IMPLICIT_FB),
    (0x0763, Some(0x2080), None, GENERIC_IMPLICIT_FB),
    (0x0763, Some(0x2081), None, GENERIC_IMPLICIT_FB),
    (
        0x0763,
        Some(0x2084),
        None,
        GET_SAMPLE_RATE | DISABLE_AUTOSUSPEND,
    ),
    (0x07fd, Some(0x000b), None, CTL_MSG_DELAY_1M),
    (0x08bb, Some(0x2702), None, IGNORE_CTL_ERROR),
    (0x0951, Some(0x16ad), None, CTL_MSG_DELAY_1M),
    (0x0a73, Some(0x003a), None, ALWAYS_SET_RATE),
    (0x0b05, Some(0x1826), None, DISABLE_AUTOSUSPEND),
    (0x0b05, Some(0x1827), None, DISABLE_AUTOSUSPEND),
    (0x0b05, Some(0x18a6), None, MIXER_CAPTURE_MIN_MUTE),
    (0x0b0e, Some(0x0349), None, CTL_MSG_DELAY_1M),
    (
        0x0bda,
        Some(0x498a),
        None,
        MIXER_PLAYBACK_MIN_MUTE | MIXER_CAPTURE_MIN_MUTE,
    ),
    (0x0bda, Some(0x8808), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x0c45, Some(0x6340), None, GET_SAMPLE_RATE),
    (0x0c45, Some(0x636b), None, GET_SAMPLE_RATE),
    (0x0d8c, Some(0x000c), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x0d8c, Some(0x0012), None, MIXER_PLAYBACK_MIN_MUTE),
    (
        0x0d8c,
        Some(0x0014),
        None,
        CTL_MSG_DELAY_1M | MIXER_PLAYBACK_MIN_MUTE,
    ),
    (0x0d8c, Some(0x0102), None, GET_SAMPLE_RATE),
    (0x0db0, Some(0xa073), None, SKIP_IFACE_SETUP),
    (
        0x0e0b,
        Some(0xfa01),
        None,
        GET_SAMPLE_RATE | MIXER_PLAYBACK_MIN_MUTE,
    ),
    (0x0ecb, Some(0x205c), None, FIXED_RATE),
    (0x0ecb, Some(0x2125), None, FIXED_RATE),
    (0x0ecb, Some(0x2069), None, FIXED_RATE),
    (
        0x0fd9,
        Some(0x0008),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (0x0fd9, Some(0x0070), None, GENERIC_IMPLICIT_FB),
    (0x0fd9, Some(0x00a6), None, GENERIC_IMPLICIT_FB),
    (0x1038, Some(0x1294), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x1101, Some(0x0003), None, GET_SAMPLE_RATE),
    (0x1237, Some(0x17b8), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (
        0x12d1,
        Some(0x3a07),
        None,
        MIXER_PLAYBACK_MIN_MUTE | MIXER_CAPTURE_MIN_MUTE | FORCE_IFACE_RESET | IFACE_DELAY,
    ),
    (0x1224, Some(0x2a25), None, GET_SAMPLE_RATE | MIC_RES_16),
    (0x1395, Some(0x740a), None, GET_SAMPLE_RATE),
    (
        0x1397,
        Some(0x0507),
        None,
        PLAYBACK_FIRST | GENERIC_IMPLICIT_FB,
    ),
    (
        0x1397,
        Some(0x0508),
        None,
        PLAYBACK_FIRST | GENERIC_IMPLICIT_FB,
    ),
    (
        0x1397,
        Some(0x0509),
        None,
        PLAYBACK_FIRST | GENERIC_IMPLICIT_FB,
    ),
    (0x1397, Some(0x050c), None, IFB_SILENCE_ON_EMPTY),
    (
        0x1397,
        Some(0x0510),
        None,
        PLAYBACK_FIRST | GENERIC_IMPLICIT_FB,
    ),
    (0x13e5, Some(0x0001), None, IGNORE_CTL_ERROR),
    (
        0x152a,
        Some(0x85dd),
        None,
        DSD_RAW | DISABLE_AUTOSUSPEND | SKIP_IFACE_SETUP,
    ),
    (0x152a, Some(0x880a), None, NONE),
    (0x1532, Some(0x055e), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x154e, Some(0x1002), None, ITF_USB_DSD_DAC | CTL_MSG_DELAY),
    (0x154e, Some(0x1003), None, ITF_USB_DSD_DAC | CTL_MSG_DELAY),
    (0x154e, Some(0x3005), None, ITF_USB_DSD_DAC | CTL_MSG_DELAY),
    (0x154e, Some(0x3006), None, ITF_USB_DSD_DAC | CTL_MSG_DELAY),
    (0x154e, Some(0x300b), None, DSD_RAW),
    (0x154e, Some(0x500e), None, IGNORE_CLOCK_SOURCE),
    (0x1686, Some(0x00dd), None, TX_LENGTH | CTL_MSG_DELAY_1M),
    (0x16d0, Some(0x0ab1), None, DSD_RAW),
    (0x16d0, Some(0xeca1), None, DSD_RAW),
    (0x17aa, Some(0x1046), None, DISABLE_AUTOSUSPEND),
    (0x17aa, Some(0x104d), None, DISABLE_AUTOSUSPEND),
    (0x17ef, Some(0x3083), None, GET_SAMPLE_RATE),
    (0x1852, Some(0x5062), None, ITF_USB_DSD_DAC | CTL_MSG_DELAY),
    (0x1852, Some(0x5065), None, ITF_USB_DSD_DAC | CTL_MSG_DELAY),
    (0x1901, Some(0x0191), None, GET_SAMPLE_RATE),
    (0x194f, Some(0x0301), None, GET_SAMPLE_RATE),
    (0x19f7, Some(0x0003), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x19f7, Some(0x0035), None, GET_SAMPLE_RATE),
    (0x1bcf, Some(0x2281), None, GET_SAMPLE_RATE | MIC_RES_16),
    (0x1bcf, Some(0x2283), None, GET_SAMPLE_RATE | MIC_RES_16),
    (0x1e0b, Some(0xd01e), None, PLAYBACK_URB_FIXUP),
    (0x1ff7, Some(0x0f81), None, GET_SAMPLE_RATE),
    (
        0x2040,
        Some(0x7200),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7201),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7210),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7211),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7213),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7217),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x721b),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x721e),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x721f),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7240),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7260),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7270),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7280),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (
        0x2040,
        Some(0x7281),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (0x20b1, Some(0x2009), None, SKIP_IMPLICIT_FB | DSD_RAW),
    (
        0x2040,
        Some(0x8200),
        None,
        SHARE_MEDIA_DEVICE | ALIGN_TRANSFER,
    ),
    (0x21b4, Some(0x0081), None, GET_SAMPLE_RATE),
    (0x21b4, Some(0x0230), None, DSD_RAW),
    (0x21b4, Some(0x0232), None, DSD_RAW),
    (0x22e8, Some(0xca10), None, DSD_RAW),
    (0x2522, Some(0x0007), None, SET_IFACE_FIRST),
    (0x25aa, Some(0x600b), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x262a, Some(0x0001), None, DSD_RAW),
    (0x262a, Some(0x9302), None, DSD_RAW),
    (0x262a, Some(0x1a0b), None, DSD_RAW),
    (0x2772, Some(0x0502), None, NONE),
    (0x2912, Some(0x30c8), None, GET_SAMPLE_RATE),
    (
        0x2a70,
        Some(0x1881),
        None,
        MIXER_PLAYBACK_MIN_MUTE | MIXER_CAPTURE_MIN_MUTE,
    ),
    (0x2b53, Some(0x0023), None, GENERIC_IMPLICIT_FB),
    (0x2b53, Some(0x0024), None, GENERIC_IMPLICIT_FB),
    (0x2b53, Some(0x0031), None, GENERIC_IMPLICIT_FB),
    (
        0x2b73,
        Some(0x0047),
        None,
        PLAYBACK_FIRST | GENERIC_IMPLICIT_FB,
    ),
    (0x2bdf, Some(0x0280), None, CTL_MSG_DELAY_1M),
    (0x2d95, Some(0x8011), None, CTL_MSG_DELAY_1M),
    (0x2d95, Some(0x8021), None, CTL_MSG_DELAY_1M),
    (0x2d99, Some(0x0026), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x2fc6, Some(0xf06b), None, CTL_MSG_DELAY),
    (0x2fc6, Some(0xf0b5), None, CTL_MSG_DELAY_1M),
    (0x2fc6, Some(0xf0b7), None, CTL_MSG_DELAY_1M),
    (0x30be, Some(0x0101), None, IGNORE_CTL_ERROR),
    (0x3255, Some(0x0000), None, ITF_USB_DSD_DAC | CTL_MSG_DELAY),
    (0x32bb, Some(0x0004), None, DSD_RAW),
    (0x3302, Some(0x17c2), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x3302, Some(0x39c3), None, DSD_RAW),
    (0x339b, Some(0x3a07), None, MIXER_PLAYBACK_MIN_MUTE),
    (0x3443, Some(0x930d), None, GET_SAMPLE_RATE | MIC_RES_16),
    (0x35d8, Some(0x011d), None, DSD_RAW),
    (0x36f9, Some(0xc009), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x3703, Some(0x2000), None, SWAP_RATES),
    (0x3c20, Some(0x3d21), None, FORCE_IFACE_RESET | IFACE_DELAY),
    (0x413c, Some(0xa506), None, GET_SAMPLE_RATE),
    (0x534d, Some(0x0021), None, ALIGN_TRANSFER),
    (0x534d, Some(0x2109), None, ALIGN_TRANSFER),
    (0x84ef, Some(0x002a), None, GENERIC_IMPLICIT_FB),
    (
        0x84ef,
        Some(0x0082),
        None,
        MIXER_PLAYBACK_LINEAR_VOL | MIXER_CAPTURE_LINEAR_VOL,
    ),
    (0x1235, None, Some("MV-SILICON"), NONE),
    (0x045e, None, None, GET_SAMPLE_RATE),
    (0x046d, None, None, CTL_MSG_DELAY_1M),
    (0x047f, None, None, GET_SAMPLE_RATE | CTL_MSG_DELAY),
    (0x0644, None, None, CTL_MSG_DELAY | IFACE_DELAY),
    (0x07fd, None, None, VALIDATE_RATES),
    (0x1235, Some(0x8006), None, NONE),
    (0x1235, Some(0x800a), None, NONE),
    (0x1235, Some(0x800c), None, NONE),
    (0x1235, Some(0x8016), None, NONE),
    (0x1235, Some(0x801c), None, NONE),
    (0x1235, None, None, SKIP_CLOCK_SELECTOR | SKIP_IFACE_SETUP),
    (0x1511, None, None, DSD_RAW),
    (0x152a, None, None, DSD_RAW),
    (0x18d1, None, None, DSD_RAW),
    (0x1de7, None, None, GET_SAMPLE_RATE),
    (0x20b1, None, None, DSD_RAW),
    (0x21ed, None, None, DSD_RAW),
    (0x22d9, None, None, DSD_RAW),
    (0x23ba, None, None, CTL_MSG_DELAY | IFACE_DELAY | DSD_RAW),
    (0x25ce, None, None, DSD_RAW),
    (0x2622, None, None, DSD_RAW),
    (0x2708, None, None, IGNORE_CTL_ERROR),
    (0x2772, None, None, DSD_RAW),
    (0x278b, None, None, DSD_RAW),
    (0x292b, None, None, DSD_RAW),
    (0x2972, None, None, DSD_RAW),
    (0x2ab6, None, None, DSD_RAW),
    (0x2afd, None, None, DSD_RAW),
    (0x2d87, None, None, DSD_RAW),
    (0x2fc6, None, None, DSD_RAW),
    (0x3336, None, None, DSD_RAW),
    (0x3353, None, None, DSD_RAW),
    (0x35f4, None, None, DSD_RAW),
    (0x3842, None, None, DSD_RAW),
    (0xc502, None, None, DSD_RAW),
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

/// The DragonFly 0..50 variant, hardware 1.2, from Linux.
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
    flags: u64,
    /// The manufacturer string starts with `MV-SILICON`.
    mv_silicon: bool,
    /// The product string starts with `ToneX`.
    tonex: bool,
    /// The manufacturer string contains `Shanling`.
    shanling: bool,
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
        let flags = FLAGS
            .iter()
            .find(|(id, entry, name, _)| {
                *id == vendor
                    && entry.is_none_or(|entry| entry == product)
                    && name.is_none_or(|name| manufacturer.unwrap_or_default() == name)
            })
            .map_or(NONE, |(.., flags)| *flags);
        Quirks {
            vendor,
            product,
            release,
            flags,
            mv_silicon: manufacturer.is_some_and(|name| name.starts_with("MV-SILICON")),
            tonex: product_name.is_some_and(|name| name.starts_with("ToneX")),
            shanling: manufacturer.is_some_and(|name| name.contains("Shanling")),
        }
    }

    /// Whether a USB device with an audio interface is not a DAC, and is not
    /// offered as an output; `attached` holds the ids of every device
    /// attached.
    pub fn excluded(vendor: u16, product: u16, attached: &[(u16, u16)]) -> bool {
        match (vendor, product) {
            (0x05c6, 0x960b | 0x9605) | (0x05e1, 0x202a) => false,
            (0x05c6 | 0x1058 | 0x152d | 0x3206 | 0x0480 | 0x093a | 0x0bc2 | 0x05e1 | 0x0a5c, _)
            | (0x046d, 0xc52b | 0xc52f)
            | (0x1a86, 0x7523)
            | (0xa604, 0x0715)
            | (0x1997, 0x9267)
            | (0x174c, 0x55aa) => true,
            // The audio of a dock, when its other device is attached.
            (0x08bb, _) => attached.contains(&(0x1519, 0x0443)),
            _ => false,
        }
    }

    /// The device fails to start when its manufacturer string cannot be
    /// read.
    pub fn requires_manufacturer(&self) -> bool {
        self.is(0x20b1, 0x3008)
    }

    /// The device is opened once more when its probe fails.
    pub fn retries_open(&self) -> bool {
        self.is(0x2466, 0x0003)
    }

    /// Alternate settings the device does not play right, taken as absent.
    pub fn skips_alt(&self, version: UacVersion, alt: &StreamingAlt) -> bool {
        let uac2 = version == UacVersion::V2;
        match (self.vendor, self.product) {
            (0x041e, 0x30d7) => alt.interface == 2,
            (0x3302, _) => uac2 && matches!(alt.alt_setting, 7 | 8),
            (0x1963, _) => uac2 && alt.bits == 16 && alt.subslot == 3,
            (0x1686, 0xf02c) => uac2 && alt.bits == 16,
            _ => false,
        }
    }

    /// Corrects what a USB Audio 1.0 alternate setting declares wrongly: a
    /// resolution that is 24 bits, a sampling frequency control the
    /// endpoint has, and samples that are big-endian (the M-Audio Fast
    /// Track Pro in its configuration 2, as Linux).
    pub fn fix_alt(&self, version: UacVersion, alt: &mut StreamingAlt) {
        if version != UacVersion::V1 {
            return;
        }
        if self.is(0x1686, 0x05e5) && alt.subslot == 3 {
            alt.bits = 24;
        }
        if self.is(0x0763, 0x2012)
            && matches!(alt.alt_setting, 2 | 3 | 5 | 6)
            && matches!(alt.subslot, 2 | 3)
        {
            alt.big_endian = true;
        }
        let rate_control = matches!(
            (self.vendor, self.product),
            (0x2e50, 0x0006)
                | (0x0a12, 0x4003..=0x4007 | 0x1004 | 0x1244 | 0x4908)
                | (0x32bb, 0x0082)
                | (0x041e, 0x312b | 0x3130)
                | (0x2d99, 0xe058)
                | (0x3542 | 0x1686 | 0x2ab6 | 0xe5b7, _)
        ) || self.vendor == 0x19b5 && self.product > 0x0024
            || self.vendor == 0x0cd4 && self.product >= 0x101e;
        if rate_control {
            alt.rate_control = true;
        }
    }

    /// The Feature Units have no volume control the device takes: their
    /// volumes are left as found.
    pub fn skips_volume_controls(&self) -> bool {
        self.is(0x16d0, 0x09dd) || self.is(0x1852, 0x50d2)
    }

    /// The device answers no read of its volume: the volume is the level
    /// last written.
    pub fn volume_unreadable(&self) -> bool {
        self.is(0x262a, 0x1560)
    }

    /// Without a clock selector, every terminal runs on the first clock
    /// source.
    pub fn first_clock_source(&self) -> bool {
        self.vendor == 0x041e
    }

    /// The input a clock selector is set to, whatever the validity of the
    /// clock sources.
    pub fn clock_input(&self) -> Option<u8> {
        (self.is(0x2752, 0x0016) || self.is(0x041e, 0x3256)).then_some(1)
    }

    /// Before an alternate setting is selected, its interface goes to
    /// alternate setting 0.
    pub fn idle_before_alt(&self) -> bool {
        self.vendor == 0x2a45
    }

    /// The highest DSD multiple, 64 for DSD64, the device plays as native
    /// DSD: Hegel DACs stop at DSD128 or DSD64.
    pub fn native_dsd_multiple(&self) -> Option<u32> {
        match (self.vendor, self.product) {
            (0x0d8c, 0x0062) => Some(128),
            (0x0d8c, 0x0316) => Some(64),
            _ => None,
        }
    }

    /// The configuration the device must run in: the M-Audio Fast Track Pro
    /// plays 24-bit audio in its configuration 2 only.
    pub fn configuration(&self) -> Option<u8> {
        self.is(0x0763, 0x2012).then_some(2)
    }

    /// DoP is played on 24-bit samples only.
    pub fn dop_24_bit(&self) -> bool {
        self.vendor == 0x2a45 || self.is(0x2b89, 0x012a)
    }

    /// The silence a stream plays before the audio, when `asked` is what
    /// the configuration asks: devices that drop the start of a stream need
    /// some.
    pub fn warm_up(&self, asked: Duration) -> Duration {
        if self.vendor == 0x0495 && asked.is_zero() {
            Duration::from_millis(500)
        } else {
            asked
        }
    }

    /// The rates of a playback alternate setting, `rates` as the device
    /// reports them, for the devices that report rates they do not play.
    pub fn playback_rates(&self, rates: Vec<u32>) -> Vec<u32> {
        match (self.vendor, self.product) {
            (0x0a12, 0x1243) | (0x2466, 0x8003) => vec![48000],
            (0x0d8c, 0x0103) => vec![44100],
            (0x0763, 0x2031) => vec![44100, 48000, 88200, 96000],
            (0x20b1, 0x302e) if !self.shanling => {
                rates.into_iter().filter(|rate| *rate <= 192000).collect()
            }
            _ => rates,
        }
    }

    fn has(&self, flag: u64) -> bool {
        self.flags & flag != 0
    }

    fn is(&self, vendor: u16, product: u16) -> bool {
        self.vendor == vendor && self.product == product
    }

    /// Raw data alternate settings carry native DSD in 32-bit big-endian
    /// words.
    pub fn raw_data_dsd(&self) -> bool {
        self.has(DSD_RAW)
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
        if self.vendor == 0x23ba && self.product < 0x0110 {
            // Playback Designs: alt 1 is DoP, which the class covers.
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
        let alt2 = [
            (0x139f, 0x5504), // Nagra DAC
            (0x20b1, 0x3089), // Mola-Mola DAC
            (0x2522, 0x0007), // LH Labs Geek Out 1V5
            (0x2522, 0x0009), // LH Labs Geek Pulse X Infinity 2V0
            (0x2522, 0x0012), // LH Labs VI DAC Infinity
            (0x2772, 0x0230), // Pro-Ject Pre Box S2 Digital
            (0x16d0, 0x0a23),
        ];
        let alt3 = [
            (0x0d8c, 0x0316), // Hegel HD12 DSD
            (0x10cb, 0x0103), // The Bit Opus #3
            (0x16d0, 0x06b2), // NuPrime DAC-10
            (0x16d0, 0x06b4), // NuPrime Audio HD-AVP/AVA
            (0x16d0, 0x0733), // Furutech ADL Stratos
            (0x16d0, 0x09d8), // NuPrime IDA-8
            (0x16d0, 0x09db), // NuPrime Audio DAC-9
            (0x16d0, 0x09dd), // Encore mDSD
            (0x16d0, 0x0ab1), // PureAudio APA DAC
            (0x16d0, 0xeca1), // PureAudio Lotus DAC5, DAC5 SE, DAC5 Pro
            (0x1db5, 0x0003), // Bryston BDA3
            (0x20a0, 0x4143), // WaveIO USB Audio 2.0
            (0x22e1, 0xca01), // HDTA Serenade DSD
            (0x249c, 0x9326), // M2Tech Young MkIII
            (0x2616, 0x0106), // PS Audio NuWave DAC
            (0x2622, 0x0041), // Audiolab M-DAC+
            (0x2622, 0x0061), // LEAK Stereo 230
            (0x278b, 0x5100), // Rotel RC-1590
            (0x27f7, 0x3002), // W4S DAC-2v2SE
            (0x29a2, 0x0086), // Mutec MC3+ USB
            (0x6b42, 0x0042), // MSB Technology
        ];
        let id = (self.vendor, self.product);
        if alt2.contains(&id) {
            return (alt_setting == 2).then(|| native(DsdWord::U32Be)).flatten();
        }
        if alt3.contains(&id) {
            return (alt_setting == 3).then(|| native(DsdWord::U32Be)).flatten();
        }
        if self.is(0x16d0, 0x071a) {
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
        self.has(ITF_USB_DSD_DAC)
    }

    /// Pause after every class-specific control request: 20 ms, or 1 to 2
    /// and 5 to 6 ms for the shorter flags, of which the longer end.
    pub fn control_delay(&self) -> Duration {
        Duration::from_millis(if self.has(CTL_MSG_DELAY) {
            20
        } else if self.has(CTL_MSG_DELAY_5M) {
            6
        } else if self.has(CTL_MSG_DELAY_1M) {
            2
        } else {
            0
        })
    }

    /// Pause after every alternate setting selected.
    pub fn interface_delay(&self) -> Duration {
        Duration::from_millis(if self.has(IFACE_DELAY) { 50 } else { 0 })
    }

    /// The device runs at full speed, whatever it is taken to run at.
    pub fn full_speed_only(&self) -> bool {
        self.vendor == 0x21b4
    }

    /// The bus speed the device runs at, high speed or not, when it is known
    /// and the kernel does not report it; `usb_version` is its `bcdUSB`.
    pub fn high_speed(&self, usb_version: u16) -> Option<bool> {
        const FULL: &[(u16, u16)] = &[(0x291a, 0x8178), (0x05ac, 0x110a), (0x04e8, 0xa051)];
        const HIGH: &[(u16, u16)] = &[
            (0x0d8c, 0x0158),
            (0x0944, 0x0210),
            (0x0bb4, 0x03e0),
            (0x1935, 0x1036),
            (0x0582, 0x0130),
            (0x0582, 0x01d6),
            (0x0582, 0x01d8),
            (0x0582, 0x0221),
            (0x041e, 0x3256),
            (0x0499, 0x150a),
            (0x1fc9, 0x8260),
            (0x1fc9, 0x81dc),
        ];
        let id = (self.vendor, self.product);
        if FULL.contains(&id) {
            Some(false)
        } else if HIGH.contains(&id)
            || (matches!(id, (0x18d1, 0x5034 | 0x5025)) && usb_version == 0x0200)
        {
            Some(true)
        } else {
            None
        }
    }

    /// The device runs at high speed when it has a single rate.
    pub fn high_speed_on_one_rate(&self) -> bool {
        self.is(0x22e1, 0xe202)
    }

    /// Whether the interfaces of a stream go idle when it ends, freeing the
    /// bus bandwidth they hold, when `asked` says whether they should: some
    /// devices need it, others break with it.
    pub fn release_bandwidth(&self, asked: bool) -> bool {
        const NEEDED: &[(u16, u16)] = &[
            (0x04e8, 0xa051),
            (0x04e8, 0xa061),
            (0x08e4, 0x0165),
            (0x0bda, 0x492f),
            (0x0bda, 0x4b95),
            (0x0bda, 0x4ba6),
            (0x0bda, 0x4c07),
            (0x152a, 0x86ef),
            (0x152a, 0x880c),
            (0x20b1, 0x301f),
            (0x22e1, 0xe203),
            (0x22e1, 0xf009),
            (0x262a, 0x187a),
            (0x262a, 0x9302),
            (0x2fc6, 0xf010),
            (0x30be, 0x1014),
            (0x30be, 0x1015),
            (0x32bb, 0x00c0),
        ];
        if self.has(IFACE_SKIP_CLOSE) {
            false
        } else if self.vendor == 0x1963 {
            self.product == 0x00d5 || self.tonex
        } else {
            asked
                || self.vendor == 0x0495
                || (self.vendor == 0x2972 && matches!(self.product, 0x37..=0x40 | 0x44..=0x47))
                || NEEDED.contains(&(self.vendor, self.product))
        }
    }

    /// Select the alternate setting before setting the sample rate, as USB
    /// Audio 1.0 does, instead of after.
    pub fn interface_first(&self) -> bool {
        self.has(SET_IFACE_FIRST)
    }

    /// The device misbehaves when its sample rate is read: the rate is set
    /// and not read back.
    pub fn skip_rate_readback(&self) -> bool {
        self.has(GET_SAMPLE_RATE)
    }

    /// A clock selector found on a valid input is not set again.
    pub fn skip_clock_selector(&self) -> bool {
        self.has(SKIP_CLOCK_SELECTOR)
    }

    /// The clock has fixed rates: with no valid clock source the rate is
    /// not set.
    pub fn ignore_clock_source(&self) -> bool {
        self.has(IGNORE_CLOCK_SOURCE)
    }

    /// The rates of each alternate setting are checked against its Valid
    /// Alternate Settings control when the device is opened.
    pub fn validate_rates(&self) -> bool {
        self.has(VALIDATE_RATES)
    }

    /// The rate of an alternate setting with a single rate is not set.
    pub fn fixed_rate(&self) -> bool {
        self.has(FIXED_RATE)
    }

    /// The rate is written even when the clock already runs at it.
    pub fn always_set_rate(&self) -> bool {
        self.has(ALWAYS_SET_RATE)
    }

    /// A TEAC device: when the rate changes family, the alternate setting is
    /// selected at once after the rate, before the clock is checked.
    pub fn immediate_interface(&self) -> bool {
        self.vendor == 0x0644
    }

    /// The rates a device takes from a clock that answers no RANGE request:
    /// Line6 Helix and Pod Go, Rode Rodecaster Pro, ddHiFi TC44C.
    pub fn fixed_clock_rates(&self) -> Option<&'static [u32]> {
        const FIXED_48K: &[(u16, u16)] = &[
            (0x0e41, 0x4241),
            (0x0e41, 0x4242),
            (0x0e41, 0x4244),
            (0x0e41, 0x4246),
            (0x0e41, 0x4253),
            (0x0e41, 0x4247),
            (0x0e41, 0x4248),
            (0x0e41, 0x4249),
            (0x0e41, 0x424a),
            (0x0e41, 0x424b),
            (0x19f7, 0x0011),
        ];
        if self.is(0x262a, 0x9302) {
            return Some(&[44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000]);
        }
        FIXED_48K
            .iter()
            .any(|(vendor, product)| self.is(*vendor, *product))
            .then_some(&[48000])
    }

    /// The rates of a USB Audio 1.0 alternate setting, `rates` as its
    /// format descriptor lists them, for the devices that list them wrong
    /// (`parse_audio_format_rates_v1` of Linux).
    pub fn uac1_rates(&self, alt: &StreamingAlt, rates: Vec<u32>) -> Vec<u32> {
        // C-Media CM6501 and CM6206, Ozone Z90: the 96 kHz alternate
        // setting says 48 kHz.
        let cmedia = self.is(0x0d8c, 0x0201)
            || self.is(0x0d8c, 0x0102)
            || self.is(0x0d8c, 0x0078)
            || self.is(0x0ccd, 0x00b1);
        let single =
            matches!(&alt.uac1_rates, Some(Uac1Rates::Discrete(listed)) if listed.len() == 1);
        if cmedia && single && rates == [48000] && alt.alt_setting == 5 && alt.max_payload == 392 {
            return vec![96000];
        }
        // Jabra Evolve 65: only 48 kHz for playback.
        if (self.is(0x0b0e, 0x030b) || self.is(0x0b0e, 0x030c)) && !single {
            return vec![48000];
        }
        rates
    }

    /// Whether a USB Audio 2.0 playback alternate setting plays `rate`, for
    /// the devices that report every rate of their clock on each alternate
    /// setting but play only some (`parse_uac2_sample_rate_range` of
    /// Linux): `max_rate` is the Focusrite extension of the format
    /// descriptor, `val_alt` whether the Valid Alternate Settings control is
    /// readable and `alts` how many alternate settings the interface has,
    /// the idle one included.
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
        // Presonus Studio 1810c, 1824c and 1824, by their manuals.
        if self.is(0x194f, 0x010c) || self.is(0x194f, 0x010d) || self.is(0x194f, 0x0107) {
            return match alt_setting {
                1 => rate <= 48000,
                2 => rate == 88200 || rate == 96000,
                3 => rate >= 176400,
                _ => false,
            };
        }
        if self.vendor != 0x1235 {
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
        self.has(SKIP_IFACE_SETUP)
    }

    /// The device swaps the 44.1 and 48 kHz families: a rate of one is set
    /// as its partner in the other (`QUIRK_FLAG_SWAP_RATES`).
    pub fn swap_rates(&self) -> bool {
        self.has(SWAP_RATES)
    }

    /// Whether every packet is filled to the endpoint maximum: the
    /// `MaxPacketsOnly` attribute, which two devices set wrongly and one
    /// leaves out.
    pub fn max_packets_only(&self, attribute: bool) -> bool {
        attribute && !self.is(0x07fd, 0x0004) && !self.is(0x0a12, 0x1244) || self.is(0x1224, 0x2a25)
    }

    /// Every OUT packet starts with its length in 4 bytes, little endian.
    pub fn tx_length(&self) -> bool {
        self.has(TX_LENGTH)
    }

    /// Where the rate of an asynchronous sink without a feedback endpoint
    /// of a function of `version` comes from (`playback_implicit_fb_quirks`).
    pub fn implicit(&self, version: UacVersion) -> Implicit {
        const FIXED: &[(u16, u16, u8, u8)] = &[
            (0x0763, 0x2030, 0x81, 3), // M-Audio Fast Track C400
            (0x0763, 0x2031, 0x81, 3), // M-Audio Fast Track C600
            (0x0763, 0x2080, 0x81, 2), // M-Audio FastTrack Ultra
            (0x0763, 0x2081, 0x81, 2), // M-Audio FastTrack Ultra
            (0x2466, 0x8010, 0x81, 2), // Fractal Audio Axe-Fx III
            (0x31e9, 0x0001, 0x81, 2), // Solid State Logic SSL2
            (0x31e9, 0x0002, 0x81, 2), // Solid State Logic SSL2+
            (0x0499, 0x172f, 0x81, 2), // Steinberg UR22C
            (0x0d9a, 0x00df, 0x81, 2), // RTX6001
            (0x19f7, 0x000a, 0x84, 3), // RODE AI-1
            (0x22f0, 0x0006, 0x81, 3), // Allen&Heath Qu-16
            (0x1686, 0xf029, 0x82, 2), // Zoom UAC-2
            (0x2466, 0x8003, 0x86, 2), // Fractal Audio Axe-Fx II
            (0x0499, 0x172a, 0x86, 2), // Yamaha MODX
        ];
        // MOTU MicroBook IIc on its audio class interface, and the Behringer
        // FCA1616, whose capture takes its rate from the playback.
        if self.has(SKIP_IMPLICIT_FB) || self.is(0x07fd, 0x0004) || self.is(0x1397, 0x0004) {
            return Implicit::Skip;
        }
        if let Some((.., endpoint, interface)) = FIXED
            .iter()
            .find(|(vendor, product, ..)| self.is(*vendor, *product))
        {
            return Implicit::Fixed {
                endpoint: *endpoint,
                interface: *interface,
            };
        }
        // USB Audio 1.0 functions whose capture packets carry the rate.
        let uac1_generic = version == UacVersion::V1
            && (matches!(self.vendor, 0x0499 | 0x2367 | 0x0e41)
                || self.is(0x07fd, 0x000b)
                || self.is(0x2708, 0x0008));
        if self.has(GENERIC_IMPLICIT_FB) || uac1_generic {
            Implicit::Generic
        } else {
            Implicit::Class
        }
    }

    /// What the feedback of the device needs, for a feedback endpoint of
    /// `packet_bytes`.
    pub fn feedback_fix(&self, packet_bytes: usize) -> FeedbackFix {
        if (self.is(0x0644, 0x8038) || self.is(0x1852, 0x5034)) && packet_bytes == 4 {
            FeedbackFix::Tenor
        } else if self.is(0x0493, 0x4170) {
            FeedbackFix::Snap
        } else if self.is(0x2972, 0x0003) {
            FeedbackFix::Raw
        } else {
            FeedbackFix::None
        }
    }

    /// Feedback packets to ignore at the start of a stream: Playback
    /// Designs devices send wrong values first.
    pub fn skipped_feedback(&self) -> u32 {
        if self.vendor == 0x23ba { 4 } else { 0 }
    }

    /// Capture URBs of an implicit feedback source to ignore at the start of
    /// a stream: the M-Audio Fast Track C400 and C600 keep a stable latency
    /// only so.
    pub fn skipped_capture(&self) -> u32 {
        if self.is(0x0763, 0x2030) || self.is(0x0763, 0x2031) {
            16
        } else {
            0
        }
    }

    /// A capture URB of an implicit feedback source with no data still
    /// sends an OUT URB, at the nominal rate.
    pub fn implicit_silence_on_empty(&self) -> bool {
        self.has(IFB_SILENCE_ON_EMPTY)
    }

    /// A clock that reports itself invalid is asked again, 50 times every
    /// 100 ms: older MOTU interfaces take more than 2 seconds to switch
    /// their rate or clock source.
    pub fn slow_clock_validity(&self) -> bool {
        self.is(0x07fd, 0x0004) || self.is(0x07fd, 0x0005)
    }

    /// The volume range the device should have reported, from the one it
    /// reported (`volume_control_quirks`).
    pub fn volume_range(&self, range: Subrange<i16>) -> Subrange<i16> {
        let mut range = range;
        match (self.vendor, self.product) {
            // C-Media CM102-A+/102S+.
            (0x0d8c, 0x0103) => range.min = -256,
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
            // PDP Riffmaster for PS4 and PS5: mute below.
            (0x0e6f, 0x024a | 0x0249) => range.min = -2560,
            // Moondrop Quark2: mute below.
            (0x3302, 0x12db) => range.min = -14208,
            // Huawei CM-Q3: mute below.
            (0x12d1, 0x3a07) => range.min = -11264,
            // Moondrop JU Jiu: mute below.
            (0x31b2, 0x0111) => range.min = -10880,
            // M-Audio Fast Track C400 and C600.
            (0x0763, 0x2030 | 0x2031) => {
                range.min = 0xb5fb_u16 as i16;
                range.max = 0xfcfe_u16 as i16;
                range.res = 0x0073;
            }
            _ => {}
        }
        range
    }

    /// How the volume control of unit `unit`, with `range` as reported,
    /// maps to dB (`snd_usb_mixer_fu_apply_quirk`).
    pub fn volume_scale(&self, unit: u8, range: Subrange<i16>) -> VolumeScale {
        let (min, max, res) = (range.min, range.max, range.res);
        if self.is(0x21b4, 0x0081) && unit == 7 {
            if min == 0 && max == 50 {
                return VolumeScale::Segments(DRAGONFLY);
            }
            if min == 0 && max <= 1000 {
                return VolumeScale::Raw;
            }
        }
        if self.has(MIXER_PLAYBACK_LINEAR_VOL)
            || self.mv_silicon
                && !self.has(MIXER_PLAYBACK_MIN_MUTE)
                && (min, max, res) == (0, 4096, 1)
        {
            VolumeScale::Linear
        } else {
            VolumeScale::Db
        }
    }

    /// The lowest value of the volume control mutes.
    pub fn minimum_mutes(&self) -> bool {
        self.has(MIXER_PLAYBACK_MIN_MUTE)
    }

    /// The quirks that apply, for diagnostics.
    pub fn descriptions(&self) -> Vec<&'static str> {
        [
            (DSD_RAW, "raw data alternate settings carry native DSD"),
            (ITF_USB_DSD_DAC, "ITF-USB DSD DAC: native DSD on the last alternate setting, switched by a vendor request"),
            (CTL_MSG_DELAY | CTL_MSG_DELAY_1M | CTL_MSG_DELAY_5M, "pause after every control request"),
            (IFACE_DELAY, "50 ms after every alternate setting selected"),
            (SET_IFACE_FIRST, "alternate setting selected before the rate"),
            (GET_SAMPLE_RATE, "the rate is not read back"),
            (SKIP_CLOCK_SELECTOR, "the clock selector is not set again"),
            (IGNORE_CLOCK_SOURCE, "fixed rates without a valid clock source"),
            (VALIDATE_RATES, "rates checked against the valid alternate settings"),
            (FIXED_RATE, "a single rate is not set"),
            (SKIP_IFACE_SETUP, "interfaces left as found at the open"),
            (SWAP_RATES, "the 44.1 and 48 kHz families swapped"),
            (TX_LENGTH, "packets start with their length"),
            (GENERIC_IMPLICIT_FB, "implicit feedback from the capture interface next to the playback one"),
            (SKIP_IMPLICIT_FB, "no implicit feedback"),
            (MIXER_PLAYBACK_MIN_MUTE, "the lowest volume mutes"),
            (MIXER_PLAYBACK_LINEAR_VOL, "linear volume control"),
        ]
        .into_iter()
        .filter(|(flag, _)| self.has(*flag))
        .map(|(_, text)| text)
        .collect()
    }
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
    fn the_first_matching_entry_decides() {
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
