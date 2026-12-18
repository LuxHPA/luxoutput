// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Rate tracking of an asynchronous sink: decoding of the feedback the DAC
//! sends, and the packet sizes that follow it.
//!
//! Rates are kept in Q16.16 frames per bus interval: per microframe (125 µs)
//! at high speed and above, per frame (1 ms) at full speed.

use crate::quirks::FeedbackFix;

/// Nominal rate in Q16.16 frames per bus interval, as Linux computes it
/// (`get_usb_full_speed_rate`, `get_usb_high_speed_rate`).
pub fn nominal_q16(rate: u32, high_speed: bool) -> u32 {
    let shift = if high_speed { 10 } else { 13 };
    ((((rate as u64) << shift) + 62) / 125) as u32
}

/// Converts a Q16.16 rate per bus interval to frames per second.
pub fn q16_to_hz(value: f64, high_speed: bool) -> f64 {
    let intervals_per_second = if high_speed { 8000.0 } else { 1000.0 };
    value * intervals_per_second / 65536.0
}

/// Feedback state: the rate in use, how the device encodes its feedback and
/// statistics of what it sent once settled.
#[derive(Clone, Debug)]
pub struct Feedback {
    nominal: u32,
    highest: u32,
    shift: Option<i32>,
    value: u32,
    pub accepted: u64,
    pub rejected: u64,
    settle: u64,
    /// Accepted values after the first `settle`, which the statistics cover.
    pub measured: u64,
    pub min: u32,
    pub max: u32,
    sum: u128,
    fix: FeedbackFix,
    /// Packets still to ignore at the start.
    skip: u32,
}

impl Feedback {
    /// Starts at the nominal rate; values above `highest`, the most the
    /// endpoint carries, are rejected. The first `settle` accepted values,
    /// sent while the DAC fills its buffer, stay out of the statistics; the
    /// first `skip` packets, which some devices send wrong, are ignored, and
    /// `fix` corrects what the device is known to get wrong.
    pub fn new(nominal: u32, highest: u32, settle: u64, fix: FeedbackFix, skip: u32) -> Self {
        Feedback {
            nominal,
            highest,
            shift: None,
            value: nominal,
            accepted: 0,
            rejected: 0,
            settle,
            measured: 0,
            min: u32::MAX,
            max: 0,
            sum: 0,
            fix,
            skip,
        }
    }

    /// The rate in use, Q16.16 frames per bus interval.
    pub fn value(&self) -> u32 {
        self.value
    }

    /// The detected encoding shift: how far the raw values are moved to
    /// reach Q16.16.
    pub fn shift(&self) -> Option<i32> {
        self.shift
    }

    /// Mean of the measured values.
    pub fn mean(&self) -> Option<f64> {
        (self.measured > 0).then(|| self.sum as f64 / self.measured as f64)
    }

    fn accept(&mut self, value: u32) -> Option<u32> {
        let (lowest, highest) = if self.fix == FeedbackFix::Raw {
            (1 << 16, self.highest)
        } else {
            (
                self.nominal - self.nominal / 10 * 3,
                self.highest.min(self.nominal + self.nominal / 5 * 2),
            )
        };
        if value < lowest || value > highest {
            self.rejected += 1;
            return None;
        }
        self.value = value;
        self.measure(value);
        Some(value)
    }

    fn measure(&mut self, value: u32) {
        self.accepted += 1;
        if self.accepted > self.settle {
            self.measured += 1;
            self.min = self.min.min(value);
            self.max = self.max.max(value);
            self.sum += value as u128;
        }
    }

    /// Takes one feedback packet, as Linux does
    /// (`snd_usb_handle_sync_urb`): 10.14 at full speed, 16.16 at high speed.
    /// Many devices get the format wrong, so the first value is shifted until
    /// it lies within nominal −1/4 … +1/2, and the shift is kept; values
    /// outside 0.7 … 1.4 times the nominal rate, or above the highest, are
    /// ignored and make the next value detect the shift again. Of 3 bytes 24
    /// bits count, of more 28.
    pub fn update(&mut self, packet: &[u8]) -> Option<u32> {
        let raw = match packet.len() {
            0..=2 => return None,
            3 => u32::from_le_bytes([packet[0], packet[1], packet[2], 0]),
            _ => u32::from_le_bytes([packet[0], packet[1], packet[2], packet[3]]) & 0x0fff_ffff,
        };
        if self.skip > 0 {
            self.skip -= 1;
            return None;
        }
        if raw == 0 {
            return None;
        }
        let nominal = self.nominal;
        let mut value = if self.fix == FeedbackFix::Raw {
            raw
        } else if self.fix == FeedbackFix::Tenor {
            if raw < nominal.saturating_sub(0x8000) {
                raw + 0xf000
            } else if raw > nominal + 0x8000 {
                raw - 0xf000
            } else {
                raw
            }
        } else {
            let mut value = raw as u64;
            match self.shift {
                Some(shift) if shift >= 0 => value <<= shift,
                Some(shift) => value >>= -shift,
                None => {
                    let mut shift = 0;
                    while value < (nominal - nominal / 4) as u64 {
                        value <<= 1;
                        shift += 1;
                    }
                    while value > (nominal + nominal / 2) as u64 {
                        value >>= 1;
                        shift -= 1;
                    }
                    self.shift = Some(shift);
                }
            }
            value.min(u32::MAX as u64) as u32
        };
        if self.fix == FeedbackFix::Snap && value.abs_diff(nominal) > nominal / 128 {
            value = nominal;
        }
        let accepted = self.accept(value);
        if accepted.is_none() {
            self.shift = None;
        }
        accepted
    }

    /// Takes the frames of the `packets` packets of one capture URB of an
    /// implicit feedback stream, sent every 2^`interval_shift` bus
    /// intervals, for the statistics. The rate in use stays nominal, as
    /// Linux keeps it: the capture packets give the sizes themselves.
    pub fn update_implicit(&mut self, frames: u32, packets: u32, interval_shift: u32) {
        if packets > 0 {
            self.measure(((((frames as u64) << 16) / packets as u64) >> interval_shift) as u32);
        }
    }
}

/// Packet sizes of a stream, as Linux takes them: with feedback, a Q16.16
/// phase accumulator over the rate in use (`synced_next_packet_size`);
/// without, the nominal rate split exactly over the packets of a second
/// (`next_packet_size`).
#[derive(Clone, Debug)]
pub struct PacketSizer {
    phase: u32,
    interval_shift: u32,
    max_frames: u32,
    /// Without feedback: the rate in Hz and the packets per second.
    nominal: Option<(u32, u32)>,
    pub clamped: u64,
}

impl PacketSizer {
    /// Packets every 2^`interval_shift` bus intervals, never more than
    /// `max_frames` frames each; at the `nominal` rate in Hz, with the
    /// packets per second, when there is no feedback.
    pub fn new(interval_shift: u32, max_frames: u32, nominal: Option<(u32, u32)>) -> Self {
        PacketSizer {
            phase: 0,
            interval_shift,
            max_frames,
            nominal,
            clamped: 0,
        }
    }

    /// Frames of the next packet at `rate`, Q16.16 frames per bus interval.
    pub fn next(&mut self, rate: u32) -> u32 {
        let frames = match self.nominal {
            Some((hz, pps)) => {
                self.phase += hz % pps;
                if self.phase >= pps {
                    self.phase -= pps;
                    hz.div_ceil(pps)
                } else {
                    hz / pps
                }
            }
            None => {
                let total = (self.phase & 0xFFFF) as u64 + ((rate as u64) << self.interval_shift);
                self.phase = total as u32;
                (total >> 16) as u32
            }
        };
        if frames > self.max_frames {
            self.clamped += 1;
            return self.max_frames;
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nominal_rates() {
        assert_eq!(nominal_q16(48000, true), 6 << 16);
        assert_eq!(nominal_q16(44100, true), 361_267);
        assert_eq!(nominal_q16(44100, false), 2_890_138);
        assert!((q16_to_hz(nominal_q16(44100, true) as f64, true) - 44100.0).abs() < 0.1);
    }

    #[test]
    fn high_speed_feedback_is_taken_as_is() {
        let mut feedback =
            Feedback::new(nominal_q16(48000, true), u32::MAX, 0, FeedbackFix::None, 0);
        let raw = (6u32 << 16) + 7;
        assert_eq!(feedback.update(&raw.to_le_bytes()), Some(raw));
        assert_eq!(feedback.shift(), Some(0));
        assert_eq!(feedback.value(), raw);
    }

    #[test]
    fn full_speed_feedback_is_10_14() {
        let mut feedback =
            Feedback::new(nominal_q16(44100, false), u32::MAX, 0, FeedbackFix::None, 0);
        let raw = (44u32 << 14) | (0.1 * 16384.0) as u32;
        let value = feedback.update(&raw.to_le_bytes()[..3]).unwrap();
        assert_eq!(value, raw << 2);
        assert_eq!(feedback.shift(), Some(2));
    }

    #[test]
    fn wrong_formats_are_detected() {
        let nominal = nominal_q16(96000, true);
        let mut feedback = Feedback::new(nominal, u32::MAX, 0, FeedbackFix::None, 0);
        let as_10_14 = (12u32 << 14) + 3;
        assert_eq!(
            feedback.update(&as_10_14.to_le_bytes()),
            Some(as_10_14 << 2)
        );
        assert_eq!(feedback.shift(), Some(2));
        let mut feedback = Feedback::new(nominal, u32::MAX, 0, FeedbackFix::None, 0);
        let per_millisecond = 96u32 << 16;
        assert_eq!(
            feedback.update(&per_millisecond.to_le_bytes()),
            Some(per_millisecond >> 3)
        );
        assert_eq!(feedback.shift(), Some(-3));
    }

    #[test]
    fn out_of_range_values_are_ignored_and_redetected() {
        let nominal = nominal_q16(48000, true);
        let mut feedback = Feedback::new(nominal, nominal + nominal / 2, 0, FeedbackFix::None, 0);
        assert!(feedback.update(&nominal.to_le_bytes()).is_some());
        let far = nominal * 3;
        assert_eq!(feedback.update(&far.to_le_bytes()), None);
        assert_eq!(feedback.value(), nominal);
        assert_eq!(feedback.shift(), None);
        assert_eq!(feedback.rejected, 1);
        assert_eq!(feedback.update(&[0, 0, 0, 0]), None);
        assert_eq!(feedback.update(&[1, 2]), None);
        assert_eq!(feedback.rejected, 1);
    }

    #[test]
    fn statistics_follow_accepted_values() {
        let nominal = nominal_q16(48000, true);
        let mut feedback = Feedback::new(nominal, u32::MAX, 0, FeedbackFix::None, 0);
        for delta in [-10i32, 0, 10] {
            feedback.update(&((nominal as i32 + delta) as u32).to_le_bytes());
        }
        assert_eq!(feedback.min, nominal - 10);
        assert_eq!(feedback.max, nominal + 10);
        assert_eq!(feedback.mean(), Some(nominal as f64));
    }

    #[test]
    fn packet_sizes_add_up_to_the_rate() {
        let mut sizer = PacketSizer::new(0, 100, None);
        let rate = nominal_q16(44100, true);
        let frames: u64 = (0..8000).map(|_| sizer.next(rate) as u64).sum();
        assert_eq!(frames, (rate as u64 * 8000) >> 16);
        let mut sizer = PacketSizer::new(0, 100, None);
        let first: Vec<u32> = (0..10).map(|_| sizer.next(rate)).collect();
        assert!(first.iter().all(|frames| *frames == 5 || *frames == 6));
    }

    #[test]
    fn packet_sizes_scale_with_the_interval() {
        let mut sizer = PacketSizer::new(1, 100, None);
        assert_eq!(sizer.next(6 << 16), 12);
        let mut sizer = PacketSizer::new(0, 5, None);
        assert_eq!(sizer.next(6 << 16), 5);
        assert_eq!(sizer.clamped, 1);
    }

    #[test]
    fn settling_values_stay_out_of_the_statistics() {
        let nominal = nominal_q16(48000, true);
        let mut feedback = Feedback::new(nominal, u32::MAX, 2, FeedbackFix::None, 0);
        for value in [nominal + 1000, nominal + 900, nominal, nominal + 2] {
            feedback.update(&value.to_le_bytes());
        }
        assert_eq!((feedback.accepted, feedback.measured), (4, 2));
        assert_eq!((feedback.min, feedback.max), (nominal, nominal + 2));
        assert_eq!(feedback.mean(), Some(nominal as f64 + 1.0));
    }

    #[test]
    fn implicit_feedback_measures_packets() {
        let rate = nominal_q16(44100, true);
        let mut feedback = Feedback::new(rate, u32::MAX, 0, FeedbackFix::None, 0);
        let mut sizer = PacketSizer::new(0, 100, None);
        for _ in 0..1000 {
            let frames = (0..8).map(|_| sizer.next(rate)).sum();
            feedback.update_implicit(frames, 8, 0);
        }
        let mean = feedback.mean().unwrap();
        assert!((mean - rate as f64).abs() < rate as f64 / 1000.0);
        assert_eq!(feedback.value(), rate);
    }
}
