// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Readable names of the Android audio constants, as the public SDK
//! defines them.

use crate::android::format::SampleFormat;

/// `AudioDeviceInfo.TYPE_*`.
pub(crate) fn device_type(kind: i32) -> String {
    let name = match kind {
        1 => "Built-in earpiece",
        2 => "Built-in speaker",
        3 => "Wired headset",
        4 => "Wired headphones",
        5 => "Analog line",
        6 => "Digital line",
        7 => "Bluetooth SCO",
        8 => "Bluetooth A2DP",
        9 => "HDMI",
        10 => "HDMI ARC",
        11 => "USB device",
        12 => "USB accessory",
        13 => "Dock",
        14 => "FM",
        18 => "Telephony",
        19 => "Aux line",
        20 => "IP",
        21 => "Bus",
        22 => "USB headset",
        23 => "Hearing aid",
        24 => "Built-in speaker (safe)",
        25 => "Remote submix",
        26 => "Bluetooth LE headset",
        27 => "Bluetooth LE speaker",
        29 => "HDMI eARC",
        30 => "Bluetooth LE broadcast",
        31 => "Analog dock",
        32 => "Multichannel group",
        33 => "Bluetooth LE hearing aid",
        34 => "Bluetooth LE central",
        35 => "Bluetooth LE central broadcast",
        _ => return format!("Type {kind}"),
    };
    name.to_owned()
}

/// Whether the device type is a Bluetooth output, which always goes through
/// the Android mixer and the Bluetooth codec.
pub(crate) fn is_bluetooth(kind: i32) -> bool {
    matches!(kind, 7 | 8 | 23 | 26 | 27 | 30 | 33 | 34 | 35)
}

/// Whether the device type is a USB audio device.
pub(crate) fn is_usb(kind: i32) -> bool {
    matches!(kind, 11 | 22)
}

/// `AudioFormat.ENCODING_*`.
pub(crate) fn encoding(encoding: i32) -> String {
    let name = match encoding {
        1 => "default",
        2 => "PCM 16-bit",
        3 => "PCM 8-bit",
        4 => "PCM float",
        5 => "AC-3",
        6 => "E-AC-3",
        7 => "DTS",
        8 => "DTS-HD",
        9 => "MP3",
        10 => "AAC LC",
        11 => "AAC HE v1",
        12 => "AAC HE v2",
        13 => "IEC 61937",
        14 => "Dolby TrueHD",
        15 => "AAC ELD",
        16 => "AAC xHE",
        17 => "AC-4",
        18 => "E-AC-3 JOC",
        19 => "Dolby MAT",
        20 => "Opus",
        21 => "PCM 24-bit packed",
        22 => "PCM 32-bit",
        23..=26 => "MPEG-H",
        27 => "DTS UHD P1",
        28 => "DRA",
        29 => "DTS-HD MA",
        30 => "DTS UHD P2",
        31 => "DSD",
        33..=44 => "IAMF",
        _ => return format!("encoding {encoding}"),
    };
    name.to_owned()
}

/// `AudioFormat.ENCODING_*` of a sample format.
pub(crate) fn encoding_of(format: SampleFormat) -> i32 {
    match format {
        SampleFormat::I16 => 2,
        SampleFormat::I24Packed => 21,
        SampleFormat::I32 => 22,
        SampleFormat::F32 => 4,
    }
}

/// Sample format of a PCM `AudioFormat.ENCODING_*`.
pub(crate) fn format_of_encoding(encoding: i32) -> Option<SampleFormat> {
    match encoding {
        2 => Some(SampleFormat::I16),
        21 => Some(SampleFormat::I24Packed),
        22 => Some(SampleFormat::I32),
        4 => Some(SampleFormat::F32),
        _ => None,
    }
}

/// `AudioFormat.CHANNEL_OUT_*` positional mask.
pub(crate) fn channel_mask(mask: i32) -> String {
    const POSITIONS: [(i32, &str); 26] = [
        (4, "FL"),
        (8, "FR"),
        (16, "FC"),
        (32, "LFE"),
        (64, "BL"),
        (128, "BR"),
        (256, "FLC"),
        (512, "FRC"),
        (1024, "BC"),
        (2048, "SL"),
        (4096, "SR"),
        (8192, "TC"),
        (16384, "TFL"),
        (32768, "TFC"),
        (65536, "TFR"),
        (131_072, "TBL"),
        (262_144, "TBC"),
        (524_288, "TBR"),
        (1_048_576, "TSL"),
        (2_097_152, "TSR"),
        (4_194_304, "BFL"),
        (8_388_608, "BFC"),
        (16_777_216, "BFR"),
        (33_554_432, "LFE2"),
        (67_108_864, "FWL"),
        (134_217_728, "FWR"),
    ];
    let names: Vec<&str> = POSITIONS
        .iter()
        .filter(|(bit, _)| mask & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if names.is_empty() {
        format!("0x{mask:x}")
    } else {
        format!("{} (0x{mask:x})", names.join("+"))
    }
}

/// `AudioAttributes.FLAG_*`, public and hidden, as Android 8 defines them.
pub(crate) fn attribute_flags(flags: i32) -> String {
    const FLAGS: [(i32, &str); 10] = [
        (0x1, "AUDIBILITY_ENFORCED"),
        (0x2, "SECURE"),
        (0x4, "SCO"),
        (0x8, "BEACON"),
        (0x10, "HW_AV_SYNC"),
        (0x20, "HW_HOTWORD"),
        (0x40, "BYPASS_INTERRUPTION_POLICY"),
        (0x80, "BYPASS_MUTE"),
        (0x100, "LOW_LATENCY"),
        (0x200, "DEEP_BUFFER"),
    ];
    flag_names(flags, &FLAGS)
}

fn flag_names(flags: i32, names: &[(i32, &str)]) -> String {
    let set: Vec<&str> = names
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if set.is_empty() {
        format!("none (0x{flags:x})")
    } else {
        format!("{} (0x{flags:x})", set.join("|"))
    }
}

/// `audio_output_flags_t` of the native audio framework, as Android 8 defines
/// them, by their names without `AUDIO_OUTPUT_FLAG_`.
pub(crate) const OUTPUT_FLAGS: [(i32, &str); 14] = [
    (0x1, "DIRECT"),
    (0x2, "PRIMARY"),
    (0x4, "FAST"),
    (0x8, "DEEP_BUFFER"),
    (0x10, "COMPRESS_OFFLOAD"),
    (0x20, "NON_BLOCKING"),
    (0x40, "HW_AV_SYNC"),
    (0x80, "TTS"),
    (0x100, "RAW"),
    (0x200, "SYNC"),
    (0x400, "IEC958_NONAUDIO"),
    (0x2000, "DIRECT_PCM"),
    (0x4000, "MMAP_NOIRQ"),
    (0x8000, "VOIP_RX"),
];

pub(crate) fn output_flags(flags: i32) -> String {
    flag_names(flags, &OUTPUT_FLAGS)
}

/// `AudioTrack.PERFORMANCE_MODE_*`.
pub(crate) fn track_performance_mode(mode: i32) -> String {
    match mode {
        0 => "none".to_owned(),
        1 => "low latency (FAST)".to_owned(),
        2 => "power saving (deep buffer)".to_owned(),
        _ => format!("mode {mode}"),
    }
}

/// Error codes of the `AudioTrack` calls, which are the `AudioSystem` status codes.
pub(crate) fn track_error(code: i32) -> String {
    let name = match code {
        -1 => "ERROR",
        -2 => "BAD_VALUE",
        -3 => "INVALID_OPERATION",
        -4 => "PERMISSION_DENIED",
        -5 => "NO_INIT",
        -6 => "DEAD_OBJECT",
        -7 => "WOULD_BLOCK",
        _ => return format!("error {code}"),
    };
    format!("{name} ({code})")
}

/// `AudioProfile.AUDIO_ENCAPSULATION_TYPE_*`.
pub(crate) fn encapsulation(kind: i32) -> String {
    match kind {
        0 => "none".to_owned(),
        1 => "IEC 61937".to_owned(),
        2 => "PCM".to_owned(),
        _ => format!("type {kind}"),
    }
}

/// `AudioMixerAttributes.MIXER_BEHAVIOR_*`.
pub(crate) fn mixer_behavior(behavior: i32) -> String {
    match behavior {
        0 => "default".to_owned(),
        1 => "bit-perfect".to_owned(),
        _ => format!("behavior {behavior}"),
    }
}

/// Joins numbers, or says that Android declares none.
pub(crate) fn list<T: std::fmt::Display>(values: &[T]) -> String {
    if values.is_empty() {
        "not declared".to_owned()
    } else {
        values
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}
