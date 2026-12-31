// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The usbfs kernel interface: the ioctls of `drivers/usb/core/devio.c` on an
//! open device file descriptor.
//!
//! The structures mirror `include/uapi/linux/usbdevice_fs.h`. On Android the
//! descriptor comes from `UsbDeviceConnection.getFileDescriptor()`, on Linux
//! from opening `/dev/bus/usb/BBB/DDD`; the interface is the same.

use std::ffi::c_void;
use std::io;
use std::os::fd::OwnedFd;

use rustix::ioctl::{self, Ioctl, IoctlOutput, Opcode, opcode};

#[cfg(test)]
pub(crate) mod fake;

/// URB type of an isochronous transfer.
pub const URB_TYPE_ISO: u8 = 0;
/// URB type of an interrupt transfer.
pub const URB_TYPE_INTERRUPT: u8 = 1;
/// Let the host controller schedule an isochronous URB at the next
/// available frame.
pub const URB_ISO_ASAP: u32 = 0x02;
/// Most packets one isochronous URB may carry.
pub const MAX_ISO_PACKETS: usize = 128;

#[repr(C)]
struct CtrlTransfer {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut c_void,
}

#[repr(C)]
struct SetInterface {
    interface: u32,
    alt_setting: u32,
}

#[repr(C)]
struct IoctlRequest {
    interface: i32,
    /// `int ioctl_code`; the opcode type has the same size on every target.
    code: Opcode,
    data: *mut c_void,
}

/// Header of a usbfs URB, `struct usbdevfs_urb`.
#[repr(C)]
#[derive(Debug)]
pub struct UrbHeader {
    pub urb_type: u8,
    pub endpoint: u8,
    pub status: i32,
    pub flags: u32,
    pub buffer: *mut c_void,
    pub buffer_length: i32,
    pub actual_length: i32,
    pub start_frame: i32,
    pub number_of_packets: i32,
    pub error_count: i32,
    pub signr: u32,
    pub user_context: *mut c_void,
}

/// One packet of an isochronous URB, `struct usbdevfs_iso_packet_desc`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct IsoPacket {
    pub length: u32,
    pub actual_length: u32,
    pub status: u32,
}

/// An isochronous URB with room for the most packets usbfs accepts. The
/// kernel reads the packet table right after the header.
#[repr(C)]
#[derive(Debug)]
pub struct IsoUrb {
    pub header: UrbHeader,
    pub packets: [IsoPacket; MAX_ISO_PACKETS],
}

const USBFS: u8 = b'U';
const CONTROL: Opcode = opcode::read_write::<CtrlTransfer>(USBFS, 0);
const SET_INTERFACE: Opcode = opcode::read::<SetInterface>(USBFS, 4);
const SET_CONFIGURATION: Opcode = opcode::read::<u32>(USBFS, 5);
const SUBMIT_URB: Opcode = opcode::read::<UrbHeader>(USBFS, 10);
const DISCARD_URB: Opcode = opcode::none(USBFS, 11);
const REAP_URB: Opcode = opcode::write::<*mut c_void>(USBFS, 12);
const REAP_URB_NDELAY: Opcode = opcode::write::<*mut c_void>(USBFS, 13);
const CLAIM_INTERFACE: Opcode = opcode::read::<u32>(USBFS, 15);
const RELEASE_INTERFACE: Opcode = opcode::read::<u32>(USBFS, 16);
const IOCTL: Opcode = opcode::read_write::<IoctlRequest>(USBFS, 18);
const DISCONNECT: Opcode = opcode::none(USBFS, 22);
const CONNECT: Opcode = opcode::none(USBFS, 23);
const GET_SPEED: Opcode = opcode::none(USBFS, 31);

/// An ioctl that passes a raw pointer and returns the integer result.
struct Raw {
    opcode: Opcode,
    arg: *mut c_void,
}

// SAFETY: every use pairs an opcode with an argument of the type the kernel
// expects for it, valid for the duration of the call; the output is the
// integer the ioctl returns.
unsafe impl Ioctl for Raw {
    type Output = IoctlOutput;
    const IS_MUTATING: bool = true;

    fn opcode(&self) -> Opcode {
        self.opcode
    }

    fn as_ptr(&mut self) -> *mut c_void {
        self.arg
    }

    unsafe fn output_from_ptr(out: IoctlOutput, _: *mut c_void) -> rustix::io::Result<IoctlOutput> {
        Ok(out)
    }
}

/// Speed of the link between the device and its port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Low,
    Full,
    High,
    Super,
    SuperPlus,
}

/// An open usbfs device.
#[derive(Debug)]
pub struct UsbFs {
    fd: OwnedFd,
    /// Answers the ioctls in place of the kernel.
    #[cfg(test)]
    fake: Option<fake::FakeDac>,
}

impl UsbFs {
    /// Wraps an open usbfs descriptor.
    pub fn new(fd: OwnedFd) -> Self {
        UsbFs {
            fd,
            #[cfg(test)]
            fake: None,
        }
    }

    fn call(&self, opcode: Opcode, arg: *mut c_void) -> io::Result<i32> {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            return fake.call(opcode, arg);
        }
        loop {
            // SAFETY: callers pass the argument type the opcode requires.
            match unsafe { ioctl::ioctl(&self.fd, Raw { opcode, arg }) } {
                Err(rustix::io::Errno::INTR) => continue,
                result => return result.map_err(io::Error::from),
            }
        }
    }

    /// Reads the device descriptor followed by every configuration
    /// descriptor, as the kernel caches them.
    pub fn read_descriptors(&self) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = rustix::io::pread(&self.fd, &mut chunk, data.len() as u64)?;
            if read == 0 {
                return Ok(data);
            }
            data.extend_from_slice(&chunk[..read]);
        }
    }

    /// Runs a control transfer and returns the bytes transferred. The data
    /// stage goes from `data` to the device when bit 7 of `request_type` is
    /// clear, and from the device into `data` when it is set.
    pub fn control(
        &self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
        timeout_ms: u32,
    ) -> io::Result<usize> {
        let mut transfer = CtrlTransfer {
            request_type,
            request,
            value,
            index,
            length: data.len() as u16,
            timeout: timeout_ms,
            data: data.as_mut_ptr().cast(),
        };
        let done = self.call(CONTROL, (&raw mut transfer).cast())?;
        Ok(done as usize)
    }

    /// Claims an interface for this descriptor.
    pub fn claim_interface(&self, interface: u8) -> io::Result<()> {
        let mut number = interface as u32;
        self.call(CLAIM_INTERFACE, (&raw mut number).cast())
            .map(drop)
    }

    /// Releases a claimed interface.
    pub fn release_interface(&self, interface: u8) -> io::Result<()> {
        let mut number = interface as u32;
        self.call(RELEASE_INTERFACE, (&raw mut number).cast())
            .map(drop)
    }

    /// Selects a configuration; no interface may be held by a kernel driver.
    pub fn set_configuration(&self, value: u8) -> io::Result<()> {
        let mut value = u32::from(value);
        self.call(SET_CONFIGURATION, (&raw mut value).cast())
            .map(drop)
    }

    /// Selects an alternate setting of a claimed interface.
    pub fn set_interface(&self, interface: u8, alt_setting: u8) -> io::Result<()> {
        let mut request = SetInterface {
            interface: interface as u32,
            alt_setting: alt_setting as u32,
        };
        self.call(SET_INTERFACE, (&raw mut request).cast())
            .map(drop)
    }

    fn interface_ioctl(&self, interface: u8, code: Opcode) -> io::Result<()> {
        let mut request = IoctlRequest {
            interface: interface as i32,
            code,
            data: std::ptr::null_mut(),
        };
        self.call(IOCTL, (&raw mut request).cast()).map(drop)
    }

    /// Detaches the kernel driver bound to an interface, as Android's
    /// `claimInterface(interface, true)` does.
    pub fn detach_kernel_driver(&self, interface: u8) -> io::Result<()> {
        self.interface_ioctl(interface, DISCONNECT)
    }

    /// Lets the kernel bind its driver to an interface again.
    pub fn attach_kernel_driver(&self, interface: u8) -> io::Result<()> {
        self.interface_ioctl(interface, CONNECT)
    }

    /// Link speed, when the kernel reports it.
    pub fn speed(&self) -> io::Result<Option<Speed>> {
        let speed = self.call(GET_SPEED, std::ptr::null_mut())?;
        Ok(match speed {
            1 => Some(Speed::Low),
            2 => Some(Speed::Full),
            3 => Some(Speed::High),
            5 => Some(Speed::Super),
            6 => Some(Speed::SuperPlus),
            _ => None,
        })
    }

    /// Submits a URB.
    ///
    /// # Safety
    ///
    /// The URB, its packet table and its buffer must stay valid and must not
    /// be moved until the URB has been reaped.
    pub unsafe fn submit(&self, urb: *mut IsoUrb) -> io::Result<()> {
        self.call(SUBMIT_URB, urb.cast()).map(drop)
    }

    /// Cancels a submitted URB; it still completes and must be reaped.
    ///
    /// # Safety
    ///
    /// `urb` must be a URB submitted through this descriptor.
    pub unsafe fn discard(&self, urb: *mut IsoUrb) -> io::Result<()> {
        self.call(DISCARD_URB, urb.cast()).map(drop)
    }

    /// Waits for a URB to complete and returns it.
    pub fn reap(&self) -> io::Result<*mut IsoUrb> {
        let mut urb: *mut c_void = std::ptr::null_mut();
        self.call(REAP_URB, (&raw mut urb).cast())?;
        Ok(urb.cast())
    }

    /// Returns a completed URB, if there is one, without waiting.
    pub fn reap_now(&self) -> io::Result<Option<*mut IsoUrb>> {
        let mut urb: *mut c_void = std::ptr::null_mut();
        match self.call(REAP_URB_NDELAY, (&raw mut urb).cast()) {
            Ok(_) => Ok(Some(urb.cast())),
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::AGAIN.raw_os_error()) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structures_match_the_kernel_abi() {
        let pointer = size_of::<*mut c_void>();
        assert_eq!(size_of::<IsoPacket>(), 12);
        assert_eq!(size_of::<UrbHeader>(), if pointer == 8 { 56 } else { 44 });
        assert_eq!(
            size_of::<IsoUrb>(),
            size_of::<UrbHeader>() + 12 * MAX_ISO_PACKETS
        );
        assert_eq!(
            size_of::<CtrlTransfer>(),
            if pointer == 8 { 24 } else { 16 }
        );
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // The opcode is a signed `int` on bionic and unsigned elsewhere; the
    // kernel reads its 32 bits.
    #[allow(clippy::unnecessary_cast)]
    fn opcodes_match_the_kernel_headers() {
        if size_of::<*mut c_void>() == 8 {
            assert_eq!(CONTROL as u32, 0xC018_5500);
            assert_eq!(SUBMIT_URB as u32, 0x8038_550A);
            assert_eq!(REAP_URB as u32, 0x4008_550C);
            assert_eq!(IOCTL as u32, 0xC010_5512);
        }
        assert_eq!(CLAIM_INTERFACE as u32, 0x8004_550F);
        assert_eq!(SET_INTERFACE as u32, 0x8008_5504);
        assert_eq!(DISCONNECT as u32, 0x5516);
        assert_eq!(GET_SPEED as u32, 0x551F);
    }
}
