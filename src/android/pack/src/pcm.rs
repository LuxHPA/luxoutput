// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Linear PCM: left-justified samples in little-endian subslots.

/// Repacks little-endian samples of `in_width` bytes into subslots of
/// `subslot` bytes with `bits` valid bits, and returns the number of bytes
/// written.
///
/// A narrower source is left-justified, a wider one keeps its most
/// significant bytes; the bits below `bits` are cleared. When the widths
/// match and `bits` covers the subslot the bytes are copied unchanged.
///
/// # Panics
///
/// Panics if `input` does not hold whole samples, if `out` is too short, or
/// if a width or the resolution is out of range.
pub fn repack(input: &[u8], in_width: u8, subslot: u8, bits: u8, out: &mut [u8]) -> usize {
    let from = in_width as usize;
    let to = subslot as usize;
    assert!((1..=4).contains(&from), "source sample of {from} bytes");
    assert!((1..=4).contains(&to), "subslot of {to} bytes");
    assert!(
        bits as usize <= to * 8 && bits > 0,
        "{bits} bits in {to} bytes"
    );
    assert_eq!(input.len() % from, 0, "partial source sample");
    let count = input.len() / from;
    let len = count * to;
    if from == to && bits as usize == to * 8 {
        out[..len].copy_from_slice(input);
        return len;
    }
    let width_bits = to as u32 * 8;
    let mask = (u32::MAX >> (32 - bits as u32)) << (width_bits - bits as u32);
    for (sample, chunk) in input
        .chunks_exact(from)
        .zip(out[..len].chunks_exact_mut(to))
    {
        let mut word = [0u8; 4];
        word[4 - from..].copy_from_slice(sample);
        let justified = u32::from_le_bytes(word) >> ((4 - to) * 8);
        chunk.copy_from_slice(&(justified & mask).to_le_bytes()[..to]);
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repack_identity_copies() {
        let input = [1u8, 2, 3, 4, 5, 6];
        let mut out = [0u8; 6];
        assert_eq!(repack(&input, 3, 3, 24, &mut out), 6);
        assert_eq!(out, input);
    }

    #[test]
    fn repack_widens_left_justified() {
        let input = [0x34u8, 0x12, 0x78, 0x56];
        let mut out = [0u8; 8];
        assert_eq!(repack(&input, 2, 4, 32, &mut out), 8);
        assert_eq!(out, [0, 0, 0x34, 0x12, 0, 0, 0x78, 0x56]);
        let mut out = [0u8; 6];
        repack(&input, 2, 3, 24, &mut out);
        assert_eq!(out, [0, 0x34, 0x12, 0, 0x78, 0x56]);
    }

    #[test]
    fn repack_narrows_keeping_the_top() {
        let input = [0x11u8, 0x22, 0x33, 0x44];
        let mut out = [0u8; 3];
        repack(&input, 4, 3, 24, &mut out);
        assert_eq!(out, [0x22, 0x33, 0x44]);
        let mut out = [0u8; 4];
        repack(&input, 4, 4, 24, &mut out);
        assert_eq!(out, [0x00, 0x22, 0x33, 0x44]);
    }
}
