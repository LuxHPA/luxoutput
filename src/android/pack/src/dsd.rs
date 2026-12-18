// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! DSD: DoP 1.1 and native DSD words.

/// DSD idle pattern: an alternating bit sequence with no DC.
pub const DSD_SILENCE: u8 = 0x69;

/// DoP markers, alternating frame by frame starting with the first.
pub const DOP_MARKERS: [u8; 2] = [0x05, 0xFA];

/// Word layout of native DSD on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DsdWord {
    /// One byte per channel.
    U8,
    /// Two bytes per channel, the later byte first.
    U16Le,
    /// Two bytes per channel in time order.
    U16Be,
    /// Four bytes per channel, the latest byte first.
    U32Le,
    /// Four bytes per channel in time order.
    U32Be,
}

impl DsdWord {
    /// Bytes per channel in one wire frame.
    pub fn bytes(self) -> usize {
        match self {
            DsdWord::U8 => 1,
            DsdWord::U16Le | DsdWord::U16Be => 2,
            DsdWord::U32Le | DsdWord::U32Be => 4,
        }
    }

    fn little_endian(self) -> bool {
        matches!(self, DsdWord::U16Le | DsdWord::U32Le)
    }
}

/// Packs byte-interleaved DSD into DoP frames.
///
/// Each DoP frame carries two DSD bytes per channel: the earlier one in bits
/// 15..8 and the later one in bits 7..0 of a 24-bit sample whose top byte is
/// the marker, alternating between the two values of [`DOP_MARKERS`] from
/// frame to frame. In a 4-byte subslot the sample is left-justified over a
/// zero byte. The marker phase carries over from one call to the next, so a
/// stream packed in pieces is continuous.
#[derive(Debug)]
pub struct DopPacker {
    channels: usize,
    subslot: usize,
    phase: usize,
}

impl DopPacker {
    /// A packer for `channels` channels in subslots of 3 or 4 bytes.
    ///
    /// # Panics
    ///
    /// Panics if the subslot is not 3 or 4 bytes or there are no channels.
    pub fn new(channels: usize, subslot: u8) -> Self {
        assert!(channels > 0, "no channels");
        assert!(
            subslot == 3 || subslot == 4,
            "DoP in a subslot of {subslot} bytes"
        );
        DopPacker {
            channels,
            subslot: subslot as usize,
            phase: 0,
        }
    }

    /// DSD input bytes consumed by one DoP frame.
    pub fn input_frame_bytes(&self) -> usize {
        2 * self.channels
    }

    /// Wire bytes of one DoP frame.
    pub fn output_frame_bytes(&self) -> usize {
        self.subslot * self.channels
    }

    /// Packs as many whole DoP frames as both buffers hold and returns how
    /// many it wrote.
    pub fn pack(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        let in_frame = self.input_frame_bytes();
        let out_frame = self.output_frame_bytes();
        let frames = (input.len() / in_frame).min(out.len() / out_frame);
        let pad = self.subslot - 3;
        for (source, frame) in input
            .chunks_exact(in_frame)
            .zip(out.chunks_exact_mut(out_frame))
            .take(frames)
        {
            let marker = DOP_MARKERS[self.phase];
            self.phase ^= 1;
            let (earlier, later) = source.split_at(self.channels);
            for (channel, sample) in frame.chunks_exact_mut(self.subslot).enumerate() {
                sample[..pad].fill(0);
                sample[pad] = later[channel];
                sample[pad + 1] = earlier[channel];
                sample[pad + 2] = marker;
            }
        }
        frames
    }
}

/// Packs byte-interleaved DSD into native DSD words.
#[derive(Debug)]
pub struct NativePacker {
    channels: usize,
    word: DsdWord,
    bit_reversed: bool,
}

impl NativePacker {
    /// A packer for `channels` channels in the given word layout.
    ///
    /// # Panics
    ///
    /// Panics if there are no channels.
    pub fn new(channels: usize, word: DsdWord, bit_reversed: bool) -> Self {
        assert!(channels > 0, "no channels");
        NativePacker {
            channels,
            word,
            bit_reversed,
        }
    }

    /// DSD input bytes consumed by one wire frame, as many as the frame
    /// holds.
    pub fn input_frame_bytes(&self) -> usize {
        self.word.bytes() * self.channels
    }

    /// Packs as many whole wire frames as both buffers hold and returns how
    /// many it wrote.
    pub fn pack(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        let frame = self.input_frame_bytes();
        let width = self.word.bytes();
        let frames = (input.len() / frame).min(out.len() / frame);
        let little = self.word.little_endian();
        for (source, wire) in input
            .chunks_exact(frame)
            .zip(out.chunks_exact_mut(frame))
            .take(frames)
        {
            for (channel, word) in wire.chunks_exact_mut(width).enumerate() {
                for (position, byte) in word.iter_mut().enumerate() {
                    let time = if little {
                        width - 1 - position
                    } else {
                        position
                    };
                    let value = source[time * self.channels + channel];
                    *byte = if self.bit_reversed {
                        value.reverse_bits()
                    } else {
                        value
                    };
                }
            }
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dop_places_bytes_under_alternating_markers() {
        let input = [0xA0, 0xB0, 0xA1, 0xB1, 0xA2, 0xB2, 0xA3, 0xB3];
        let mut packer = DopPacker::new(2, 3);
        let mut out = [0u8; 12];
        assert_eq!(packer.pack(&input, &mut out), 2);
        assert_eq!(
            out,
            [
                0xA1, 0xA0, 0x05, 0xB1, 0xB0, 0x05, 0xA3, 0xA2, 0xFA, 0xB3, 0xB2, 0xFA
            ]
        );
    }

    #[test]
    fn dop_in_four_bytes_is_left_justified() {
        let input = [0x11, 0x22, 0x33, 0x44];
        let mut packer = DopPacker::new(2, 4);
        let mut out = [0xEEu8; 8];
        assert_eq!(packer.pack(&input, &mut out), 1);
        assert_eq!(out, [0, 0x33, 0x11, 0x05, 0, 0x44, 0x22, 0x05]);
    }

    #[test]
    fn dop_marker_phase_survives_calls() {
        let mut packer = DopPacker::new(1, 3);
        let mut out = [0u8; 3];
        let mut markers = Vec::new();
        for _ in 0..5 {
            packer.pack(&[0, 0], &mut out);
            markers.push(out[2]);
        }
        assert_eq!(markers, [0x05, 0xFA, 0x05, 0xFA, 0x05]);
    }

    #[test]
    fn dop_packs_only_whole_frames() {
        let mut packer = DopPacker::new(2, 3);
        let mut out = [0u8; 12];
        assert_eq!(packer.pack(&[0; 7], &mut out), 1);
        assert_eq!(packer.pack(&[0; 8], &mut out[..11]), 1);
    }

    #[test]
    fn native_u32_be_keeps_time_order() {
        let input = [0xA0, 0xB0, 0xA1, 0xB1, 0xA2, 0xB2, 0xA3, 0xB3];
        let mut packer = NativePacker::new(2, DsdWord::U32Be, false);
        let mut out = [0u8; 8];
        assert_eq!(packer.pack(&input, &mut out), 1);
        assert_eq!(out, [0xA0, 0xA1, 0xA2, 0xA3, 0xB0, 0xB1, 0xB2, 0xB3]);
    }

    #[test]
    fn native_little_endian_words_reverse_bytes() {
        let input = [0xA0, 0xB0, 0xA1, 0xB1, 0xA2, 0xB2, 0xA3, 0xB3];
        let mut out = [0u8; 8];
        NativePacker::new(2, DsdWord::U32Le, false).pack(&input, &mut out);
        assert_eq!(out, [0xA3, 0xA2, 0xA1, 0xA0, 0xB3, 0xB2, 0xB1, 0xB0]);
        NativePacker::new(2, DsdWord::U16Le, false).pack(&input, &mut out);
        assert_eq!(out, [0xA1, 0xA0, 0xB1, 0xB0, 0xA3, 0xA2, 0xB3, 0xB2]);
        NativePacker::new(2, DsdWord::U16Be, false).pack(&input, &mut out);
        assert_eq!(out, [0xA0, 0xA1, 0xB0, 0xB1, 0xA2, 0xA3, 0xB2, 0xB3]);
    }

    #[test]
    fn native_u8_with_bit_reversal() {
        let input = [0x01, 0x80, 0x0F, 0xF0];
        let mut out = [0u8; 4];
        assert_eq!(
            NativePacker::new(2, DsdWord::U8, true).pack(&input, &mut out),
            2
        );
        assert_eq!(out, [0x80, 0x01, 0xF0, 0x0F]);
    }
}
