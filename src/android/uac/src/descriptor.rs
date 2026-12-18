// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Standard USB descriptors: device, configuration, interface association,
//! interface and endpoint, with the class-specific descriptors that follow
//! each interface and endpoint kept as raw bytes.

use std::fmt;

use crate::error::{Error, Result};

pub const TYPE_DEVICE: u8 = 1;
pub const TYPE_CONFIGURATION: u8 = 2;
pub const TYPE_INTERFACE: u8 = 4;
pub const TYPE_ENDPOINT: u8 = 5;
pub const TYPE_INTERFACE_ASSOCIATION: u8 = 11;
pub const TYPE_SS_ENDPOINT_COMPANION: u8 = 0x30;

/// The device descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub usb_version: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub max_packet_size0: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_version: u16,
    pub manufacturer_index: u8,
    pub product_index: u8,
    pub serial_index: u8,
    pub configurations: u8,
}

/// An interface association.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceAssociation {
    pub first_interface: u8,
    pub interface_count: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

/// Transfer type of an endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferType {
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

/// Synchronization type of an isochronous endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncType {
    None,
    Asynchronous,
    Adaptive,
    Synchronous,
}

/// Usage type of an isochronous endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageType {
    Data,
    Feedback,
    ImplicitFeedbackData,
    Reserved,
}

/// An endpoint and the class-specific descriptors after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
    pub interval: u8,
    /// `bRefresh` of the 9-byte audio endpoint descriptor of USB Audio 1.
    pub refresh: Option<u8>,
    /// `bSynchAddress` of the 9-byte audio endpoint descriptor of USB Audio 1.
    pub sync_address: Option<u8>,
    pub extra: Vec<Vec<u8>>,
}

impl Endpoint {
    /// The endpoint sends data to the host.
    pub fn is_in(&self) -> bool {
        self.address & 0x80 != 0
    }

    pub fn transfer_type(&self) -> TransferType {
        match self.attributes & 0x03 {
            0 => TransferType::Control,
            1 => TransferType::Isochronous,
            2 => TransferType::Bulk,
            _ => TransferType::Interrupt,
        }
    }

    pub fn sync_type(&self) -> SyncType {
        match (self.attributes >> 2) & 0x03 {
            0 => SyncType::None,
            1 => SyncType::Asynchronous,
            2 => SyncType::Adaptive,
            _ => SyncType::Synchronous,
        }
    }

    pub fn usage_type(&self) -> UsageType {
        match (self.attributes >> 4) & 0x03 {
            0 => UsageType::Data,
            1 => UsageType::Feedback,
            2 => UsageType::ImplicitFeedbackData,
            _ => UsageType::Reserved,
        }
    }

    /// Bytes per service interval. At SuperSpeed and above they are the
    /// `wBytesPerInterval` of the SuperSpeed Endpoint Companion (USB 3.2
    /// 9.6.7), where bits 12..11 of `wMaxPacketSize` are reserved; below,
    /// the packet size times the transactions of a high-bandwidth endpoint.
    pub fn max_payload(&self, super_speed: bool) -> usize {
        let companion = self
            .extra
            .iter()
            .find(|d| d.len() >= 6 && d[1] == TYPE_SS_ENDPOINT_COMPANION);
        match companion {
            Some(companion) if super_speed => le16(companion, 4) as usize,
            _ => {
                let base = (self.max_packet_size & 0x07FF) as usize;
                let transactions = ((self.max_packet_size >> 11) & 0x03) as usize + 1;
                base * transactions
            }
        }
    }
}

/// One alternate setting of an interface and the descriptors after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub number: u8,
    pub alt_setting: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub name_index: u8,
    pub extra: Vec<Vec<u8>>,
    pub endpoints: Vec<Endpoint>,
}

/// A configuration with every alternate setting of every interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    pub value: u8,
    pub attributes: u8,
    pub max_power: u8,
    pub associations: Vec<InterfaceAssociation>,
    pub interfaces: Vec<Interface>,
}

/// Every descriptor the device reported, as usbfs returns them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptors {
    pub device: DeviceDescriptor,
    pub configurations: Vec<Configuration>,
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

impl Descriptors {
    /// Parses the device descriptor followed by the configuration
    /// descriptors.
    pub fn parse(raw: &[u8]) -> Result<Self> {
        if raw.len() < 18 || raw[0] < 18 || raw[0] as usize > raw.len() || raw[1] != TYPE_DEVICE {
            return Err(Error::Descriptor("missing device descriptor".into()));
        }
        let device = DeviceDescriptor {
            usb_version: le16(raw, 2),
            class: raw[4],
            subclass: raw[5],
            protocol: raw[6],
            max_packet_size0: raw[7],
            vendor_id: le16(raw, 8),
            product_id: le16(raw, 10),
            device_version: le16(raw, 12),
            manufacturer_index: raw[14],
            product_index: raw[15],
            serial_index: raw[16],
            configurations: raw[17],
        };
        let mut configurations = Vec::new();
        let mut rest = &raw[raw[0] as usize..];
        while rest.len() >= 9 {
            if rest[1] != TYPE_CONFIGURATION {
                return Err(Error::Descriptor(format!(
                    "descriptor type {} where a configuration was expected",
                    rest[1]
                )));
            }
            let total = (le16(rest, 2) as usize).min(rest.len());
            if total < 9 || (rest[0] as usize) < 9 || rest[0] as usize > total {
                return Err(Error::Descriptor(format!(
                    "configuration of {total} bytes with a header of {}",
                    rest[0]
                )));
            }
            configurations.push(parse_configuration(&rest[..total])?);
            rest = &rest[total..];
        }
        Ok(Descriptors {
            device,
            configurations,
        })
    }
}

fn parse_configuration(raw: &[u8]) -> Result<Configuration> {
    let mut configuration = Configuration {
        value: raw[5],
        attributes: raw[7],
        max_power: raw[8],
        associations: Vec::new(),
        interfaces: Vec::new(),
    };
    let mut at = raw[0] as usize;
    while at + 2 <= raw.len() {
        let length = raw[at] as usize;
        if length < 2 || at + length > raw.len() {
            return Err(Error::Descriptor(format!(
                "descriptor of {length} bytes at offset {at}"
            )));
        }
        let descriptor = &raw[at..at + length];
        match descriptor[1] {
            TYPE_INTERFACE if length >= 9 => configuration.interfaces.push(Interface {
                number: descriptor[2],
                alt_setting: descriptor[3],
                class: descriptor[5],
                subclass: descriptor[6],
                protocol: descriptor[7],
                name_index: descriptor[8],
                extra: Vec::new(),
                endpoints: Vec::new(),
            }),
            TYPE_ENDPOINT if length >= 7 => {
                let interface = configuration
                    .interfaces
                    .last_mut()
                    .ok_or_else(|| Error::Descriptor("endpoint outside an interface".into()))?;
                interface.endpoints.push(Endpoint {
                    address: descriptor[2],
                    attributes: descriptor[3],
                    max_packet_size: le16(descriptor, 4),
                    interval: descriptor[6],
                    refresh: (length >= 9).then(|| descriptor[7]),
                    sync_address: (length >= 9).then(|| descriptor[8]),
                    extra: Vec::new(),
                });
            }
            TYPE_INTERFACE_ASSOCIATION if length >= 8 => {
                configuration.associations.push(InterfaceAssociation {
                    first_interface: descriptor[2],
                    interface_count: descriptor[3],
                    class: descriptor[4],
                    subclass: descriptor[5],
                    protocol: descriptor[6],
                })
            }
            _ => {
                if let Some(interface) = configuration.interfaces.last_mut() {
                    match interface.endpoints.last_mut() {
                        Some(endpoint) => endpoint.extra.push(descriptor.to_vec()),
                        None => interface.extra.push(descriptor.to_vec()),
                    }
                }
            }
        }
        at += length;
    }
    Ok(configuration)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

impl fmt::Display for Descriptors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.device;
        writeln!(
            f,
            "device {:04x}:{:04x} bcdDevice {:04x} bcdUSB {:04x} class {}/{}/{} ep0 {} configurations {}",
            d.vendor_id,
            d.product_id,
            d.device_version,
            d.usb_version,
            d.class,
            d.subclass,
            d.protocol,
            d.max_packet_size0,
            d.configurations
        )?;
        for configuration in &self.configurations {
            writeln!(
                f,
                "  configuration {} attributes {:#04x} max power {} mA",
                configuration.value,
                configuration.attributes,
                configuration.max_power as u32 * 2
            )?;
            for association in &configuration.associations {
                writeln!(
                    f,
                    "    association interfaces {}..{} class {}/{}/{:#04x}",
                    association.first_interface,
                    association
                        .first_interface
                        .saturating_add(association.interface_count),
                    association.class,
                    association.subclass,
                    association.protocol
                )?;
            }
            for interface in &configuration.interfaces {
                writeln!(
                    f,
                    "    interface {} alt {} class {}/{}/{:#04x} endpoints {}",
                    interface.number,
                    interface.alt_setting,
                    interface.class,
                    interface.subclass,
                    interface.protocol,
                    interface.endpoints.len()
                )?;
                for extra in &interface.extra {
                    writeln!(f, "      class-specific {}", hex(extra))?;
                }
                for endpoint in &interface.endpoints {
                    writeln!(
                        f,
                        "      endpoint {:#04x} {:?} sync {:?} usage {:?} max packet {:#06x} ({} bytes) interval {}{}",
                        endpoint.address,
                        endpoint.transfer_type(),
                        endpoint.sync_type(),
                        endpoint.usage_type(),
                        endpoint.max_packet_size,
                        endpoint.max_payload(false),
                        endpoint.interval,
                        match (endpoint.refresh, endpoint.sync_address) {
                            (Some(refresh), Some(sync)) =>
                                format!(" refresh {refresh} sync address {sync:#04x}"),
                            _ => String::new(),
                        }
                    )?;
                    for extra in &endpoint.extra {
                        writeln!(f, "        class-specific {}", hex(extra))?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const E1DA: &[u8] = include_bytes!("../tests/fixtures/e1da-9039s.bin");

    #[test]
    fn parses_the_e1da_descriptors() {
        let descriptors = Descriptors::parse(E1DA).unwrap();
        assert_eq!(descriptors.device.vendor_id, 0x2fc6);
        assert_eq!(descriptors.device.product_id, 0x6013);
        assert_eq!(descriptors.device.device_version, 0x0201);
        assert_eq!(descriptors.configurations.len(), 1);
        let configuration = &descriptors.configurations[0];
        assert_eq!(configuration.associations.len(), 1);
        assert_eq!(configuration.interfaces.len(), 8);
        let alt4 = &configuration.interfaces[5];
        assert_eq!((alt4.number, alt4.alt_setting), (1, 4));
        assert_eq!(alt4.endpoints.len(), 2);
        assert_eq!(alt4.endpoints[0].address, 0x01);
        assert_eq!(alt4.endpoints[0].sync_type(), SyncType::Asynchronous);
        assert_eq!(alt4.endpoints[0].max_payload(false), 776);
        assert_eq!(alt4.endpoints[1].usage_type(), UsageType::Feedback);
        assert_eq!(alt4.endpoints[1].interval, 4);
        assert_eq!(alt4.extra.len(), 2);
    }

    #[test]
    fn rejects_truncated_input() {
        assert!(Descriptors::parse(&E1DA[..10]).is_err());
        assert!(Descriptors::parse(&E1DA[..40]).is_err());
    }

    #[test]
    fn high_bandwidth_payload_counts_transactions() {
        let endpoint = Endpoint {
            address: 1,
            attributes: 5,
            max_packet_size: 0x1400,
            interval: 1,
            refresh: None,
            sync_address: None,
            extra: Vec::new(),
        };
        assert_eq!(endpoint.max_payload(false), 3 * 1024);
    }
}
