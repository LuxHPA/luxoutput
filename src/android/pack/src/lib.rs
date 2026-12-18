// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sample packing for the wire of a USB audio stream.
//!
//! A USB Audio Class stream carries frames of samples in the layout that the
//! alternate setting of the streaming interface declares. This crate turns
//! the audio the player holds into that layout, without changing a single
//! bit of the audio:
//!
//! - linear PCM in subslots of 2, 3 or 4 bytes, little-endian, with the valid
//!   bits left-justified as the USB Audio Class requires;
//! - DSD over PCM (DoP 1.1), which carries 16 DSD bits per channel in each
//!   24-bit PCM sample under an alternating marker byte;
//! - native DSD, in the 8, 16 or 32-bit words that DACs with a raw DSD
//!   alternate setting expect, in either byte order and, where a device needs
//!   it, with the bits of each byte reversed.
//!
//! DSD input is always byte-interleaved and MSB-first: one byte per channel
//! in turn, the earliest bit of each byte in its most significant position.

mod dsd;
mod pcm;

pub use dsd::{DOP_MARKERS, DSD_SILENCE, DopPacker, DsdWord, NativePacker};
pub use pcm::repack;

/// Layout of the samples on the wire of a USB audio stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WireFormat {
    /// Linear PCM: signed samples of `subslot` bytes whose `bits` most
    /// significant bits carry the audio, little-endian unless `big_endian`.
    /// Sources write them little-endian; [`WireFormat::to_wire_order`]
    /// turns them into the order of the wire.
    Pcm {
        subslot: u8,
        bits: u8,
        big_endian: bool,
    },
    /// DSD over PCM in samples of `subslot` bytes, 3 or 4.
    Dop { subslot: u8 },
    /// Native DSD in words of the given layout.
    Dsd {
        word: DsdWord,
        /// The device takes the earliest bit of each byte in the least
        /// significant position.
        bit_reversed: bool,
    },
}

impl WireFormat {
    /// Bytes of one channel in one frame on the wire.
    pub fn sample_bytes(&self) -> usize {
        match *self {
            WireFormat::Pcm { subslot, .. } | WireFormat::Dop { subslot } => subslot as usize,
            WireFormat::Dsd { word, .. } => word.bytes(),
        }
    }

    /// Bytes of one frame on the wire.
    pub fn frame_bytes(&self, channels: usize) -> usize {
        self.sample_bytes() * channels
    }

    /// Fills `out` with whole frames of silence for this format: zeros for
    /// PCM, the DSD idle pattern for native DSD, and the DSD idle pattern
    /// under alternating markers for DoP, starting with the first marker.
    pub fn fill_silence(&self, out: &mut [u8], channels: usize) {
        match *self {
            WireFormat::Pcm { .. } => out.fill(0),
            WireFormat::Dsd { .. } => out.fill(DSD_SILENCE),
            WireFormat::Dop { subslot } => {
                let subslot = subslot as usize;
                let frame = subslot * channels;
                for (index, chunk) in out.chunks_exact_mut(frame).enumerate() {
                    let marker = DOP_MARKERS[index & 1];
                    for sample in chunk.chunks_exact_mut(subslot) {
                        sample.fill(DSD_SILENCE);
                        if subslot == 4 {
                            sample[0] = 0;
                        }
                        sample[subslot - 1] = marker;
                    }
                }
            }
        }
    }

    /// For DoP, writes alternating markers on every whole frame of `out`,
    /// the first one `DOP_MARKERS[phase]`, and returns the phase of the
    /// frame that follows. The DSD bits stay as they are, so the stream
    /// that owns the wire keeps the markers alternating across silence and
    /// across sources that do not know about it. Other formats are left
    /// unchanged.
    pub fn continue_markers(&self, out: &mut [u8], channels: usize, phase: usize) -> usize {
        let WireFormat::Dop { subslot } = *self else {
            return phase;
        };
        let subslot = subslot as usize;
        let mut phase = phase & 1;
        for frame in out.chunks_exact_mut(subslot * channels) {
            for sample in frame.chunks_exact_mut(subslot) {
                sample[subslot - 1] = DOP_MARKERS[phase];
            }
            phase ^= 1;
        }
        phase
    }

    /// Turns little-endian samples into the byte order of the wire: the
    /// bytes of every big-endian PCM sample of `out` are reversed. Other
    /// formats are left unchanged.
    pub fn to_wire_order(&self, out: &mut [u8]) {
        if let WireFormat::Pcm {
            subslot,
            big_endian: true,
            ..
        } = *self
        {
            for sample in out.chunks_exact_mut(subslot as usize) {
                sample.reverse();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_bytes_follow_the_layout() {
        assert_eq!(
            WireFormat::Pcm {
                subslot: 3,
                bits: 24,
                big_endian: false
            }
            .frame_bytes(2),
            6
        );
        assert_eq!(WireFormat::Dop { subslot: 4 }.frame_bytes(2), 8);
        let dsd = WireFormat::Dsd {
            word: DsdWord::U32Be,
            bit_reversed: false,
        };
        assert_eq!(dsd.frame_bytes(2), 8);
    }

    #[test]
    fn dop_silence_alternates_markers() {
        let mut out = [0u8; 16];
        WireFormat::Dop { subslot: 4 }.fill_silence(&mut out, 2);
        assert_eq!(
            out,
            [
                0, 0x69, 0x69, 0x05, 0, 0x69, 0x69, 0x05, 0, 0x69, 0x69, 0xFA, 0, 0x69, 0x69, 0xFA
            ]
        );
        let mut out = [0u8; 6];
        WireFormat::Dop { subslot: 3 }.fill_silence(&mut out, 1);
        assert_eq!(out, [0x69, 0x69, 0x05, 0x69, 0x69, 0xFA]);
    }

    #[test]
    fn pcm_and_native_silence() {
        let mut out = [1u8; 4];
        WireFormat::Pcm {
            subslot: 2,
            bits: 16,
            big_endian: false,
        }
        .fill_silence(&mut out, 2);
        assert_eq!(out, [0; 4]);
        WireFormat::Dsd {
            word: DsdWord::U8,
            bit_reversed: false,
        }
        .fill_silence(&mut out, 2);
        assert_eq!(out, [0x69; 4]);
    }
}
