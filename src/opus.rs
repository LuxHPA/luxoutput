//! The Opus decoder of LuxDroid: libopus, compiled from its release sources by the build
//! script into this library on Android only. It decodes stereo at 48 kHz in float.
#![allow(unsafe_code)]

use crate::stream::{Failure, status};
use std::{
    ffi::{CStr, c_char, c_int},
    ptr::NonNull,
};

/// The rate the decoder outputs, the one of every Opus stream of the protocol.
const RATE: i32 = 48_000;

/// The channels the decoder outputs.
pub const CHANNELS: usize = 2;

/// `OPUS_RESET_STATE` of `opus_defines.h`.
const OPUS_RESET_STATE: c_int = 4028;

/// The `OpusDecoder` of libopus, opaque.
#[repr(C)]
struct OpusDecoder {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn opus_decoder_create(rate: i32, channels: c_int, error: *mut c_int) -> *mut OpusDecoder;
    fn opus_decode_float(
        decoder: *mut OpusDecoder,
        data: *const u8,
        length: i32,
        pcm: *mut f32,
        frame_size: c_int,
        decode_fec: c_int,
    ) -> c_int;
    fn opus_decoder_ctl(decoder: *mut OpusDecoder, request: c_int, ...) -> c_int;
    fn opus_decoder_destroy(decoder: *mut OpusDecoder);
    fn opus_strerror(error: c_int) -> *const c_char;
}

/// A stereo decoder at 48 kHz. It is used from one thread at a time.
pub struct Decoder(NonNull<OpusDecoder>);

// SAFETY: libopus keeps no thread-bound state in a decoder; one thread at a time uses it.
unsafe impl Send for Decoder {}

impl Decoder {
    /// A decoder at the start of a stream.
    pub fn new() -> Result<Self, Failure> {
        let mut error: c_int = 0;
        // SAFETY: `error` is writable for the call.
        let decoder = unsafe { opus_decoder_create(RATE, CHANNELS as c_int, &mut error) };
        NonNull::new(decoder)
            .map(Self)
            .ok_or_else(|| failure("opus_decoder_create", error))
    }

    /// Decodes one packet into `pcm`, interleaved, and returns the frames it holds.
    pub fn decode(&mut self, packet: &[u8], pcm: &mut [f32]) -> Result<usize, Failure> {
        let length = i32::try_from(packet.len())
            .map_err(|_| Failure::new(status::INVALID, 0, "Opus packet too long"))?;
        let capacity = c_int::try_from(pcm.len() / CHANNELS).unwrap_or(c_int::MAX);
        // SAFETY: the decoder is alive, `packet` holds `length` bytes and `pcm` holds
        // `capacity` frames of `CHANNELS` samples.
        let frames = unsafe {
            opus_decode_float(
                self.0.as_ptr(),
                packet.as_ptr(),
                length,
                pcm.as_mut_ptr(),
                capacity,
                0,
            )
        };
        usize::try_from(frames).map_err(|_| failure("opus_decode_float", frames))
    }

    /// Returns the decoder to the start of a stream.
    pub fn reset(&mut self) -> Result<(), Failure> {
        // SAFETY: the decoder is alive and the request takes no argument.
        let result = unsafe { opus_decoder_ctl(self.0.as_ptr(), OPUS_RESET_STATE) };
        if result < 0 {
            return Err(failure("OPUS_RESET_STATE", result));
        }
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the decoder came from `opus_decoder_create` and is destroyed once.
        unsafe { opus_decoder_destroy(self.0.as_ptr()) };
    }
}

/// The failure of a libopus call, with its error code and text.
fn failure(call: &str, error: c_int) -> Failure {
    // SAFETY: libopus returns a static NUL-terminated string for every code.
    let text = unsafe { CStr::from_ptr(opus_strerror(error)) }.to_string_lossy();
    Failure::new(status::NATIVE, error, format!("{call}: {text}"))
}
