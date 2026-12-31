// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A USB Audio 2.0 DAC for the tests, which answers the ioctls in place of the kernel: the
//! E1DA 9039S of the fixtures, whose controls hold what is written to them, which takes every
//! packet of audio, and whose input endpoints complete their packets without data.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rustix::io::Errno;
use rustix::ioctl::Opcode;

use super::{
    CONTROL, CtrlTransfer, IsoUrb, REAP_URB, REAP_URB_NDELAY, SET_INTERFACE, SUBMIT_URB,
    SetInterface, URB_TYPE_ISO, UsbFs,
};
use crate::BusSpeed;
use crate::device::UacDevice;

/// The CUR and RANGE requests of USB Audio 2.0.
const CUR: u8 = 1;
const RANGE: u8 = 2;

/// What the DAC holds and what was asked of it.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The replies, by request, `wValue` and `wIndex`.
    values: HashMap<(u8, u16, u16), Vec<u8>>,
    /// Every control written, in order.
    pub(crate) writes: Vec<Written>,
    /// The control, by entity, selector and channel, whose reads fail once it is written.
    pub(crate) unreadable_once_written: Option<(u8, u8, u8)>,
    /// The control whose value stays as it is, whatever is written to it.
    pub(crate) stuck: Option<(u8, u8, u8)>,
    /// Every alternate setting selected, in order, with its interface.
    pub(crate) selected: Vec<(u8, u8)>,
    /// The audio sent to the DAC.
    pub(crate) sent: Vec<u8>,
    /// The DAC is gone from the bus.
    pub(crate) unplugged: bool,
    /// The addresses of the URBs in flight.
    urbs: VecDeque<usize>,
}

/// A control written: its entity, selector and channel, and the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    pub(crate) control: (u8, u8, u8),
    pub(crate) value: Vec<u8>,
}

fn key(request: u8, (entity, selector, channel): (u8, u8, u8)) -> (u8, u16, u16) {
    (
        request,
        u16::from_be_bytes([selector, channel]),
        u16::from_be_bytes([entity, 0]),
    )
}

impl State {
    /// Sets the value a control holds.
    pub(crate) fn hold(&mut self, control: (u8, u8, u8), value: &[u8]) {
        self.values.insert(key(CUR, control), value.to_vec());
    }

    /// The value a control holds.
    pub(crate) fn held(&self, control: (u8, u8, u8)) -> &[u8] {
        &self.values[&key(CUR, control)]
    }

    /// Sets the range of a volume, in 1/256 dB.
    pub(crate) fn volume_range(&mut self, control: (u8, u8, u8), min: i16, max: i16, res: i16) {
        let reply = [1, min, max, res]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        self.values.insert(key(RANGE, control), reply);
    }
}

/// The DAC, shared by a [`UsbFs`] and its test.
#[derive(Clone, Debug, Default)]
pub(crate) struct FakeDac(Arc<Mutex<State>>);

impl FakeDac {
    /// The DAC as it is plugged in: at 48 kHz, with volumes from -127 to 0 dB, found at 0 dB
    /// and not muted.
    pub(crate) fn e1da() -> Self {
        let dac = Self::default();
        {
            let mut state = dac.state();
            let rates = include_bytes!("../../tests/fixtures/e1da-9039s-clock5-range.bin");
            state.values.insert((8, 0, 0), vec![1]);
            state.values.insert(key(RANGE, (5, 1, 0)), rates.to_vec());
            state.hold((5, 1, 0), &48_000u32.to_le_bytes());
            state.hold((5, 2, 0), &[1]);
            state.hold((3, 1, 0), &[0]);
            for channel in 0..=2 {
                state.volume_range((3, 2, channel), -127 * 256, 0, 128);
                state.hold((3, 2, channel), &[0, 0]);
            }
        }
        dac
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// The device file of the DAC.
    pub(crate) fn plug(&self) -> UsbFs {
        let descriptors = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/e1da-9039s.bin");
        UsbFs {
            fd: File::open(descriptors).unwrap().into(),
            fake: Some(self.clone()),
        }
    }

    /// The driver on the DAC.
    pub(crate) fn open(&self) -> UacDevice {
        UacDevice::connect(Arc::new(self.plug()), BusSpeed::Automatic, false).unwrap()
    }

    /// Answers an ioctl of [`UsbFs::call`].
    pub(super) fn call(&self, opcode: Opcode, arg: *mut c_void) -> io::Result<i32> {
        let unplugged = self.state().unplugged;
        match opcode {
            REAP_URB => {
                std::thread::sleep(Duration::from_millis(1));
                let (urb, status) = match (self.state().urbs.pop_front(), unplugged) {
                    (Some(urb), false) => (urb as *mut IsoUrb, 0),
                    (Some(urb), true) => (urb as *mut IsoUrb, -Errno::SHUTDOWN.raw_os_error()),
                    (None, false) => return Err(Errno::AGAIN.into()),
                    (None, true) => return Err(Errno::NODEV.into()),
                };
                // SAFETY: a URB submitted and not reaped yet, and the pointer the opcode fills.
                unsafe {
                    (*urb).header.status = status;
                    if (*urb).header.endpoint & 0x80 == 0 {
                        for packet in &mut (*urb).packets {
                            packet.actual_length = packet.length;
                        }
                    }
                    *arg.cast::<*mut c_void>() = urb.cast();
                }
                Ok(0)
            }
            REAP_URB_NDELAY => Err(Errno::AGAIN.into()),
            _ if unplugged => Err(Errno::NODEV.into()),
            SET_INTERFACE => {
                // SAFETY: the argument of the opcode.
                let request = unsafe { &*arg.cast::<SetInterface>() };
                let selected = (request.interface as u8, request.alt_setting as u8);
                self.state().selected.push(selected);
                Ok(0)
            }
            CONTROL => {
                // SAFETY: the argument of the opcode, whose data holds `length` bytes.
                let (transfer, data) = unsafe {
                    let transfer = &*arg.cast::<CtrlTransfer>();
                    let length = usize::from(transfer.length);
                    let data = std::slice::from_raw_parts_mut(transfer.data.cast(), length);
                    (transfer, data)
                };
                self.control(transfer, data)
            }
            SUBMIT_URB => {
                let state = &mut *self.state();
                // SAFETY: a URB of the engine, whose buffer holds `buffer_length` bytes.
                unsafe {
                    let header = &(*arg.cast::<IsoUrb>()).header;
                    if header.urb_type == URB_TYPE_ISO && header.endpoint & 0x80 == 0 {
                        let length = header.buffer_length as usize;
                        let audio = std::slice::from_raw_parts(header.buffer.cast(), length);
                        state.sent.extend_from_slice(audio);
                    }
                }
                state.urbs.push_back(arg as usize);
                Ok(0)
            }
            _ => Ok(0),
        }
    }

    fn control(&self, transfer: &CtrlTransfer, data: &mut [u8]) -> io::Result<i32> {
        let state = &mut *self.state();
        let address = (transfer.request, transfer.value, transfer.index);
        let [selector, channel] = transfer.value.to_be_bytes();
        let control = (transfer.index.to_be_bytes()[0], selector, channel);
        if transfer.request_type & 0x80 == 0 {
            if state.stuck != Some(control) {
                state.values.insert(address, data.to_vec());
            }
            state.writes.push(Written {
                control,
                value: data.to_vec(),
            });
            return Ok(data.len() as i32);
        }
        let written = state.writes.iter().any(|write| write.control == control);
        if written && state.unreadable_once_written == Some(control) {
            return Err(Errno::PIPE.into());
        }
        let reply = state.values.get(&address).ok_or(Errno::PIPE)?;
        let length = reply.len().min(data.len());
        data[..length].copy_from_slice(&reply[..length]);
        Ok(length as i32)
    }
}
