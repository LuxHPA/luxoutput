// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Class-specific control requests of USB Audio 1.0 and 2.0: clocks and
//! sampling frequency, the controls of the units, of the AudioStreaming
//! interfaces and of their endpoints, status of an entity.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use log::debug;

use crate::audio::UacVersion;
use crate::error::{Error, Result};
use crate::usbfs::UsbFs;

const TIMEOUT_MS: u32 = 5000;

const TYPE_CLASS_INTERFACE_OUT: u8 = 0x21;
const TYPE_CLASS_INTERFACE_IN: u8 = 0xA1;
const TYPE_CLASS_ENDPOINT_OUT: u8 = 0x22;
const TYPE_CLASS_ENDPOINT_IN: u8 = 0xA2;
const TYPE_VENDOR_INTERFACE_OUT: u8 = 0x41;
const TYPE_STANDARD_DEVICE_IN: u8 = 0x80;
const TYPE_MASK: u8 = 0x60;
const TYPE_CLASS: u8 = 0x20;
const GET_CONFIGURATION: u8 = 0x08;
const GET_DESCRIPTOR: u8 = 0x06;
const DESCRIPTOR_STRING: u16 = 0x03;

const UAC2_CUR: u8 = 0x01;
const UAC2_RANGE: u8 = 0x02;
const UAC1_SET_CUR: u8 = 0x01;
const UAC1_GET_CUR: u8 = 0x81;
const UAC1_GET_MIN: u8 = 0x82;
const UAC1_GET_MAX: u8 = 0x83;
const UAC1_GET_RES: u8 = 0x84;
const UAC1_GET_STAT: u8 = 0xFF;

const CS_SAM_FREQ: u8 = 0x01;
const CS_CLOCK_VALID: u8 = 0x02;
const CX_CLOCK_SELECTOR: u8 = 0x01;
const CM_NUMERATOR: u8 = 0x01;
const CM_DENOMINATOR: u8 = 0x02;
const AS_ACT_ALT_SETTING: u8 = 0x01;
const AS_VAL_ALT_SETTINGS: u8 = 0x02;
const UAC1_EP_SAMPLING_FREQ: u8 = 0x01;
const UAC1_EP_PITCH: u8 = 0x02;
const UAC2_EP_PITCH: u8 = 0x01;
pub(crate) const UAC2_EP_DATA_OVERRUN: u8 = 0x02;
pub(crate) const UAC2_EP_DATA_UNDERRUN: u8 = 0x03;
const UAC2_SU_SELECTOR: u8 = 0x01;
const UAC2_MU_MIXER: u8 = 0x01;
/// The Enable control of every Processing, Extension and Effect Unit.
const ENABLE: u8 = 0x01;
pub(crate) const FU_MUTE: u8 = 0x01;
pub(crate) const FU_VOLUME: u8 = 0x02;
/// The vendor request of the ITF-USB DSD DACs that switches them between
/// PCM and native DSD (Linux `snd_usb_select_mode_quirk`).
const ITF_DSD_MODE: u8 = 0x00;

/// A subrange of a USB Audio 2.0 RANGE response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subrange<T> {
    pub min: T,
    pub max: T,
    pub res: T,
}

/// Parses the sample rate subranges of a clock RANGE response: the
/// complete ones of those it announces, as Linux reads a short response.
pub fn parse_rate_ranges(raw: &[u8]) -> Vec<Subrange<u32>> {
    let count = raw
        .get(..2)
        .map(|count| u16::from_le_bytes([count[0], count[1]]) as usize)
        .unwrap_or(0);
    let body = raw.get(2..).unwrap_or_default();
    body.as_chunks::<12>()
        .0
        .iter()
        .take(count)
        .map(|chunk| {
            let at = |offset: usize| {
                u32::from_le_bytes(chunk[offset..offset + 4].try_into().unwrap_or_default())
            };
            Subrange {
                min: at(0),
                max: at(4),
                res: at(8),
            }
        })
        .collect()
}

/// Issues the class-specific requests of one audio function.
#[derive(Debug, Clone)]
pub struct Controls {
    usb: Arc<UsbFs>,
    version: UacVersion,
    interface: u8,
    delay: Duration,
    /// Transfers done since the last summary, and those among them that failed.
    transfers: Arc<AtomicU32>,
    failed: Arc<AtomicU32>,
}

impl Controls {
    pub fn new(usb: Arc<UsbFs>, version: UacVersion, interface: u8, delay: Duration) -> Self {
        Controls {
            usb,
            version,
            interface,
            delay,
            transfers: Arc::default(),
            failed: Arc::default(),
        }
    }

    /// Logs how many transfers `operation` took and how many failed, then counts again.
    pub(crate) fn summary(&self, operation: &str) {
        let transfers = self.transfers.swap(0, Ordering::Relaxed);
        let failed = self.failed.swap(0, Ordering::Relaxed);
        if transfers > 0 {
            debug!("{operation}: {transfers} control transfers, {failed} failed");
        }
    }

    /// One control transfer, counted for the summary of the operation; a
    /// failure goes to the log. A class-specific one waits the delay the
    /// device needs after it.
    fn transfer(
        &self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
    ) -> Result<usize> {
        let result = self
            .usb
            .control(request_type, request, value, index, data, TIMEOUT_MS);
        if request_type & TYPE_MASK == TYPE_CLASS && !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        self.transfers.fetch_add(1, Ordering::Relaxed);
        result.map_err(|error| {
            self.failed.fetch_add(1, Ordering::Relaxed);
            debug!(
                "control {request_type:#04x} {request:#04x} value {value:#06x} index {index:#06x} failed: {error}"
            );
            Error::io("control request", error)
        })
    }

    fn entity_index(&self, entity: u8) -> u16 {
        (entity as u16) << 8 | self.interface as u16
    }

    fn get_entity(
        &self,
        request: u8,
        selector: u8,
        channel: u8,
        entity: u8,
        data: &mut [u8],
    ) -> Result<usize> {
        let value = (selector as u16) << 8 | channel as u16;
        self.transfer(
            TYPE_CLASS_INTERFACE_IN,
            request,
            value,
            self.entity_index(entity),
            data,
        )
    }

    fn get_cur_request(&self) -> u8 {
        match self.version {
            UacVersion::V1 => UAC1_GET_CUR,
            UacVersion::V2 => UAC2_CUR,
        }
    }

    fn set_cur_request(&self) -> u8 {
        match self.version {
            UacVersion::V1 => UAC1_SET_CUR,
            UacVersion::V2 => UAC2_CUR,
        }
    }

    /// The current value of a control of an entity; returns the bytes the
    /// device sent.
    pub fn get(&self, entity: u8, selector: u8, channel: u8, data: &mut [u8]) -> Result<usize> {
        self.get_entity(self.get_cur_request(), selector, channel, entity, data)
    }

    /// Sets the current value of a control of an entity.
    pub fn set(&self, entity: u8, selector: u8, channel: u8, data: &[u8]) -> Result<()> {
        let value = (selector as u16) << 8 | channel as u16;
        self.transfer(
            TYPE_CLASS_INTERFACE_OUT,
            self.set_cur_request(),
            value,
            self.entity_index(entity),
            &mut data.to_vec(),
        )
        .map(drop)
    }

    /// The current value of a one-byte control, if the reply is whole.
    fn get_byte(&self, entity: u8, selector: u8, channel: u8) -> Result<u8> {
        let mut data = [0u8; 1];
        match self.get(entity, selector, channel, &mut data)? {
            1 => Ok(data[0]),
            _ => Err(Error::Descriptor(format!(
                "entity {entity} control {selector:#04x}: empty reply"
            ))),
        }
    }

    /// The current value of a two-byte control, if the reply is whole.
    fn get_i16(&self, entity: u8, selector: u8, channel: u8) -> Result<i16> {
        let mut data = [0u8; 2];
        match self.get(entity, selector, channel, &mut data)? {
            2 => Ok(i16::from_le_bytes(data)),
            _ => Err(Error::Descriptor(format!(
                "entity {entity} control {selector:#04x}: short reply"
            ))),
        }
    }

    /// The active configuration value.
    pub fn configuration(&self) -> Result<u8> {
        let mut data = [0u8; 1];
        self.transfer(TYPE_STANDARD_DEVICE_IN, GET_CONFIGURATION, 0, 0, &mut data)?;
        Ok(data[0])
    }

    /// A string descriptor, in the first language of the device.
    pub fn string(&self, index: u8) -> Result<String> {
        let mut languages = [0u8; 4];
        let done = self.transfer(
            TYPE_STANDARD_DEVICE_IN,
            GET_DESCRIPTOR,
            DESCRIPTOR_STRING << 8,
            0,
            &mut languages,
        )?;
        if done < 4 {
            return Err(Error::Descriptor("no string language".into()));
        }
        let mut raw = [0u8; 255];
        let done = self.transfer(
            TYPE_STANDARD_DEVICE_IN,
            GET_DESCRIPTOR,
            DESCRIPTOR_STRING << 8 | index as u16,
            u16::from_le_bytes([languages[2], languages[3]]),
            &mut raw,
        )?;
        let units: Vec<u16> = raw[2..done.min(raw[0] as usize).max(2)]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|unit| u16::from_le_bytes(*unit))
            .collect();
        Ok(String::from_utf16_lossy(&units))
    }

    /// Raw RANGE response of the sampling frequency of a clock source.
    pub fn clock_rate_ranges_raw(&self, clock: u8) -> Result<Vec<u8>> {
        let mut count = [0u8; 2];
        self.get_entity(UAC2_RANGE, CS_SAM_FREQ, 0, clock, &mut count)?;
        let subranges = u16::from_le_bytes(count) as usize;
        let mut raw = vec![0u8; 2 + 12 * subranges];
        let done = self.get_entity(UAC2_RANGE, CS_SAM_FREQ, 0, clock, &mut raw)?;
        raw.truncate(done);
        Ok(raw)
    }

    /// Current sampling frequency of a clock source, if the reply is whole.
    pub fn clock_rate(&self, clock: u8) -> Result<Option<u32>> {
        let mut data = [0u8; 4];
        let done = self.get(clock, CS_SAM_FREQ, 0, &mut data)?;
        Ok((done == 4).then(|| u32::from_le_bytes(data)))
    }

    /// Sets the sampling frequency of a clock source.
    pub fn set_clock_rate(&self, clock: u8, rate: u32) -> Result<()> {
        self.set(clock, CS_SAM_FREQ, 0, &rate.to_le_bytes())
    }

    /// Whether a clock source reports a valid clock.
    pub fn clock_valid(&self, clock: u8) -> Result<bool> {
        Ok(self.get_byte(clock, CS_CLOCK_VALID, 0)? != 0)
    }

    /// The selected input pin of a clock selector, from 1.
    pub fn clock_selector(&self, selector: u8) -> Result<u8> {
        self.get_byte(selector, CX_CLOCK_SELECTOR, 0)
    }

    /// Selects an input pin of a clock selector, from 1.
    pub fn set_clock_selector(&self, selector: u8, pin: u8) -> Result<()> {
        self.set(selector, CX_CLOCK_SELECTOR, 0, &[pin])
    }

    /// The numerator and the denominator of a clock multiplier.
    pub fn clock_ratio(&self, multiplier: u8) -> Result<(u16, u16)> {
        Ok((
            self.get_i16(multiplier, CM_NUMERATOR, 0)? as u16,
            self.get_i16(multiplier, CM_DENOMINATOR, 0)? as u16,
        ))
    }

    /// Sets the sampling frequency on a USB Audio 1.0 endpoint.
    pub fn set_endpoint_rate(&self, endpoint: u8, rate: u32) -> Result<()> {
        let mut data = [rate as u8, (rate >> 8) as u8, (rate >> 16) as u8];
        let value = (UAC1_EP_SAMPLING_FREQ as u16) << 8;
        self.transfer(
            TYPE_CLASS_ENDPOINT_OUT,
            UAC1_SET_CUR,
            value,
            endpoint as u16,
            &mut data,
        )
        .map(drop)
    }

    /// Sampling frequency of a USB Audio 1.0 endpoint, if the reply is whole.
    pub fn endpoint_rate(&self, endpoint: u8) -> Result<Option<u32>> {
        let mut data = [0u8; 3];
        let value = (UAC1_EP_SAMPLING_FREQ as u16) << 8;
        let done = self.transfer(
            TYPE_CLASS_ENDPOINT_IN,
            UAC1_GET_CUR,
            value,
            endpoint as u16,
            &mut data,
        )?;
        Ok((done == 3).then(|| u32::from_le_bytes([data[0], data[1], data[2], 0])))
    }

    /// Turns the Pitch control of an endpoint on.
    pub fn enable_pitch(&self, endpoint: u8) -> Result<()> {
        let selector = match self.version {
            UacVersion::V1 => UAC1_EP_PITCH,
            UacVersion::V2 => UAC2_EP_PITCH,
        };
        self.transfer(
            TYPE_CLASS_ENDPOINT_OUT,
            self.set_cur_request(),
            (selector as u16) << 8,
            endpoint as u16,
            &mut [1],
        )
        .map(drop)
    }

    /// The Data Overrun or Data Underrun control of a USB Audio 2.0
    /// endpoint: whether the condition occurred since it was last read.
    pub fn endpoint_condition(&self, endpoint: u8, selector: u8) -> Result<bool> {
        let mut data = [0u8; 1];
        let done = self.transfer(
            TYPE_CLASS_ENDPOINT_IN,
            UAC2_CUR,
            (selector as u16) << 8,
            endpoint as u16,
            &mut data,
        )?;
        Ok(done == 1 && data[0] != 0)
    }

    /// Active alternate setting of a USB Audio 2.0 streaming interface.
    pub fn active_alt_setting(&self, interface: u8) -> Result<u8> {
        let mut data = [0u8; 1];
        let value = (AS_ACT_ALT_SETTING as u16) << 8;
        self.transfer(
            TYPE_CLASS_INTERFACE_IN,
            UAC2_CUR,
            value,
            interface as u16,
            &mut data,
        )?;
        Ok(data[0])
    }

    /// The alternate settings of a USB Audio 2.0 streaming interface that
    /// are valid at the current sample rate.
    pub fn valid_alt_settings(&self, interface: u8) -> Result<Vec<u8>> {
        let mut data = [0u8; 33];
        let value = (AS_VAL_ALT_SETTINGS as u16) << 8;
        let done = self.transfer(
            TYPE_CLASS_INTERFACE_IN,
            UAC2_CUR,
            value,
            interface as u16,
            &mut data,
        )?;
        let size = data[0] as usize;
        let bitmap = data
            .get(1..1 + size)
            .filter(|_| size < done)
            .ok_or_else(|| Error::Descriptor("short valid alternate settings".into()))?;
        Ok((0..8 * size)
            .filter(|bit| bitmap[bit / 8] & (1 << (bit % 8)) != 0)
            .map(|bit| bit as u8)
            .collect())
    }

    /// Volume range of a Feature Unit channel in 1/256 dB.
    pub fn volume_range(&self, unit: u8, channel: u8) -> Result<Subrange<i16>> {
        match self.version {
            UacVersion::V1 => {
                // A short reply is an error: the volume stays unwritten.
                let read = |request: u8| -> Result<i16> {
                    let mut data = [0u8; 2];
                    match self.get_entity(request, FU_VOLUME, channel, unit, &mut data)? {
                        2 => Ok(i16::from_le_bytes(data)),
                        _ => Err(Error::Descriptor(format!(
                            "unit {unit} volume range {request:#04x}: short reply"
                        ))),
                    }
                };
                Ok(Subrange {
                    min: read(UAC1_GET_MIN)?,
                    max: read(UAC1_GET_MAX)?,
                    res: read(UAC1_GET_RES)?,
                })
            }
            UacVersion::V2 => {
                let mut raw = [0u8; 8];
                let done = self.get_entity(UAC2_RANGE, FU_VOLUME, channel, unit, &mut raw)?;
                if done < raw.len() {
                    return Err(Error::Descriptor(format!(
                        "unit {unit} volume range: short reply"
                    )));
                }
                let at = |offset: usize| i16::from_le_bytes([raw[offset], raw[offset + 1]]);
                Ok(Subrange {
                    min: at(2),
                    max: at(4),
                    res: at(6),
                })
            }
        }
    }

    /// Current volume of a Feature Unit channel, raw.
    pub fn volume(&self, unit: u8, channel: u8) -> Result<i16> {
        self.get_i16(unit, FU_VOLUME, channel)
    }

    /// Sets the volume of a Feature Unit channel, raw.
    pub fn set_volume(&self, unit: u8, channel: u8, value: i16) -> Result<()> {
        self.set(unit, FU_VOLUME, channel, &value.to_le_bytes())
    }

    /// Current mute of a Feature Unit channel.
    pub fn mute(&self, unit: u8, channel: u8) -> Result<bool> {
        Ok(self.get_byte(unit, FU_MUTE, channel)? != 0)
    }

    /// Mutes or unmutes a Feature Unit channel.
    pub fn set_mute(&self, unit: u8, channel: u8, mute: bool) -> Result<()> {
        self.set(unit, FU_MUTE, channel, &[mute as u8])
    }

    /// `wValue` of the Mixer Control from input channel `input` to output
    /// channel `output` of a Mixer Unit with `outputs` output channels, all
    /// from 1. A UAC2 Mixer Control Number past 255 is unsupported, as
    /// Linux refuses such a unit.
    fn mixer_value(&self, input: u8, output: u8, outputs: u8) -> Result<(u8, u8)> {
        match self.version {
            UacVersion::V1 => Ok((input, output)),
            UacVersion::V2 => {
                let number = (u16::from(input) - 1) * u16::from(outputs) + u16::from(output) - 1;
                u8::try_from(number)
                    .map(|number| (UAC2_MU_MIXER, number))
                    .map_err(|_| Error::Unsupported(format!("mixer control number {number}")))
            }
        }
    }

    /// The gain of a Mixer Control in 1/256 dB.
    pub fn mixer(&self, unit: u8, input: u8, output: u8, outputs: u8) -> Result<i16> {
        let (selector, channel) = self.mixer_value(input, output, outputs)?;
        self.get_i16(unit, selector, channel)
    }

    /// The selected input pin of a Selector Unit, from 1.
    pub fn selector_unit(&self, unit: u8) -> Result<u8> {
        let selector = match self.version {
            UacVersion::V1 => 0,
            UacVersion::V2 => UAC2_SU_SELECTOR,
        };
        self.get_byte(unit, selector, 0)
    }

    /// The Enable control of a Processing, Extension or Effect Unit, of
    /// one channel for an Effect Unit.
    pub fn enabled(&self, unit: u8, channel: u8) -> Result<bool> {
        Ok(self.get_byte(unit, ENABLE, channel)? != 0)
    }

    /// The USB Audio 1.0 Get Status request to an entity of the
    /// AudioControl interface, the answer to its status interrupt, which
    /// clears the interrupt pending bit. The status message is reserved and
    /// comes back empty.
    pub fn status(&self, entity: u8) -> Result<()> {
        let mut data = [0u8; 2];
        self.transfer(
            TYPE_CLASS_INTERFACE_IN,
            UAC1_GET_STAT,
            0,
            self.entity_index(entity),
            &mut data,
        )
        .map(drop)
    }

    /// Switches an ITF-USB DSD DAC to native DSD or back to PCM and DoP.
    pub fn set_dsd_mode(&self, native: bool) -> Result<()> {
        self.transfer(
            TYPE_VENDOR_INTERFACE_OUT,
            ITF_DSD_MODE,
            native as u16,
            1,
            &mut [],
        )
        .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rate_ranges() {
        let mut raw = vec![2, 0];
        for value in [44100u32, 44100, 0, 48000, 192000, 32000] {
            raw.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(
            parse_rate_ranges(&raw),
            [
                Subrange {
                    min: 44100,
                    max: 44100,
                    res: 0
                },
                Subrange {
                    min: 48000,
                    max: 192000,
                    res: 32000
                }
            ]
        );
        assert_eq!(parse_rate_ranges(&raw[..20]).len(), 1);
    }
}
