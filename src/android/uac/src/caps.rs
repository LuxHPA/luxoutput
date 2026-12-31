// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a device can play, derived from its descriptors, the rates its
//! clocks report and its quirks.

use std::fmt;
use std::time::Duration;

use luxoutput_pack::{DsdWord, WireFormat};

use crate::audio::{AudioFunction, StreamingAlt, Uac1Rates};
use crate::control::Subrange;
use crate::quirks::Quirks;

/// Sample rates a range may expand to, besides its own end points.
const STANDARD_RATES: &[u32] = &[
    8000, 11025, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 128000, 176400,
    192000, 352800, 384000, 705600, 768000, 1411200, 1536000,
];

/// The DSD multiple (64 for DSD64, 128 for DSD128...) of a DSD bit rate, if
/// it is one from DSD64 up.
pub fn dsd_multiple(rate: u32) -> Option<u32> {
    [44100, 48000].iter().find_map(|base| {
        let multiple = rate / base;
        (rate.is_multiple_of(*base) && multiple >= 64 && multiple.is_power_of_two())
            .then_some(multiple)
    })
}

/// A format the device plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// Linear PCM with `bits` valid bits per sample.
    Pcm { rate: u32, bits: u8 },
    /// DSD over PCM at the given DSD bit rate.
    Dop { rate: u32 },
    /// Native DSD at the given DSD bit rate.
    Dsd { rate: u32 },
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Format::Pcm { rate, bits } => write!(f, "PCM {rate} Hz {bits} bit"),
            Format::Dop { rate } => write!(f, "DoP DSD{} ({rate} Hz)", dsd_label(rate)),
            Format::Dsd { rate } => write!(f, "native DSD{} ({rate} Hz)", dsd_label(rate)),
        }
    }
}

fn dsd_label(rate: u32) -> String {
    match dsd_multiple(rate) {
        Some(multiple) if rate.is_multiple_of(48000) && !rate.is_multiple_of(44100) => {
            format!("{multiple}x48k")
        }
        Some(multiple) => multiple.to_string(),
        None => "?".into(),
    }
}

/// One way to play: an alternate setting, the rates it plays at and how the
/// samples go on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamFormat {
    pub interface: u8,
    pub alt_setting: u8,
    pub channels: u8,
    pub wire: WireFormat,
    /// Rates of the clock, in Hz; for DSD the clock runs at the DSD bit rate
    /// divided by the bits each channel carries in a frame.
    pub clock_rates: Vec<u32>,
}

impl StreamFormat {
    /// Rate of the format at a clock rate.
    pub fn format_at(&self, clock_rate: u32) -> Format {
        match self.wire {
            WireFormat::Pcm { bits, .. } => Format::Pcm {
                rate: clock_rate,
                bits,
            },
            WireFormat::Dop { .. } => Format::Dop {
                rate: clock_rate * 16,
            },
            WireFormat::Dsd { word, .. } => Format::Dsd {
                rate: clock_rate * 8 * word.bytes() as u32,
            },
        }
    }

    /// Clock rate for a format, if this stream format plays it.
    pub fn clock_rate_for(&self, format: Format) -> Option<u32> {
        let clock = match (self.wire, format) {
            (WireFormat::Pcm { bits, .. }, Format::Pcm { rate, bits: wanted })
                if bits == wanted =>
            {
                rate
            }
            (WireFormat::Dop { .. }, Format::Dop { rate })
                if rate % 16 == 0 && dsd_multiple(rate).is_some() =>
            {
                rate / 16
            }
            (WireFormat::Dsd { word, .. }, Format::Dsd { rate })
                if dsd_multiple(rate).is_some() =>
            {
                let bits = 8 * word.bytes() as u32;
                if rate % bits != 0 {
                    return None;
                }
                rate / bits
            }
            _ => return None,
        };
        self.clock_rates.contains(&clock).then_some(clock)
    }

    /// Every format this stream format plays.
    pub fn formats(&self) -> Vec<Format> {
        self.clock_rates
            .iter()
            .map(|rate| self.format_at(*rate))
            .filter(|format| match format {
                Format::Pcm { .. } => true,
                Format::Dop { rate } | Format::Dsd { rate } => dsd_multiple(*rate).is_some(),
            })
            .collect()
    }
}

/// Everything a device plays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub streams: Vec<StreamFormat>,
}

/// Expands rate subranges to the rates they contain, as Linux does
/// (`parse_uac2_sample_rate_range`): every step of a range from its
/// minimum, its minimum alone without a step, up to 1024 rates. A range of
/// step 1 is continuous and takes the place of every other: the standard
/// rates it holds.
pub fn expand_ranges(ranges: &[Subrange<u32>]) -> Vec<u32> {
    let mut rates = Vec::new();
    'ranges: for range in ranges {
        let negative = [range.min, range.max, range.res]
            .iter()
            .any(|value| *value > i32::MAX as u32);
        if negative || range.max < range.min {
            continue;
        }
        if range.res == 1 {
            return continuous(range.min, range.max);
        }
        let mut rate = range.min;
        while rate <= range.max {
            rates.push(rate);
            if rates.len() >= 1024 {
                break 'ranges;
            }
            if range.res == 0 {
                break;
            }
            rate += range.res;
        }
    }
    rates.sort_unstable();
    rates.dedup();
    rates
}

/// The standard rates of a continuous range.
fn continuous(min: u32, max: u32) -> Vec<u32> {
    STANDARD_RATES
        .iter()
        .copied()
        .filter(|rate| (min..=max).contains(rate))
        .collect()
}

/// Packets every 2^shift bus intervals for an isochronous `bInterval`, as
/// Linux takes it (`snd_usb_parse_datainterval`): at high speed from 1 to
/// 4, every packet otherwise.
pub(crate) fn interval_shift(high_speed: bool, interval: u8) -> u32 {
    match interval {
        1..=4 if high_speed => interval as u32 - 1,
        _ => 0,
    }
}

/// Time from a packet to the next when they go every 2^`shift` bus
/// intervals: microframes of 125 µs at high speed, frames of 1 ms
/// otherwise.
pub fn packet_interval(high_speed: bool, shift: u32) -> Duration {
    Duration::from_micros(if high_speed { 125 } else { 1000 } << shift)
}

/// Packets in a second when they go every 2^`shift` bus intervals.
pub(crate) fn packets_per_second(high_speed: bool, shift: u32) -> u32 {
    1_000_000 / packet_interval(high_speed, shift).as_micros() as u32
}

/// Most frames of `frame_bytes` on the wire a packet of the alternate
/// setting holds; a device that wants the length of each packet in front
/// of it leaves 4 bytes less.
pub(crate) fn max_frames(alt: &StreamingAlt, frame_bytes: usize, quirks: &Quirks) -> u32 {
    let header = if quirks.tx_length() { 4 } else { 0 };
    (alt.max_payload.saturating_sub(header) / frame_bytes.max(1)) as u32
}

impl Capabilities {
    /// Derives the capabilities from the clock rates of each alternate
    /// setting, by interface and alternate setting number.
    pub fn derive(
        function: &AudioFunction,
        quirks: &Quirks,
        alt_rates: &[((u8, u8), Vec<u32>)],
    ) -> Self {
        let mut streams = Vec::new();
        for alt in function.alts.iter().filter(|alt| alt.is_playback()) {
            let rates: Vec<u32> = alt_rates
                .iter()
                .find(|(key, _)| *key == (alt.interface, alt.alt_setting))
                .map(|(_, rates)| rates.as_slice())
                .unwrap_or_default()
                .to_vec();
            if rates.is_empty() {
                continue;
            }
            let last_alt = function
                .alts
                .iter()
                .filter(|other| other.interface == alt.interface)
                .map(|other| other.alt_setting)
                .max()
                .unwrap_or(alt.alt_setting);
            let quirk_dsd = quirks.native_dsd(alt.alt_setting, last_alt);
            let stream = |wire| StreamFormat {
                interface: alt.interface,
                alt_setting: alt.alt_setting,
                channels: alt.channels,
                wire,
                clock_rates: rates.clone(),
            };
            let native = |word: DsdWord, bit_reversed: bool| {
                let mut native = stream(WireFormat::Dsd { word, bit_reversed });
                if let Some(most) = quirks.native_dsd_multiple() {
                    native.clock_rates.retain(|clock| {
                        dsd_multiple(clock * 8 * word.bytes() as u32)
                            .is_some_and(|multiple| multiple <= most)
                    });
                }
                native
            };
            if let Some(dsd) = quirk_dsd {
                streams.push(native(dsd.word, dsd.bit_reversed));
            } else if alt.raw_data && quirks.raw_data_dsd() && alt.subslot == 4 {
                streams.push(native(DsdWord::U32Be, false));
            }
            // As Linux, the subslot gives the sample format; a resolution
            // that does not fit it counts as the whole subslot.
            if alt.pcm && (1..=4).contains(&alt.subslot) {
                let bits = match alt.bits {
                    bits @ 1.. if bits <= 8 * alt.subslot => bits,
                    _ => 8 * alt.subslot,
                };
                streams.push(stream(WireFormat::Pcm {
                    subslot: alt.subslot,
                    bits,
                    big_endian: alt.big_endian,
                }));
                if !alt.big_endian
                    && alt.subslot >= 3
                    && bits >= 24
                    && quirk_dsd.is_none()
                    && (alt.subslot == 3 || !quirks.dop_24_bit())
                {
                    streams.push(stream(WireFormat::Dop {
                        subslot: alt.subslot,
                    }));
                }
            }
        }
        Capabilities { streams }
    }

    /// Every format the device plays, without repeats.
    pub fn formats(&self) -> Vec<Format> {
        let mut formats: Vec<Format> = self
            .streams
            .iter()
            .flat_map(StreamFormat::formats)
            .collect();
        formats.sort_by_key(|format| match *format {
            Format::Pcm { rate, bits } => (0, bits as u32, rate),
            Format::Dop { rate } => (1, 0, rate),
            Format::Dsd { rate } => (2, 0, rate),
        });
        formats.dedup();
        formats
    }

    /// The stream formats that play `format` on `channels` channels, and
    /// their clock rates, best first. PCM avoids the alternate settings
    /// reserved for native DSD when another one fits; DoP prefers 24-bit
    /// samples.
    pub fn candidates(&self, format: Format, channels: u8) -> Vec<(&StreamFormat, u32)> {
        let reserved: Vec<(u8, u8)> = self
            .streams
            .iter()
            .filter(|stream| matches!(stream.wire, WireFormat::Dsd { .. }))
            .map(|stream| (stream.interface, stream.alt_setting))
            .collect();
        let mut candidates: Vec<(&StreamFormat, u32)> = self
            .streams
            .iter()
            .filter(|stream| stream.channels == channels)
            .filter_map(|stream| stream.clock_rate_for(format).map(|clock| (stream, clock)))
            .collect();
        candidates.sort_by_key(|(stream, _)| {
            let is_reserved = reserved.contains(&(stream.interface, stream.alt_setting))
                && !matches!(stream.wire, WireFormat::Dsd { .. });
            let width = match stream.wire {
                WireFormat::Dop { subslot } => (subslot != 3) as u8,
                _ => 0,
            };
            (is_reserved, width)
        });
        candidates
    }

    /// The best stream format that plays `format` on `channels` channels,
    /// and its clock rate.
    pub fn select(&self, format: Format, channels: u8) -> Option<(&StreamFormat, u32)> {
        self.candidates(format, channels).into_iter().next()
    }
}

/// The clock rates of a USB Audio 1.0 alternate setting.
pub(crate) fn uac1_alt_rates(alt: &StreamingAlt) -> Vec<u32> {
    match &alt.uac1_rates {
        Some(Uac1Rates::Discrete(rates)) => {
            let mut rates = rates.clone();
            rates.sort_unstable();
            rates.dedup();
            rates
        }
        Some(Uac1Rates::Continuous { min, max }) => continuous(*min, *max),
        None => Vec::new(),
    }
}

impl fmt::Display for Capabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for stream in &self.streams {
            writeln!(
                f,
                "interface {} alt {} {} ch {:?}: {}",
                stream.interface,
                stream.alt_setting,
                stream.channels,
                stream.wire,
                stream
                    .formats()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::Descriptors;

    /// Bit rate of DSD64 in the 44.1 kHz family.
    const DSD64: u32 = 44100 * 64;

    const E1DA: &[u8] = include_bytes!("../tests/fixtures/e1da-9039s.bin");
    const E1DA_CLOCK_RANGE: &[u8] = include_bytes!("../tests/fixtures/e1da-9039s-clock5-range.bin");

    fn e1da_with(quirks: &Quirks) -> Capabilities {
        let descriptors = Descriptors::parse(E1DA).unwrap();
        let function = AudioFunction::parse(&descriptors.configurations[0], false, quirks).unwrap();
        let ranges = crate::control::parse_rate_ranges(E1DA_CLOCK_RANGE);
        let rates = expand_ranges(&ranges);
        let alt_rates: Vec<_> = function
            .alts
            .iter()
            .map(|alt| ((alt.interface, alt.alt_setting), rates.clone()))
            .collect();
        Capabilities::derive(&function, quirks, &alt_rates)
    }

    fn e1da() -> Capabilities {
        e1da_with(&Quirks::lookup(0x2fc6, 0x6013, 0x0201, None))
    }

    const E1DA_RATES: [u32; 8] = [44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000];

    #[test]
    fn e1da_pcm() {
        let capabilities = e1da();
        for bits in [16, 24, 32] {
            for rate in E1DA_RATES {
                assert!(
                    capabilities.formats().contains(&Format::Pcm { rate, bits }),
                    "{rate} {bits}"
                );
            }
        }
        let (stream, clock) = capabilities
            .select(
                Format::Pcm {
                    rate: 384000,
                    bits: 24,
                },
                2,
            )
            .unwrap();
        assert_eq!((stream.alt_setting, clock), (2, 384000));
        assert_eq!(
            stream.wire,
            WireFormat::Pcm {
                subslot: 3,
                bits: 24,
                big_endian: false
            }
        );
        assert!(
            capabilities
                .select(
                    Format::Pcm {
                        rate: 768000,
                        bits: 32
                    },
                    2
                )
                .is_none()
        );
        assert!(
            capabilities
                .select(
                    Format::Pcm {
                        rate: 44100,
                        bits: 32
                    },
                    6
                )
                .is_none()
        );
    }

    #[test]
    fn e1da_dsd() {
        let capabilities = e1da();
        let dsd: Vec<_> = capabilities
            .formats()
            .into_iter()
            .filter(|f| !matches!(f, Format::Pcm { .. }))
            .collect();
        assert_eq!(
            dsd,
            [
                Format::Dop { rate: DSD64 },
                Format::Dop { rate: 3_072_000 },
                Format::Dop { rate: DSD64 * 2 },
                Format::Dop { rate: 6_144_000 },
                Format::Dsd { rate: DSD64 },
                Format::Dsd { rate: 3_072_000 },
                Format::Dsd { rate: DSD64 * 2 },
                Format::Dsd { rate: 6_144_000 },
                Format::Dsd { rate: DSD64 * 4 },
                Format::Dsd { rate: 12_288_000 },
            ]
        );
        let (stream, clock) = capabilities
            .select(Format::Dsd { rate: DSD64 * 4 }, 2)
            .unwrap();
        assert_eq!((stream.alt_setting, clock), (4, 352800));
        assert_eq!(
            stream.wire,
            WireFormat::Dsd {
                word: DsdWord::U32Be,
                bit_reversed: false
            }
        );
        let (stream, clock) = capabilities.select(Format::Dop { rate: DSD64 }, 2).unwrap();
        assert_eq!((stream.alt_setting, clock), (2, 176400));
        assert!(
            capabilities
                .select(Format::Dop { rate: DSD64 * 4 }, 2)
                .is_none()
        );
    }

    #[test]
    fn raw_data_needs_a_quirk() {
        let capabilities = e1da_with(&Quirks::lookup(0x1234, 0x5678, 0, None));
        assert!(
            capabilities
                .formats()
                .iter()
                .all(|f| !matches!(f, Format::Dsd { .. }))
        );
    }

    #[test]
    fn dsd_multiples() {
        assert_eq!(dsd_multiple(2_822_400), Some(64));
        assert_eq!(dsd_multiple(12_288_000), Some(256));
        assert_eq!(dsd_multiple(1_411_200), None);
        assert_eq!(dsd_multiple(3_000_000), None);
    }

    #[test]
    fn ranges_expand_by_their_steps() {
        let rates = expand_ranges(&[
            Subrange {
                min: 44100,
                max: 44100,
                res: 0,
            },
            Subrange {
                min: 48000,
                max: 192000,
                res: 48000,
            },
        ]);
        assert_eq!(rates, [44100, 48000, 96000, 144000, 192000]);
    }
}
