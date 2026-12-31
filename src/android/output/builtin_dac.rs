// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The built-in DAC of the phone, played through the native
//! `android::AudioTrack` of [`super::native_track`] with output flags and a
//! format of its own.
//!
//! The flags and the format come from the options of the user, else from
//! the defaults of the model, else from the direct mix port of the audio
//! policy, on the models whose policy is reliable. The players
//! of HiBy and Cayin take native DSD on the same track. The FiiO M players,
//! the Astell&Kern players and, up to Android 9, the LG phones with the
//! Hi-Fi DAC of the V30 and G8 families take DoP in the PCM of the track.

use std::sync::Arc;

use serde::Deserialize;

use super::Opened;
use crate::android::format::SampleFormat;
use crate::android::names;
use crate::android::platform::{AndroidDevice, Platform, SystemInfo};
use crate::android::policy::AudioPolicy;

/// Wired headset, wired headphones, analog line and aux line: the outputs
/// of the built-in DAC.
pub(crate) const WIRED: [i32; 4] = [3, 4, 5, 19];
/// The name of an output the built-in DAC plays on.
pub(crate) const OUTPUT_NAME: &str = "Phone, built-in Hi-Fi DAC";

const AUDIO_OUTPUT_FLAG_DIRECT: u32 = 0x1;
const AUDIO_OUTPUT_FLAG_COMPRESS_OFFLOAD: u32 = 0x10;
const AUDIO_OUTPUT_FLAG_NON_BLOCKING: u32 = 0x20;
const AUDIO_OUTPUT_FLAG_RAW: u32 = 0x100;
/// The MQA flags of the LG HAL: the first one is moved to the second on
/// Android 9 to 11.
const MQA_FLAG: u32 = 0x40_0000;
const MQA_FLAG_ANDROID_9: u32 = 0x20_0000;
/// The flags of a native DSD track.
const DSD_FLAGS: u32 =
    AUDIO_OUTPUT_FLAG_DIRECT | AUDIO_OUTPUT_FLAG_COMPRESS_OFFLOAD | AUDIO_OUTPUT_FLAG_NON_BLOCKING;
/// `AUDIO_FORMAT_DSD` of the HiBy and Cayin HAL.
const AUDIO_FORMAT_DSD: u32 = 0x1A00_0001;
const AUDIO_FORMAT_PCM_16_BIT: u32 = 0x1;
const AUDIO_FORMAT_PCM_32_BIT: u32 = 0x3;
const AUDIO_FORMAT_PCM_8_24_BIT: u32 = 0x4;
const AUDIO_FORMAT_PCM_FLOAT: u32 = 0x5;
const AUDIO_FORMAT_PCM_24_BIT_PACKED: u32 = 0x6;
/// The formats the HAL of a few models takes with a vendor high byte.
const RESAMPLED_DSD_FORMAT: u32 = 0x1A00_0004;
const HIBY_PCM_FORMAT: u32 = 0x3100_0003;
/// Time a track that goes to the mixer is opened again for, while the
/// direct output of the track before it is released.
#[cfg(target_os = "android")]
const DIRECT_RELEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// Pause before opening again a track that went to the mixer.
#[cfg(target_os = "android")]
const DIRECT_RETRY: std::time::Duration = std::time::Duration::from_millis(50);
/// The smallest buffer of the track, in frames.
const MIN_FRAMES: usize = 8820;
/// A DSD track frame: 32 bits per channel, four bytes of each of the two
/// channels interleaved byte by byte, as the player writes one byte per
/// channel per frame.
const DSD_FRAMES_PER_TRACK_FRAME: u32 = 4;
/// The rates of a native DSD track: a quarter of the byte rate per channel.
const DSD_TRACK_RATES: [u32; 5] = [88_200, 176_400, 352_800, 705_600, 1_411_200];
/// DSD bits per channel a DoP frame carries.
const DOP_BITS_PER_FRAME: u32 = 16;
/// The rates of a PCM track that carries DoP: DSD64 to DSD512.
const DOP_TRACK_RATES: [u32; 4] = [176_400, 352_800, 705_600, 1_411_200];
/// The highest DSD bit rate, DSD128, the FiiO M players other than the M11
/// take as DoP.
const FIIO_DOP_MAX_BIT_RATE: u32 = 5_644_800;
/// The last Android, 9, on which DoP reaches the Hi-Fi DAC of the LG V30 and
/// G8 families.
const LG_DOP_LAST_SDK: i32 = 28;

/// How the built-in DAC plays, from the next stream it opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Options {
    /// `audio_output_flags_t` the user chose, 0 for those of the model.
    driver_flags: u32,
    /// `audio_format_t` the user chose, 0 for the one of the model.
    audio_format: u32,
    /// Milliseconds when negative, frames otherwise.
    buffer: i32,
    /// Native DSD on the players that take it.
    native_dsd: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            driver_flags: 0,
            audio_format: 0,
            buffer: -400,
            native_dsd: true,
        }
    }
}

/// What the player writes and the track takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sample {
    Pcm(SampleFormat),
    /// 24 bits in 32, right aligned and sign extended (`AUDIO_FORMAT_PCM_8_24_BIT`).
    Pcm824,
    /// One byte of DSD per channel per frame, most significant bit first.
    Dsd,
}

impl Sample {
    /// Bytes of one channel in a frame the player writes.
    #[cfg(target_os = "android")]
    pub(crate) fn bytes(self) -> usize {
        match self {
            Self::Pcm(format) => format.bytes(),
            Self::Pcm824 => 4,
            Self::Dsd => 1,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Pcm(format) => format.name(),
            Self::Pcm824 => "24-bit integer in 32 bits (8.24)",
            Self::Dsd => "native DSD, one byte per channel",
        }
    }
}

/// How the track opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Frames per second of the track.
    pub(crate) rate: u32,
    /// `audio_format_t` passed to the track.
    pub(crate) format: u32,
    pub(crate) sample: Sample,
    /// `audio_output_flags_t`.
    pub(crate) flags: u32,
    /// Frames of the track buffer.
    pub(crate) frame_count: usize,
    /// Frames the player writes per frame of the track.
    pub(crate) frames_per_track_frame: u32,
    /// The track takes the offload information of its format, which the
    /// LG V20 on Android 8 opens its direct output only without.
    pub(crate) offload_info: bool,
}

impl Plan {
    /// The track for `rate` frames per second of the player.
    pub(crate) fn new(
        system: &SystemInfo,
        policy: &AudioPolicy,
        options: &Options,
        rate: u32,
        dsd: bool,
    ) -> Result<Self, String> {
        let model = Model::new(system);
        let (format, sample, flags, frames_per_track_frame) = if dsd {
            if !model.native_dsd() || !options.native_dsd {
                return Err("native DSD is off or not taken by this model".to_owned());
            }
            (
                AUDIO_FORMAT_DSD,
                Sample::Dsd,
                DSD_FLAGS,
                DSD_FRAMES_PER_TRACK_FRAME,
            )
        } else {
            let (format, sample) = pcm_format(system, policy, options)?;
            // The flags the user chose, without those that do not apply to
            // PCM and the MQA flags off the LG models that have them; else
            // those of the model, else those of the policy.
            let flags = if options.driver_flags != 0 {
                let mut flags = options.driver_flags
                    & !(AUDIO_OUTPUT_FLAG_COMPRESS_OFFLOAD
                        | AUDIO_OUTPUT_FLAG_NON_BLOCKING
                        | AUDIO_OUTPUT_FLAG_RAW);
                if !model.lg_v30() && !model.lg_g8_mqa() {
                    flags &= !(MQA_FLAG | MQA_FLAG_ANDROID_9);
                }
                if (28..=30).contains(&system.sdk_int) && flags & MQA_FLAG != 0 {
                    flags = flags & !MQA_FLAG | MQA_FLAG_ANDROID_9;
                }
                flags
            } else {
                match model.default_flags() {
                    0 if !model.ignores_policy() => {
                        policy.built_in_dac_port().map_or(0, |port| port.flags)
                    }
                    flags => flags,
                }
            };
            let flags = if flags < 2 {
                AUDIO_OUTPUT_FLAG_DIRECT
            } else {
                flags
            };
            (format, sample, flags, 1)
        };
        let rate = rate / frames_per_track_frame;
        let frame_count = if options.buffer < 0 {
            (u64::from(options.buffer.unsigned_abs()) * u64::from(rate) / 1000) as usize
        } else {
            options.buffer as usize
        };
        Ok(Self {
            rate,
            format,
            sample,
            flags,
            frame_count: frame_count.max(MIN_FRAMES),
            frames_per_track_frame,
            offload_info: !(model.lg_v20() && system.sdk_int <= 27),
        })
    }

    /// The format and the flags, as the stream reports them.
    pub(crate) fn describe(&self) -> String {
        format!(
            "{} (audio format 0x{:x}, flags {}, {} frames at {} Hz)",
            self.sample.name(),
            self.format,
            names::output_flags(self.flags as i32),
            self.frame_count,
            self.rate
        )
    }
}

/// The formats the built-in DAC takes from the player.
pub(crate) struct Formats {
    /// The one PCM format the track opens with.
    pub(crate) pcm: Sample,
    pub(crate) rates: Vec<u32>,
    /// DSD bit rates per channel, empty without native DSD.
    pub(crate) dsd_bit_rates: Vec<u32>,
    /// DSD bit rates per channel the PCM format carries as DoP, empty
    /// without DoP.
    pub(crate) dop_bit_rates: Vec<u32>,
}

impl Formats {
    pub(crate) fn new(
        system: &SystemInfo,
        policy: &AudioPolicy,
        options: &Options,
    ) -> Result<Self, String> {
        let model = Model::new(system);
        let rates = model.rates();
        let dsd_bit_rates = if options.native_dsd && model.native_dsd() {
            DSD_TRACK_RATES
                .into_iter()
                .filter(|rate| rates.contains(rate))
                .map(|rate| rate * DSD_FRAMES_PER_TRACK_FRAME * 8)
                .collect()
        } else {
            Vec::new()
        };
        let pcm = pcm_format(system, policy, options)?.1;
        // DoP needs the 24 bits of the marker and of the two DSD bytes.
        let dop_carrier = matches!(
            pcm,
            Sample::Pcm(SampleFormat::I24Packed | SampleFormat::I32)
        );
        let dop_bit_rates = match model.dop_max_bit_rate() {
            Some(max) if dop_carrier => DOP_TRACK_RATES
                .into_iter()
                .filter(|rate| rates.contains(rate))
                .map(|rate| rate * DOP_BITS_PER_FRAME)
                .filter(|bit_rate| *bit_rate <= max)
                .collect(),
            _ => Vec::new(),
        };
        Ok(Self {
            pcm,
            rates,
            dsd_bit_rates,
            dop_bit_rates,
        })
    }
}

/// Whether the built-in DAC plays on `device`.
#[cfg(target_os = "android")]
pub(crate) fn plays_on(device: &AndroidDevice) -> bool {
    WIRED.contains(&device.kind)
}

/// Opens the native track of `plan` on `device`.
#[cfg(target_os = "android")]
pub(crate) fn open(
    platform: &Arc<dyn Platform>,
    device: &AndroidDevice,
    plan: &Plan,
    source_format: String,
) -> Result<Opened, String> {
    use crate::android::platform::Track;

    log::info!(
        "native AudioTrack request: device {}, {}, stereo, usage media, content music, transfer sync",
        device.id,
        plan.describe()
    );
    let routes_before = super::direct::read_routes(platform.as_ref());
    let sdk_int = platform.system()?.sdk_int;
    // The direct output of the track closed last is released only once that
    // track has stopped in AudioFlinger; until then the policy, which opens
    // one direct output at a time, sends a new track to the mixer.
    let released_by = std::time::Instant::now() + DIRECT_RELEASE_WAIT;
    let track = loop {
        let track = super::native_track::NativeTrack::create(sdk_int, plan, device.id)?;
        let direct = track.probe_direct().is_ok_and(|probe| {
            probe.result == crate::android::platform::TRACK_ERROR_INVALID_OPERATION
        });
        if direct || std::time::Instant::now() >= released_by {
            break track;
        }
        log::info!(
            "native AudioTrack went to the mixer: opened again once the last direct output is released"
        );
        drop(track);
        std::thread::sleep(DIRECT_RETRY);
    };
    let scale = plan.frames_per_track_frame as usize;
    let frame_bytes = 2 * plan.sample.bytes();
    super::audio_track::stream(super::audio_track::Setup {
        platform: platform.clone(),
        track: Arc::new(track),
        device_id: device.id,
        source_rate: plan.rate * plan.frames_per_track_frame,
        source_format,
        sent_as: plan.describe(),
        frame_bytes,
        buffer_bytes: (plan.frame_count * scale * frame_bytes) as i32,
        timed: false,
        mixer: None,
        direct: true,
        routes_before,
    })
}

#[cfg(not(target_os = "android"))]
pub(crate) fn open(
    _platform: &Arc<dyn Platform>,
    _device: &AndroidDevice,
    _plan: &Plan,
    _source_format: String,
) -> Result<Opened, String> {
    Err("the native AudioTrack exists only on Android".to_owned())
}

/// The format of a PCM track and what the player writes in it.
fn pcm_format(
    system: &SystemInfo,
    policy: &AudioPolicy,
    options: &Options,
) -> Result<(u32, Sample), String> {
    let model = Model::new(system);
    let format = match options.audio_format {
        0 => model.auto_format(policy.built_in_dac_port().map(|port| port.format)),
        chosen => chosen,
    };
    let format = if format == 0 {
        AUDIO_FORMAT_PCM_24_BIT_PACKED
    } else {
        format
    };
    // The HAL takes the format whole; the low bytes tell the samples.
    let sample = match format & 0xFF_FFFF {
        AUDIO_FORMAT_PCM_16_BIT => Sample::Pcm(SampleFormat::I16),
        AUDIO_FORMAT_PCM_24_BIT_PACKED => Sample::Pcm(SampleFormat::I24Packed),
        AUDIO_FORMAT_PCM_32_BIT => Sample::Pcm(SampleFormat::I32),
        AUDIO_FORMAT_PCM_FLOAT => Sample::Pcm(SampleFormat::F32),
        AUDIO_FORMAT_PCM_8_24_BIT => Sample::Pcm824,
        _ => return Err(format!("audio format 0x{format:x} is not PCM")),
    };
    Ok((format, sample))
}

/// The identity of the phone, as the defaults recognize the models.
struct Model<'a> {
    brand: &'a str,
    model: &'a str,
    device: &'a str,
    sdk: i32,
}

/// Rates of the models that take them all from 22.05 to 384 kHz.
const RATES_22_TO_384: [u32; 10] = [
    22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
];
const RATES_44_TO_384: [u32; 8] = [
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
];
const RATES_44_TO_768: [u32; 10] = [
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000,
];
const RATES_44_TO_1536: [u32; 12] = [
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000,
    1_411_200, 1_536_000,
];
const RATES_32_TO_384: [u32; 9] = [
    32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
];

impl<'a> Model<'a> {
    fn new(system: &'a SystemInfo) -> Self {
        Self {
            brand: &system.brand,
            model: &system.model,
            device: &system.device,
            sdk: system.sdk_int,
        }
    }

    fn brand_lower(&self) -> String {
        self.brand.to_lowercase()
    }

    fn model_lower(&self) -> String {
        self.model.to_lowercase()
    }

    fn model_upper(&self) -> String {
        self.model.to_uppercase()
    }

    fn model_starts(&self, prefixes: &[&str]) -> bool {
        prefixes.iter().any(|prefix| self.model.starts_with(prefix))
    }

    fn model_is(&self, models: &[&str]) -> bool {
        models.contains(&self.model)
    }

    fn model_contains(&self, parts: &[&str]) -> bool {
        parts.iter().any(|part| self.model.contains(part))
    }

    fn is(&self, brand: &str, models: &[&str]) -> bool {
        self.brand == brand && self.model_is(models)
    }

    /// iQOO 3, 9 Pro and Neo 855.
    fn iqoo(&self) -> bool {
        self.is("iQOO", &["I2011", "I2216", "I1927"])
    }

    fn lg_q_series(&self) -> bool {
        self.brand == "lge"
            && self.model_starts(&[
                "LM-Q610", "LM-Q710", "LM-Q720", "LM-Q815K", "LM-Q850", "LM-Q910", "LM-Q925",
                "LM-Q927",
            ])
    }

    fn astell_kern(&self) -> bool {
        self.brand == "AstellnKern"
            && (self.model_lower().starts_with("sp") || self.model_is(&["PD5", "PD10"]))
    }

    fn bq_aquaris(&self) -> bool {
        self.is("bq", &["Aquaris X2", "Aquaris X Pro"])
    }

    fn cat_s61(&self) -> bool {
        self.brand == "Cat" && self.model.starts_with("S61")
    }

    fn cayin(&self) -> bool {
        self.is(
            "Cayin",
            &["N3Ultra", "N6MK2", "N6iii", "N7", "N8ii", "N8iii", "N30LE"],
        )
    }

    fn fiio_x(&self) -> bool {
        self.brand_lower() == "fiio" && (self.model == "X5" || self.model.starts_with("X7"))
    }

    fn fiio_m2(&self) -> bool {
        self.brand_lower() == "qti" && self.model_lower().starts_with("fiio m2")
    }

    fn fiio_m3_s(&self) -> bool {
        let model = self.model_lower();
        model.starts_with("fiio m3") || model.starts_with("fiio s")
    }

    fn fiio_m(&self) -> bool {
        let model = self.model_lower();
        (self.brand_lower() == "fiio" || self.brand == "Android" || self.brand == "qti")
            && (model.starts_with("fiio m1")
                || model.starts_with("fiio jm")
                || model.starts_with("fiio r"))
    }

    fn htc_10(&self) -> bool {
        self.model_starts(&["HTC 10", "HTC 11"]) || self.is("htc", &["HTC 2PS6200"])
    }

    fn hiby(&self) -> bool {
        let hiby = self.brand_lower().starts_with("hiby")
            && ((self.model.starts_with("R5") && self.sdk >= 27)
                || self.model_starts(&["R4", "R6", "RS6", "RS8", "R8"]));
        hiby || self.brand.starts_with("EvoAria")
    }

    fn hiby_rs8_r6iii(&self) -> bool {
        self.brand_lower().starts_with("hiby")
            && (self.model == "RS8" || self.model.starts_with("R6III"))
    }

    fn hisense(&self) -> bool {
        self.is("Hisense", &["HLTE202N", "HITV205N"])
    }

    fn honor_duk(&self) -> bool {
        self.is("HONOR", &["DUK-L09"])
    }

    fn honor_col(&self) -> bool {
        self.is("HONOR", &["COL-L29"])
    }

    fn huawei_ele_stk(&self) -> bool {
        self.is("HUAWEI", &["ELE-L29", "STK-LX3"])
    }

    fn huawei_mha_cmr(&self) -> bool {
        self.is("HUAWEI", &["MHA-L29", "CMR-W09"])
    }

    fn lg_g6(&self) -> bool {
        self.model_starts(&["LG-H870", "LGUS997", "LGM-G600"])
    }

    fn meizu_16(&self) -> bool {
        self.brand_lower() == "meizu" && self.model_is(&["16th", "16s", "16s Pro"])
    }

    fn motorola_older(&self) -> bool {
        self.brand == "motorola"
            && ((self.model.starts_with("Moto G (5)") && self.sdk >= 27)
                || (self.model.starts_with("moto g(6)") && self.sdk >= 26)
                || (self.model == "Moto Z2 Play" && self.sdk >= 26)
                || (self.model == "motorola one" && self.sdk >= 27)
                || (self.model.starts_with("moto e5 ") && self.sdk >= 27))
    }

    fn motorola_recent(&self) -> bool {
        self.brand == "motorola"
            && (self.model_is(&[
                "moto g stylus 5G (2022)",
                "motorola edge 30 neo",
                "motorola edge 40 neo",
            ]) || self.model_starts(&["motorola edge 50", "moto g34", "moto g82"]))
    }

    fn lenovo_l78(&self) -> bool {
        self.is("Lenovo", &["Lenovo L78032", "Lenovo L79031"])
    }

    fn vivo(&self) -> bool {
        self.brand == "vivo"
            && (self.model_is(&["V2114", "V2151", "V2045"]) || self.model.starts_with("V2227"))
    }

    fn nokia(&self) -> bool {
        self.brand == "Nokia"
            && self.model_starts(&[
                "Nokia X7",
                "Nokia 7",
                "Nokia X",
                "Nokia G400 ",
                "TA-1021",
                "TA-1052",
                "Nokia 3.1",
                "Nokia 6.1",
                "Nokia 8.1",
                "N1374DL",
            ])
    }

    fn nubia_red_magic(&self) -> bool {
        self.brand_lower() == "nubia" && self.model_is(&["NX659J", "NX809J"])
    }

    fn oppo(&self) -> bool {
        self.brand == "OPPO"
            && (self.model_is(&[
                "CPH1919", "CPH194", "CPH1959", "CPH2005", "CPH2025", "CPH2059", "CPH2099",
                "PDEM30", "CPH2109", "CPH2173", "CPH2135", "CPH2145", "CPH2365",
            ]) || self.model_starts(&["CPH193", "CPH223", "CPH263"]))
    }

    fn pioneer_onkyo(&self) -> bool {
        (self.brand == "Pioneer" && self.model.starts_with("XDP"))
            || (self.brand == "Onkyo" && self.model.starts_with("DP-X1"))
    }

    fn poco(&self) -> bool {
        self.brand_lower() == "poco"
            && self.model_starts(&[
                "M2010J19CG",
                "M2007J20",
                "M2010J",
                "M2102J",
                "POCO F2",
                "POCO X2",
                "2201116",
                "2211131",
                "22021",
                "POCO M2 Pro",
                "POCO X3 NFC",
                "2204121",
                "220333",
                "23049P",
            ])
    }

    fn realme(&self) -> bool {
        self.brand == "realme"
            && self.model_starts(&[
                "RMX1971", "RMX1931", "RMX1911", "RMX206", "RMX207", "RMX208", "RMX2170", "RMX308",
                "RMX1921", "RMX22", "RMX33", "RMX35",
            ])
    }

    fn asus(&self) -> bool {
        (self.brand_lower() == "asus" && self.model.starts_with("ZenFone Max Pro M1"))
            || self.model_starts(&[
                "ASUS_X00T",
                "ZB601",
                "ZB602",
                "ASUS_X01BDA",
                "ASUS_I002D",
                "ASUS_I003D",
                "ASUS_I005D",
                "ASUS_I006D",
                "ASUS_I01WD",
                "ZS590KS",
                "ZS673KS",
                "ZS676KS",
            ])
    }

    fn lg_g8(&self) -> bool {
        self.brand == "lge" && self.model_starts(&["LM-G8", "901LG"])
    }

    fn lg_g8_mqa(&self) -> bool {
        (self.brand == "lge" && self.model.starts_with("LM-G810"))
            || self.model.starts_with("LM-G820")
    }

    fn lg_v20(&self) -> bool {
        self.brand == "lge"
            && (self.model_starts(&["F800", "LG-F800", "LG-H910", "LG-H915", "LG-H990"])
                || self.model_contains(&[
                    "LS997", "VS995", "US996", "H933", "L-01J", "LM-G900", "H918",
                ]))
    }

    fn lg_v30(&self) -> bool {
        self.model_starts(&["LG-H93", "LGM-V300", "V300", "LG-AS998"])
            || self.model_contains(&["LS998", "LS996", "VS996", "US998", "H933", "H932PR"])
            || (self.model.contains("LGV35") && self.brand.contains("KDDI"))
            || self.model.contains("L-01K")
            || self.model_starts(&[
                "LG-G710", "LM-G710", "LM-V350", "LM-V405", "LM-V409", "LM-V450", "LM-V500",
                "LM-V510",
            ])
    }

    fn lg_v60(&self) -> bool {
        self.model.starts_with("LM-V600") || self.model == "L-51A"
    }

    fn shanling(&self) -> bool {
        (self.brand == "Shanling"
            && self.model_starts(&[
                "Shanling M3",
                "Shanling M6",
                "Shanling M7",
                "M7",
                "Shanling M8",
                "Shanling M9",
            ]))
            || self.brand == "ONIX"
    }

    fn tempotec_mqa(&self) -> bool {
        self.brand == "TempoTec" && self.model.starts_with("V6")
    }

    fn samsung_budget(&self) -> bool {
        self.brand.starts_with("samsung")
            && self.model_starts(&[
                "SM-S111DL",
                "SM-A115F",
                "SM-A015F",
                "SM-A025F",
                "SM-M115F",
                "SM-A207",
                "SM-A236",
            ])
    }

    fn samsung_mid(&self) -> bool {
        self.brand.starts_with("samsung")
            && self.model_starts(&["SM-A528B", "SM-A515F", "SM-A426U"])
    }

    fn samsung_international(&self) -> bool {
        let model = self.model.as_bytes();
        self.brand.starts_with("samsung")
            && self.sdk >= 29
            && self.model.starts_with("SM-")
            && model.len() > 7
            && model[3] != b'A'
            && (model[7] == b'N'
                || model[7] == b'F'
                || model[3] == b'N'
                || self.model == "SM-G9600")
    }

    fn samsung_flagship(&self) -> bool {
        self.brand.starts_with("samsung")
            && self.model_starts(&[
                "SM-G9700",
                "SM-G970F",
                "SM-G950W",
                "SM-G960U",
                "SM-G9600",
                "SM-G970U",
                "SM-G970W",
                "SM-G9750",
                "SM-G975U",
                "SM-G975W",
                "SM-G9730",
                "SM-G973F",
                "SM-G973U",
                "SM-G973W",
                "SM-G977U",
                "SM-G981",
                "SM-G9860",
                "SM-G988B",
                "SM-G9880",
                "SM-N970U",
                "SM-N975F",
                "SM-N975W",
                "SM-N976V",
                "SM-N986B",
                "SM-N986N",
                "SM-N986U1",
                "SM-A516U",
                "SM-A525",
                "SM-A705YN",
                "SM-A715F",
                "SM-A526",
                "SM-A546",
                "SM-A556",
                "SM-G991B",
                "SM-G996B",
                "SM-G998",
                "SM-T976B",
                "SM-C9000",
                "SM-F916B",
                "SM-F926B",
                "SM-F936",
                "SM-F956B",
                "SM-F711B",
                "SM-F721B",
                "SM-F731B",
                "SM-F741B",
                "SM-X800",
                "SM-X900",
                "SM-G780F",
                "SM-G780G",
                "SM-S901",
                "SM-S906",
                "SM-S918B",
                "SM-S916",
                "SM-S911B",
                "SM-S921B",
                "SM-S926",
                "SM-S928",
                "SM-S937",
                "SM-S948",
                "SM-A336E",
                "SM-A356E",
                "SM-G736B",
                "SM-S266",
            ])
    }

    fn samsung_older(&self) -> bool {
        self.brand.starts_with("samsung")
            && self.model_starts(&[
                "SM-A705FN",
                "SM-G965U",
                "SM-G965W",
                "SM-G9650",
                "SM-G9658",
                "SM-G950U",
                "SM-G955U",
                "SM-G955W",
                "SM-G9550",
                "SM-N960",
            ])
    }

    fn sharp_aquos(&self) -> bool {
        self.brand.contains("Sharp") && (self.model == "SHV34" || self.model.contains("Aquos R"))
    }

    fn sony_walkman(&self) -> bool {
        self.brand == "SonyAudio"
            && (self.model_is(&["NW-A100Series", "NW-WM1AM2", "NW-ZX500Series"])
                || self.model_starts(&["NW-A300", "NW-ZX700"]))
    }

    fn sony_older(&self) -> bool {
        self.is("Sony", &["F8332", "Xperia Z3 Tablet Compact LTE"])
            || self.is("KDDI", &["SOV35", "SOV40", "SCV35", "SOV38"])
    }

    fn sony_xperia(&self) -> bool {
        let sony = self.is(
            "Sony",
            &[
                "G8441", "G8141", "G8142", "G8341", "H8266", "H8296", "702SO", "H3113", "H3123",
                "H8324", "H9436", "XQ-AT42", "XQ-AT51", "XQ-AT52", "XQ-BT52", "XQ-BQ52", "XQ-AS52",
                "XQ-BC52", "XQ-BC62", "XQ-BC72", "XQ-AT72", "XQ-CC72", "XQ-CT62", "XQ-CT72",
                "XQ-CQ62", "XQ-DC54", "XQ-DQ54", "XQ-DQ62", "XQ-DC72", "XQ-DQ72", "XQ-AS72",
                "J8110", "J9110", "J9210", "G8342",
            ],
        ) || (self.brand == "Sony"
            && self.model_starts(&["XQ-BE62", "XQ-CT5", "XQ-ES"]));
        sony || self.model_is(&["XQ-FS54", "XQ-FS44", "XQ-FS72"])
            || (self.brand.contains("docomo")
                && (self.model_is(&["SO-01K", "SO-02K", "SO-02J"])
                    || self.model.starts_with("SO-51")))
            || (self.brand.contains("dtab(Fujitsu)") && self.model == "d-41A")
            || (self.brand.contains("KDDI") && self.model.starts_with("SOG0"))
    }

    fn sony_z5_premium(&self) -> bool {
        self.is("Sony", &["E6653"])
    }

    fn vsmart(&self) -> bool {
        self.is("vsmart", &["Joy 3", "Live"])
    }

    fn xiaomi_hires(&self) -> bool {
        let brand = self.brand_lower();
        if brand != "xiaomi" && brand != "redmi" && brand != "blackshark" {
            return false;
        }
        let upper = self.model_upper();
        self.model_is(&["MI 6", "Mi MIX 2", "Mi MIX 3", "Redmi Note 6 Pro"])
            || upper.starts_with("MI 9")
            || upper.starts_with("REDMI K20")
            || upper.starts_with("REDMI K30")
            || self.model_lower().starts_with("redmi 8")
            || (self.model.starts_with("Mi Note 3") && self.sdk >= 28)
            || self.model_starts(&[
                "MI 8",
                "Mi A",
                "Redmi Note 7",
                "Redmi Note 8",
                "Redmi Note 5",
                "Redmi Note 9",
                "Redmi Note 10",
                "Mi Note 10",
                "Redmi 7",
                "Redmi S2",
                "MI CC",
                "Redmi 5A",
                "MIX",
                "POCO F1",
                "M2007J20",
                "M2007J3S",
                "M2007J17",
                "M2002J9G",
                "M2007J3SG",
                "M2101K",
                "M2102K1",
                "M2012",
                "Mi 10",
                "2107113S",
                "21051182",
                "POCOPHONE F1",
                "SHARK KLE-H0",
                "SHARK PAR-H0",
                "SHARK PRS-H0",
                "2109119DG",
                "23043RP",
                "23049RAD8C",
                "2312",
                "220111",
                "2201122",
                "220812",
                "23073RP",
                "24074",
                "24129PN",
            ])
    }

    fn xiaomi_hifi(&self) -> bool {
        let brand = self.brand_lower();
        if brand != "xiaomi" && brand != "redmi" {
            return false;
        }
        let upper = self.model_upper();
        self.model_is(&[
            "Mi MIX 2",
            "Mi MIX 3",
            "MI 6",
            "Mi Note 3",
            "Redmi Note 6 Pro",
            "Redmi Note 7",
        ]) || upper.starts_with("MI 9")
            || upper.starts_with("REDMI K20")
            || upper.starts_with("REDMI K30")
            || self.model_lower().starts_with("redmi 8")
            || self.model_starts(&[
                "MI MAX",
                "MI PAD 4",
                "MI 4",
                "MI 5",
                "MIX",
                "POCOPHONE F1",
                "POCO F1",
                "MI 8",
                "Mi A",
                "MI CC",
                "Redmi 5",
                "Redmi 6",
                "Redmi 7",
                "Redmi Note 8",
                "Redmi Note 3",
                "Redmi Note 5",
                "Redmi Note 9",
                "Redmi Note 10",
                "Mi Note 10",
                "Redmi 4",
                "Redmi S2",
                "Redmi Y1",
                "220333",
                "Redmi Note 4",
            ])
    }

    fn zte_axon_7(&self) -> bool {
        self.brand == "ZTE" && self.model_starts(&["ZTE A2017", "ZTE B2017", "Z982"])
    }

    fn zte_axon_10(&self) -> bool {
        self.brand == "ZTE" && self.model.starts_with("ZTE A2020")
    }

    fn ibasso(&self) -> bool {
        (self.brand == "Android" || self.brand == "iBasso")
            && self.model_starts(&[
                "DX150", "DX160", "DX170", "DX180", "DX200", "DX220", "DX240", "DX260", "DX270",
                "DX300", "DX3",
            ])
    }

    /// The players that take native DSD on the built-in DAC.
    fn native_dsd(&self) -> bool {
        let hiby = self.brand.starts_with("HiBy")
            && (self.model_starts(&["R4", "R6", "RS6", "RS8", "R8"])
                || (self.model.starts_with("R5") && self.sdk >= 27));
        let cayin = self.is("Cayin", &["N6MK2", "N6iii", "N7", "N8ii", "N8iii", "N30LE"]);
        hiby || self.brand.starts_with("EvoAria") || cayin
    }

    /// The highest DSD bit rate per channel the model takes as DoP, `None`
    /// for a model without DoP. The FiiO M players take DoP up to DSD128, the
    /// M11 at every rate, those with the qti brand none. The Astell&Kern
    /// players and the LG V30 and G8 families up to Android 9 take it at
    /// every rate.
    fn dop_max_bit_rate(&self) -> Option<u32> {
        let fiio = (self.fiio_m() || self.fiio_m2() || self.fiio_m3_s())
            && !(self.brand == "qti" && self.model_lower().starts_with("fiio"));
        if fiio {
            return Some(if self.model_lower() == "fiio m11" {
                u32::MAX
            } else {
                FIIO_DOP_MAX_BIT_RATE
            });
        }
        let lg = (self.lg_v30() || self.lg_g8()) && self.sdk <= LG_DOP_LAST_SDK;
        (lg || self.astell_kern()).then_some(u32::MAX)
    }

    /// The models whose audio policy does not tell the direct port reliably.
    fn ignores_policy(&self) -> bool {
        let brand = self.brand;
        self.lg_v30()
            || self.lg_v20()
            || self.pioneer_onkyo()
            || self.lg_g6()
            || self.model.starts_with("HTC One A9")
            || self.htc_10()
            || self.xiaomi_hifi()
            || self.sony_xperia()
            || self.sony_z5_premium()
            || self.sony_older()
            || self.sony_walkman()
            || self.is("WIKO", &["WIM Lite"])
            || self.lg_q_series()
            || self.motorola_older()
            || self.honor_duk()
            || (brand.starts_with("LeEco") && self.model == "LEX820")
            || self.nokia()
            || self.ibasso()
            || self.is("qcom", &["msm8909go"])
            || self.is("Bphone", &["Bphone B1114"])
            || self.sharp_aquos()
            || self.is("Sonim", &["XP8800"])
            || self.is("DOCOMO", &["F-02H"])
            || self.lg_g8()
            || self.cayin()
            || (brand == "lge" && self.model.starts_with("LG-TP260"))
            || self.meizu_16()
            || self.bq_aquaris()
            || self.vsmart()
            || self.realme()
            || self.model_starts(&["LG-H96", "Lenovo P2", "Lenovo X3"])
            || self.model_is(&["VS990", "DP-CMX1", "HUAWEI CAN-L11"])
            || self.fiio_x()
            || self.fiio_m()
            || self.fiio_m2()
            || self.fiio_m3_s()
            || self.lenovo_l78()
            || self.shanling()
            || (brand == "ZUK" && self.model == "ZUK Z2132")
            || self.zte_axon_7()
            || self.zte_axon_10()
            || self.cat_s61()
            || self.oppo()
            || self.nubia_red_magic()
            || (self.brand_lower() == "nubia" && self.model == "NX531J")
            || self.hiby()
            || self.lg_v60()
            || (brand == "Letv" && self.model.starts_with("X900"))
            || self.huawei_ele_stk()
            || self.honor_col()
            || self.huawei_mha_cmr()
            || self.astell_kern()
            || self.model == "vivo 1720"
            || self.model.starts_with("vivo 1725")
            || brand == "OnePlus"
            || self.is("HONOR", &["COR-L29", "STF-L09"])
            || brand == "essential"
            || self.xiaomi_hires()
            || self.model_starts(&[
                "SM-G930", "SM-G935", "SM-G925", "SM-G920", "SM-N950", "SM-N960", "SM-N970F",
                "SM-G960", "SM-G965F", "SM-G965N", "SM-J600F", "SM-A750", "SM-G950F", "SM-G955F",
                "SM-G950N",
            ])
            || self.samsung_older()
            || self.iqoo()
            || self.is("Fairphone", &["FP4"])
            || self.samsung_budget()
            || self.samsung_international()
            || self.samsung_flagship()
            || self.poco()
            || self.asus()
            || self.samsung_mid()
            || self.motorola_recent()
            || self.tempotec_mqa()
            || self.hisense()
            || self.vivo()
    }

    /// The output flags of the model, 0 for none.
    fn default_flags(&self) -> u32 {
        const DIRECT: u32 = AUDIO_OUTPUT_FLAG_DIRECT;
        const DIRECT_PCM: u32 = 0x2000;
        let brand = self.brand;
        if brand == "OnePlus" || self.lg_v30() || self.lg_g6() || self.lg_g8() || self.lg_v60() {
            return DIRECT;
        }
        if self.model == "DP-CMX1"
            || self.asus()
            || self.zte_axon_7()
            || self.model.starts_with("LG-H96")
            || self.model == "VS990"
        {
            return DIRECT | DIRECT_PCM;
        }
        if self.lg_v20() {
            return DIRECT;
        }
        if self.sony_z5_premium() || self.is("HONOR", &["STF-L09"]) {
            return DIRECT | DIRECT_PCM;
        }
        if self.honor_duk() || self.is("HONOR", &["COR-L29"]) || self.honor_col() {
            return DIRECT_PCM;
        }
        if self.fiio_m() {
            return 0x2;
        }
        if self.fiio_m2() || self.fiio_m3_s() {
            return DIRECT;
        }
        if self.model.starts_with("Redmi Note 3") || self.hiby_rs8_r6iii() {
            return DSD_FLAGS;
        }
        if self.model_starts(&["Redmi Note 4", "Lenovo P2"])
            || self.is("WIKO", &["WIM Lite"])
            || self.model == "vivo 1720"
        {
            return DIRECT;
        }
        if self.pioneer_onkyo() {
            return DIRECT | AUDIO_OUTPUT_FLAG_COMPRESS_OFFLOAD;
        }
        if self.model == "vivo Xplay6"
            || self.model_starts(&[
                "vivo 1725",
                "DX300",
                "DX260",
                "DX270",
                "DX240",
                "DX220",
                "DX3",
                "DX170",
                "DX180",
            ])
            || brand == "essential"
            || self.lg_q_series()
            || self.bq_aquaris()
            || self.htc_10()
            || (brand.starts_with("LeEco") && self.model == "LEX820")
            || self.nokia()
            || self.is("Bphone", &["Bphone B1114"])
            || self.sharp_aquos()
            || self.fiio_x()
            || self.iqoo()
            || self.cat_s61()
            || self.zte_axon_10()
            || self.lenovo_l78()
            || self.motorola_recent()
            || self.hiby()
            || self.hisense()
            || self.vivo()
            || self.tempotec_mqa()
        {
            return DIRECT;
        }
        if self.model.starts_with("Lenovo X3") {
            return 0x4031;
        }
        if (self.model == "MI 5s Plus" && self.sdk >= 26)
            || self.xiaomi_hires()
            || self.sony_xperia()
            || self.sony_walkman()
            || self.realme()
            || self.sony_older()
            || self.cayin()
            || self.meizu_16()
            || self.vsmart()
            || self.oppo()
            || self.poco()
            || self.nubia_red_magic()
            || self.is("Fairphone", &["FP4"])
            || self.samsung_flagship()
            || self.samsung_international()
            || self.samsung_budget()
            || self.samsung_mid()
            || self.samsung_older()
            || self.xiaomi_hifi()
            || self.huawei_mha_cmr()
        {
            return DIRECT;
        }
        if self.model.starts_with("Boost3") {
            return 0x2;
        }
        if self.is("qcom", &["msm8909go"]) || self.astell_kern() {
            return 0x8;
        }
        0
    }

    /// The format of the model when the user leaves it on
    /// automatic, given the format of the direct port of the policy; 0 for
    /// none.
    fn auto_format(&self, policy_format: Option<u32>) -> u32 {
        let brand = self.brand;
        if self.model == "DP-CMX1" {
            return AUDIO_FORMAT_PCM_16_BIT;
        }
        if self.model.starts_with("LG-H96")
            || self.model == "VS990"
            || self.lg_g8()
            || self.samsung_mid()
        {
            return AUDIO_FORMAT_PCM_24_BIT_PACKED;
        }
        if self.sony_z5_premium()
            || self.motorola_older()
            || (brand == "Letv" && self.model.starts_with("X900"))
            || (self.brand_lower() == "nubia" && self.model == "NX531J")
        {
            return AUDIO_FORMAT_PCM_16_BIT;
        }
        if self.fiio_x()
            || self.fiio_m()
            || self.motorola_recent()
            || self.vivo()
            || self.fiio_m2()
            || self.fiio_m3_s()
            || self.astell_kern()
        {
            return AUDIO_FORMAT_PCM_32_BIT;
        }
        if self.model.starts_with("Redmi Note 3") {
            return RESAMPLED_DSD_FORMAT;
        }
        if self.model == "vivo Xplay6" || self.model.starts_with("Boost3") {
            return AUDIO_FORMAT_PCM_32_BIT;
        }
        if self.huawei_ele_stk() {
            return AUDIO_FORMAT_PCM_FLOAT;
        }
        if self.hiby_rs8_r6iii() {
            return HIBY_PCM_FORMAT;
        }
        if self.hiby()
            || self.tempotec_mqa()
            || self.model.starts_with("M2007J3SG")
            || (self.sony_xperia() && self.model != "SO-02J")
            || self.samsung_flagship()
            || self.samsung_international()
            || self.sony_walkman()
            || self.honor_col()
            || self.ibasso()
        {
            return AUDIO_FORMAT_PCM_32_BIT;
        }
        if self.honor_duk() || self.cayin() || self.huawei_mha_cmr() {
            return AUDIO_FORMAT_PCM_8_24_BIT;
        }
        if let Some(format) = policy_format.filter(|format| *format > 0)
            && !self.ignores_policy()
        {
            return format;
        }
        if brand == "OnePlus"
            && (self.device.starts_with("OnePlus9") || self.device.starts_with("OP5155L1"))
        {
            return AUDIO_FORMAT_PCM_32_BIT;
        }
        0
    }

    /// The rates the built-in DAC takes on the model.
    fn rates(&self) -> Vec<u32> {
        let brand_lower = self.brand_lower();
        let model_lower = self.model_lower();
        let rates: &[u32] = if self.asus() && self.model.starts_with("ASUS_I006D") {
            &RATES_44_TO_384
        } else if self.model_starts(&["LG-H93", "LGM-V300", "V300"])
            || self.model_contains(&[
                "LS998", "LS996", "VS996", "US998", "H933", "H932PR", "LG-US998", "L-01K",
            ])
        {
            &RATES_22_TO_384
        } else if self.lg_v30()
            || self.lg_g8()
            || self.lg_v60()
            || self.iqoo()
            || self.meizu_16()
            || self.model.starts_with("2107113S")
        {
            &RATES_44_TO_384
        } else if (brand_lower.starts_with("hiby") && self.model.starts_with("R8"))
            || brand_lower.starts_with("hibydigi")
            || self.brand.starts_with("EvoAria")
        {
            &RATES_44_TO_768
        } else if brand_lower.starts_with("hiby") && self.model.starts_with("RS8") {
            &RATES_44_TO_1536
        } else if self.model_starts(&[
            "SM-N950",
            "SM-G975F",
            "vivo 1725",
            "M2007J3S",
            "M2101K",
            "ONEPLUS A5000",
            "Redmi Note 9",
            "POCOPHONE F1",
            "POCO F1",
            "M2007J20",
            "LM-Q927",
        ]) || self.model_is(&["vivo 1720", "NW-ZX500Series", "LM-Q910"])
            || self.model.contains("Aquos R")
            || self.samsung_older()
            || self.samsung_flagship()
            || self.samsung_mid()
            || (self.bq_aquaris() && self.model == "Aquaris X2")
            || self.hiby()
            || self.tempotec_mqa()
            || (self.nokia() && !self.model.starts_with("TA-1021"))
            || self.is("Sonim", &["XP8800"])
            || self.cayin()
            || self.realme()
            || self.oppo()
            || self.cat_s61()
            || self.zte_axon_10()
            || self.vivo()
            || self.poco()
            || self.brand == "essential"
        {
            &RATES_32_TO_384
        } else if self.samsung_international() {
            &[44_100, 48_000, 96_000, 192_000, 384_000]
        } else if self.fiio_x() || self.fiio_m() {
            if model_lower.starts_with("fiio m15")
                || self.brand == "qti"
                || model_lower.starts_with("fiio s15")
            {
                &RATES_44_TO_768
            } else {
                &RATES_44_TO_384
            }
        } else if brand_lower == "qti" && model_lower.starts_with("fiio m27") {
            &RATES_44_TO_768
        } else if self.fiio_m2() {
            &RATES_44_TO_384
        } else if self.fiio_m3_s() || self.astell_kern() {
            &RATES_44_TO_768
        } else if self.pioneer_onkyo() {
            &[44_100, 48_000, 96_000, 192_000]
        } else if self.sony_xperia() || self.honor_col() {
            &RATES_44_TO_384
        } else if self.honor_duk() || self.huawei_mha_cmr() {
            &[48_000, 96_000, 192_000]
        } else if brand_lower == "xiaomi" {
            let upper = self.model_upper();
            let hires = self.model_is(&[
                "MI 6",
                "Mi MIX 2",
                "Mi MIX 3",
                "Mi Note 3",
                "Redmi Note 6 Pro",
                "MIX 2S",
            ]) || upper.starts_with("MI 9")
                || upper.starts_with("REDMI K20")
                || upper.starts_with("REDMI K30")
                || self.model_starts(&[
                    "MI 8",
                    "Redmi Note 7",
                    "Redmi Note 8",
                    "Redmi Note 5",
                    "MI PAD 4",
                    "MI CC",
                ]);
            if hires {
                &RATES_32_TO_384
            } else {
                &RATES_44_TO_384
            }
        } else if self.model_is(&["DX150", "DX160", "DX170"]) || self.model.starts_with("DX300") {
            &RATES_44_TO_384
        } else if self.model_is(&["DX180", "DX200"])
            || self.model_starts(&["DX220", "DX240", "DX260", "DX270", "DX320", "DX340"])
        {
            &RATES_44_TO_768
        } else if self.shanling() && self.model.starts_with("Shanling M3") {
            &RATES_44_TO_384
        } else if self.shanling()
            && (self.model_starts(&["Shanling M7", "M7"]) || self.brand.starts_with("ONIX"))
        {
            &RATES_44_TO_768
        } else if self.shanling() {
            &RATES_44_TO_1536
        } else {
            &RATES_22_TO_384[..8]
        };
        rates.to_vec()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn system(brand: &str, model: &str, sdk_int: i32) -> SystemInfo {
        SystemInfo {
            sdk_int,
            release: String::new(),
            manufacturer: brand.to_owned(),
            brand: brand.to_owned(),
            model: model.to_owned(),
            device: String::new(),
            fingerprint: String::new(),
            output_sample_rate: None,
            output_frames_per_buffer: None,
            native_output_sample_rate: 48_000,
            music_volume: 0,
            music_volume_max: 15,
            direct_profiles: None,
        }
    }

    pub(crate) fn no_policy() -> AudioPolicy {
        AudioPolicy {
            files: Vec::new(),
            outputs: Vec::new(),
        }
    }

    #[test]
    fn lg_v20_plays_24_bit_packed_direct() {
        let system = system("lge", "LG-VS995", 34);
        let plan = Plan::new(&system, &no_policy(), &Options::default(), 96_000, false).unwrap();
        assert_eq!(plan.format, AUDIO_FORMAT_PCM_24_BIT_PACKED);
        assert_eq!(plan.sample, Sample::Pcm(SampleFormat::I24Packed));
        assert_eq!(plan.flags, AUDIO_OUTPUT_FLAG_DIRECT);
        assert_eq!(plan.frame_count, 38_400);
    }

    #[test]
    fn hiby_takes_native_dsd_at_a_quarter_of_the_byte_rate() {
        let system = system("HiBy", "R6III", 33);
        let formats = Formats::new(&system, &no_policy(), &Options::default()).unwrap();
        assert_eq!(formats.dsd_bit_rates, [2_822_400, 5_644_800, 11_289_600]);
        let plan = Plan::new(&system, &no_policy(), &Options::default(), 352_800, true).unwrap();
        assert_eq!(
            (plan.rate, plan.format, plan.flags),
            (88_200, AUDIO_FORMAT_DSD, 0x31)
        );
        let off = Options {
            native_dsd: false,
            ..Options::default()
        };
        assert!(Plan::new(&system, &no_policy(), &off, 352_800, true).is_err());
    }

    fn dop_bit_rates(brand: &str, model: &str, sdk_int: i32, options: &Options) -> Vec<u32> {
        Formats::new(&system(brand, model, sdk_int), &no_policy(), options)
            .unwrap()
            .dop_bit_rates
    }

    #[test]
    fn lg_v30_and_g8_families_carry_dop_up_to_android_9() {
        let options = Options::default();
        // V30, V40, G7, V50, V50S, G8 and G8X, all up to 384 kHz.
        for model in [
            "LG-H930", "LM-V405", "LM-G710", "LM-V450", "LM-V510", "LM-G820", "LM-G850",
        ] {
            assert_eq!(
                dop_bit_rates("lge", model, 28, &options),
                [2_822_400, 5_644_800],
                "{model}"
            );
            assert!(
                dop_bit_rates("lge", model, 29, &options).is_empty(),
                "{model}"
            );
        }
        let plan = Plan::new(
            &system("lge", "LG-H930", 28),
            &no_policy(),
            &options,
            352_800,
            false,
        )
        .unwrap();
        assert_eq!(
            (plan.rate, plan.format, plan.sample),
            (
                352_800,
                AUDIO_FORMAT_PCM_24_BIT_PACKED,
                Sample::Pcm(SampleFormat::I24Packed)
            )
        );
    }

    #[test]
    fn fiio_m_players_carry_dop_up_to_dsd128_and_astell_kern_at_every_rate() {
        let options = Options::default();
        // The M11 and the M15, which opens up to 768 kHz, on any Android.
        for model in ["FiiO M11", "FiiO M15", "FiiO M3K"] {
            assert_eq!(
                dop_bit_rates("FiiO", model, 33, &options),
                [2_822_400, 5_644_800],
                "{model}"
            );
        }
        assert_eq!(
            dop_bit_rates("AstellnKern", "SP3000", 33, &options),
            [2_822_400, 5_644_800, 11_289_600]
        );
        assert!(dop_bit_rates("AstellnKern", "AK70", 33, &options).is_empty());
    }

    #[test]
    fn dop_needs_a_24_bit_carrier() {
        let format = |audio_format: u32| Options {
            audio_format,
            ..Options::default()
        };
        assert_eq!(
            dop_bit_rates("lge", "LG-H930", 28, &format(AUDIO_FORMAT_PCM_32_BIT)),
            [2_822_400, 5_644_800]
        );
        for audio_format in [
            AUDIO_FORMAT_PCM_16_BIT,
            AUDIO_FORMAT_PCM_FLOAT,
            AUDIO_FORMAT_PCM_8_24_BIT,
        ] {
            assert!(dop_bit_rates("lge", "LG-H930", 28, &format(audio_format)).is_empty());
        }
    }

    #[test]
    fn other_phones_and_players_carry_no_dop() {
        let options = Options::default();
        // A phone off the table, the FiiO M players of the qti brand, and the
        // LG phones outside the V30 and G8 families: G6, V20 and V60.
        assert!(dop_bit_rates("samsung", "SM-G973F", 28, &options).is_empty());
        for model in ["FiiO M27", "FiiO M11 Plus"] {
            assert!(
                dop_bit_rates("qti", model, 30, &options).is_empty(),
                "{model}"
            );
        }
        for model in ["LG-H870", "LG-H990", "LM-V600"] {
            assert!(
                dop_bit_rates("lge", model, 26, &options).is_empty(),
                "{model}"
            );
        }
        for (brand, model) in [("HiBy", "R6III"), ("Cayin", "N6iii")] {
            let formats = Formats::new(&system(brand, model, 28), &no_policy(), &options).unwrap();
            assert_eq!(
                formats.dsd_bit_rates,
                [2_822_400, 5_644_800, 11_289_600],
                "{model}"
            );
            assert!(formats.dop_bit_rates.is_empty(), "{model}");
        }
    }
}
