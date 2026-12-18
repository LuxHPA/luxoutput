// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! OSS ABI of sound(4) on FreeBSD: a write-only /dev/dsp descriptor, the
//! /dev/mixer levels and sysctl reads and writes. The ioctl numbers are those
//! of FreeBSD 15.0 sys/soundcard.h, verified on amd64.
#![allow(unsafe_code)]
use std::ffi::{CStr, CString, c_int, c_ulong};

const SNDCTL_DSP_HALT: c_ulong = 0x2000_5000;
const SNDCTL_DSP_SYNC: c_ulong = 0x2000_5001;
const SNDCTL_DSP_SPEED: c_ulong = 0xC004_5002;
const SNDCTL_DSP_SETFMT: c_ulong = 0xC004_5005;
const SNDCTL_DSP_CHANNELS: c_ulong = 0xC004_5006;
const SNDCTL_DSP_SETFRAGMENT: c_ulong = 0xC004_500A;
const SNDCTL_DSP_GETFMTS: c_ulong = 0x4004_500B;
const SNDCTL_DSP_GETOSPACE: c_ulong = 0x4010_500C;
const SNDCTL_DSP_GETODELAY: c_ulong = 0x4004_5017;
const SNDCTL_DSP_COOKEDMODE: c_ulong = 0x8004_501E;
const SOUND_MIXER_READ_DEVMASK: c_ulong = 0x4004_4DFE;
/// MIXER_READ(d) and MIXER_WRITE(d) of sys/soundcard.h for channel `d`.
const fn mixer_read(channel: u32) -> c_ulong {
    0x4004_4D00 | channel as c_ulong
}
const fn mixer_write(channel: u32) -> c_ulong {
    0xC004_4D00 | channel as c_ulong
}
pub(crate) const SOUND_MIXER_VOLUME: u32 = 0;
pub(crate) const SOUND_MIXER_PCM: u32 = 4;
pub(crate) const AFMT_S16_LE: i32 = 0x10;
pub(crate) const AFMT_S32_LE: i32 = 0x1000;
/// On FreeBSD this is the 3-bytes-per-sample format (sound.h, AFMT_BPS).
pub(crate) const AFMT_S24_LE: i32 = 0x1_0000;

/// struct audio_buf_info from sys/soundcard.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BufferInfo {
    pub(crate) fragments: c_int,
    pub(crate) fragstotal: c_int,
    pub(crate) fragsize: c_int,
    pub(crate) bytes: c_int,
}

fn errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// An ioctl on `fd` that reads or writes one int, starting from `value`; returns the int.
fn ioctl_int(fd: c_int, request: c_ulong, value: i32) -> Result<i32, i32> {
    let mut value = value;
    // SAFETY: the request reads or writes exactly one int at this address.
    if unsafe { libc::ioctl(fd, request, &mut value as *mut c_int) } < 0 {
        return Err(errno());
    }
    Ok(value)
}

/// Sole owner of the descriptor. Drop discards the queue (HALT) before
/// closing, because close(2) would otherwise block until the queue drains.
pub(crate) struct Dsp {
    fd: c_int,
}
impl Dsp {
    pub(crate) fn open(path: &str) -> Result<Self, i32> {
        let path = CString::new(path).map_err(|_| libc::EINVAL)?;
        // SAFETY: valid NUL-terminated path; the descriptor belongs to Self.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK) };
        if fd < 0 {
            return Err(errno());
        }
        Ok(Self { fd })
    }
    fn ioctl_void(&self, request: c_ulong) -> Result<(), i32> {
        // SAFETY: _IO request with no argument on the owned descriptor.
        if unsafe { libc::ioctl(self.fd, request) } < 0 {
            return Err(errno());
        }
        Ok(())
    }
    /// COOKEDMODE(0) requests the bit-perfect channel; valid only right after open.
    pub(crate) fn raw_mode(&self) -> Result<(), i32> {
        ioctl_int(self.fd, SNDCTL_DSP_COOKEDMODE, 0).map(|_| ())
    }
    pub(crate) fn formats(&self) -> Result<i32, i32> {
        ioctl_int(self.fd, SNDCTL_DSP_GETFMTS, 0)
    }
    /// Every setter returns the applied value, which the driver may round.
    pub(crate) fn set_format(&self, format: i32) -> Result<i32, i32> {
        ioctl_int(self.fd, SNDCTL_DSP_SETFMT, format)
    }
    pub(crate) fn set_channels(&self, channels: i32) -> Result<i32, i32> {
        ioctl_int(self.fd, SNDCTL_DSP_CHANNELS, channels)
    }
    pub(crate) fn set_speed(&self, rate: i32) -> Result<i32, i32> {
        ioctl_int(self.fd, SNDCTL_DSP_SPEED, rate)
    }
    pub(crate) fn set_fragment(&self, count: u32, size_log2: u32) -> Result<(), i32> {
        let value = i32::try_from((count << 16) | size_log2).map_err(|_| libc::EINVAL)?;
        ioctl_int(self.fd, SNDCTL_DSP_SETFRAGMENT, value).map(|_| ())
    }
    pub(crate) fn space(&self) -> Result<BufferInfo, i32> {
        let mut info = BufferInfo::default();
        // SAFETY: GETOSPACE writes exactly one audio_buf_info.
        if unsafe { libc::ioctl(self.fd, SNDCTL_DSP_GETOSPACE, &mut info as *mut BufferInfo) } < 0 {
            return Err(errno());
        }
        Ok(info)
    }
    /// Bytes accepted and not yet consumed from the channel's software buffer.
    pub(crate) fn delay(&self) -> Result<u64, i32> {
        let bytes = ioctl_int(self.fd, SNDCTL_DSP_GETODELAY, 0)?;
        u64::try_from(bytes).map_err(|_| libc::EIO)
    }
    pub(crate) fn halt(&self) -> Result<(), i32> {
        self.ioctl_void(SNDCTL_DSP_HALT)
    }
    /// Blocking with queued data: plays the software and hardware buffers. On an empty queue
    /// it returns at once (chn_sync).
    pub(crate) fn sync(&self) -> Result<(), i32> {
        self.ioctl_void(SNDCTL_DSP_SYNC)
    }
    /// Non-blocking write; EAGAIN only if nothing was accepted.
    pub(crate) fn write(&self, bytes: &[u8]) -> Result<usize, i32> {
        // SAFETY: the slice is valid for len bytes during the call.
        let n = unsafe { libc::write(self.fd, bytes.as_ptr().cast(), bytes.len()) };
        if n < 0 {
            return Err(errno());
        }
        Ok(n as usize)
    }
}
impl Drop for Dsp {
    fn drop(&mut self) {
        // SAFETY: sole owner; HALT discards the queue and close does not block.
        unsafe {
            libc::ioctl(self.fd, SNDCTL_DSP_HALT);
            libc::close(self.fd);
        }
    }
}

/// A /dev/mixerN descriptor. Levels are `left | right << 8`, each 0..100.
pub(crate) struct Mixer {
    fd: c_int,
}
impl Mixer {
    pub(crate) fn open(unit: u32) -> Result<Self, i32> {
        let path = CString::new(format!("/dev/mixer{unit}")).map_err(|_| libc::EINVAL)?;
        // SAFETY: valid NUL-terminated path; the descriptor belongs to Self.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR) };
        if fd < 0 {
            return Err(errno());
        }
        Ok(Self { fd })
    }
    /// The channels the mixer has, one bit per channel.
    pub(crate) fn devices(&self) -> Result<i32, i32> {
        ioctl_int(self.fd, SOUND_MIXER_READ_DEVMASK, 0)
    }
    pub(crate) fn level(&self, channel: u32) -> Result<i32, i32> {
        ioctl_int(self.fd, mixer_read(channel), 0)
    }
    pub(crate) fn set_level(&self, channel: u32, level: i32) -> Result<i32, i32> {
        ioctl_int(self.fd, mixer_write(channel), level)
    }
}
impl Drop for Mixer {
    fn drop(&mut self) {
        // SAFETY: sole owner of the descriptor.
        unsafe {
            libc::close(self.fd);
        }
    }
}

pub(crate) fn sysctl_int(name: &str) -> Result<i32, i32> {
    let name = CString::new(name).map_err(|_| libc::EINVAL)?;
    let mut value: c_int = 0;
    let mut size = std::mem::size_of::<c_int>();
    // SAFETY: integer sysctl read into a buffer of the right size.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut c_int).cast(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    if result < 0 {
        return Err(errno());
    }
    if size != std::mem::size_of::<c_int>() {
        return Err(libc::EINVAL);
    }
    Ok(value)
}

pub(crate) fn sysctl_string(name: &str) -> Result<String, i32> {
    let name = CString::new(name).map_err(|_| libc::EINVAL)?;
    let mut size = 0;
    // SAFETY: a null buffer asks only for the size of the value.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    if result < 0 {
        return Err(errno());
    }
    let mut value = vec![0u8; size];
    // SAFETY: string sysctl read into a buffer of `size` bytes, which the
    // kernel updates to the length it wrote.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null(),
            0,
        )
    };
    if result < 0 {
        return Err(errno());
    }
    value.truncate(size);
    let text = CStr::from_bytes_until_nul(&value).map_err(|_| libc::EINVAL)?;
    Ok(text.to_string_lossy().into_owned())
}
