use std::time::Duration;

use anyhow::{Context, Result};
use serialport::{DataBits, FlowControl, Parity, SerialPort, SerialPortType, StopBits};

#[derive(Clone, Debug)]
pub struct PortSummary {
    pub name: String,
    pub kind: String,
    pub is_usb: bool,
}

pub fn list_ports() -> Result<Vec<PortSummary>> {
    let ports = serialport::available_ports().context("could not enumerate serial ports")?;
    let ports = ports
        .into_iter()
        .map(|port| {
            let (kind, is_usb) = match port.port_type {
                SerialPortType::UsbPort(usb) => {
                    let mut details = vec![format!("USB {:04x}:{:04x}", usb.vid, usb.pid)];
                    details.extend(usb.manufacturer.filter(|value| !value.is_empty()));
                    details.extend(usb.product.filter(|value| !value.is_empty()));
                    if let Some(serial) = usb.serial_number.filter(|value| !value.is_empty()) {
                        details.push(format!("serial {serial}"));
                    }
                    (details.join(" · "), true)
                }
                SerialPortType::BluetoothPort => ("Bluetooth".into(), false),
                SerialPortType::PciPort => ("PCI".into(), false),
                SerialPortType::Unknown => ("Serial".into(), false),
            };
            PortSummary {
                name: port.port_name,
                kind,
                is_usb,
            }
        })
        .collect();
    #[cfg(target_os = "macos")]
    let ports = prefer_macos_callout_ports(ports);
    Ok(ports)
}

#[cfg(any(target_os = "macos", test))]
fn prefer_macos_callout_ports(mut ports: Vec<PortSummary>) -> Vec<PortSummary> {
    // macOS can expose a callout and a dial-in path for the same serial port.
    let callout_names: std::collections::HashSet<_> = ports
        .iter()
        .filter_map(|port| port.name.strip_prefix("/dev/cu."))
        .map(str::to_owned)
        .collect();
    ports.retain(|port| {
        port.name
            .strip_prefix("/dev/tty.")
            .is_none_or(|name| !callout_names.contains(name))
    });
    ports
}

pub fn open(name: &str, baud: u32, timeout: Duration) -> Result<Box<dyn SerialPort>> {
    serialport::new(name, baud)
        .data_bits(DataBits::Eight)
        .parity(Parity::None)
        .stop_bits(StopBits::One)
        .flow_control(FlowControl::None)
        .timeout(timeout)
        .open()
        .with_context(|| format!("could not open serial port {name} at {baud} baud"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_port_listing_prefers_callout_and_keeps_distinct_ports() {
        let ports = [
            "/dev/tty.wchusbserial130",
            "/dev/cu.wchusbserial130",
            "/dev/cu.wchusbserial131",
            "/dev/tty.wchusbserial131",
            "/dev/tty.wchusbserial132",
        ]
        .into_iter()
        .map(|name| PortSummary {
            name: name.into(),
            kind: "USB 1a86:5523".into(),
            is_usb: true,
        })
        .collect();

        let ports = prefer_macos_callout_ports(ports);
        let names: Vec<_> = ports.iter().map(|port| port.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "/dev/cu.wchusbserial130",
                "/dev/cu.wchusbserial131",
                "/dev/tty.wchusbserial132",
            ]
        );
    }
}
