//! Runs on a real board: finding its port and sending a program to it.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serialport::SerialPort;

use crate::cli::SerialArgs;
use crate::config::{Board, Config};
use crate::console::{self, ConsoleKind, Watch};
use crate::ihex::{self, HexOptions};
use crate::kermit::{self, KermitOptions};
use crate::serial;

pub fn open(config: &Config, args: &SerialArgs) -> Result<Box<dyn SerialPort>> {
    let name = match args.port.as_ref().or(config.serial.port.as_ref()) {
        Some(name) => name.clone(),
        None => auto_detect_port()?,
    };
    serial::open(
        &name,
        args.baud.unwrap_or(config.serial.baud),
        Duration::from_millis(config.serial.read_timeout_ms),
    )
}

pub fn monitor(port: Box<dyn SerialPort>, watch: &Watch) -> Result<()> {
    let writer = port
        .try_clone()
        .context("could not clone serial port for interactive input")?;
    console::console(port, Box::new(writer), ConsoleKind::Uart, watch)
}

/// Kermit on the m68k, Intel hex through the monitor on the 6502.
pub fn upload(port: &mut dyn SerialPort, file: &Path, config: &Config) -> Result<()> {
    if !file.is_file() {
        bail!("binary does not exist: {}", file.display());
    }
    eprintln!("Uploading {}", file.display());
    let name = match config.project.board {
        Board::RoscoM68k => upload_with_kermit(port, file, config)?,
        Board::Rosco6502 => upload_as_hex(port, file, config)?,
    };
    eprintln!("\rUploaded {name} successfully.                    ");
    Ok(())
}

fn upload_with_kermit(port: &mut dyn SerialPort, file: &Path, config: &Config) -> Result<String> {
    let cancel = AtomicBool::new(false);
    let options = KermitOptions {
        max_retries: config.upload.max_retries,
        packet_timeout: Duration::from_millis(config.upload.packet_timeout_ms),
    };
    // Nothing else is printed until the firmware answers, which looks like a
    // hang.
    let patience = options.packet_timeout * options.max_retries.max(1);
    eprint!(
        "Waiting for the board to accept it (up to {} s)...",
        patience.as_secs()
    );

    let mut line = ProgressLine::default();
    kermit::send_file(port, file, &cancel, options, |progress| {
        line.show(&progress.name, progress.sent, progress.total);
    })
    .map_err(|error| {
        eprintln!();
        if line.started() {
            return error;
        }
        anyhow!(
            "{error:#}\n  The board did not answer at {} baud. Press reset, wait \
             for the firmware's banner, then upload again; if `rosco monitor` \
             shows no banner either, serial.baud does not match the firmware.",
            port.baud_rate().unwrap_or_default()
        )
    })
}

fn upload_as_hex(port: &mut dyn SerialPort, file: &Path, config: &Config) -> Result<String> {
    let bytes =
        std::fs::read(file).with_context(|| format!("could not read {}", file.display()))?;
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "PROGRAM.BIN".into());
    let options = HexOptions {
        load_address: load_address(config)?,
        reply_timeout: Duration::from_millis(config.upload.packet_timeout_ms),
        max_retries: config.upload.max_retries,
    };

    let mut line = ProgressLine::default();
    ihex::send_program(port, &name, &bytes, options, |progress| {
        line.show(&progress.name, progress.sent, progress.total);
    })?;
    Ok(name)
}

#[derive(Default)]
struct ProgressLine {
    last_percent: Option<usize>,
}

impl ProgressLine {
    fn show(&mut self, name: &str, sent: usize, total: usize) {
        let percent = sent.saturating_mul(100).checked_div(total).unwrap_or(100);
        if self.last_percent != Some(percent) {
            eprint!("\rUploading {name}: {percent:>3}% ({sent}/{total})");
            self.last_percent = Some(percent);
        }
    }

    fn started(&self) -> bool {
        self.last_percent.is_some()
    }
}

fn auto_detect_port() -> Result<String> {
    let ports = serial::list_ports()?;
    auto_detect_port_from(&ports)
}

fn auto_detect_port_from(ports: &[serial::PortSummary]) -> Result<String> {
    if ports.is_empty() {
        bail!("no serial ports found; connect a UART adapter or pass --port");
    }

    let usb: Vec<_> = ports.iter().filter(|port| port.is_usb).collect();
    let candidates: Vec<_> = if usb.is_empty() {
        ports.iter().collect()
    } else {
        usb
    };

    if candidates.len() == 1 {
        eprintln!(
            "Auto-detected {} ({})",
            candidates[0].name, candidates[0].kind
        );
        return Ok(candidates[0].name.clone());
    }

    let choices = candidates
        .iter()
        .map(|port| format!("{} ({})", port.name, port.kind))
        .collect::<Vec<_>>()
        .join(", ");
    bail!("multiple candidate serial ports found; pass --port. Available: {choices}")
}

fn load_address(config: &Config) -> Result<u16> {
    u16::try_from(config.upload.load_address).map_err(|_| {
        anyhow!(
            "upload.load_address is ${:X}, which is outside the 6502's address space",
            config.upload.load_address
        )
    })
}

pub fn print_ports(show_all: bool) -> Result<()> {
    let ports = serial::list_ports()?;
    if ports.is_empty() {
        println!("No serial ports found.");
        return Ok(());
    }

    let visible: Vec<_> = ports
        .iter()
        .filter(|port| show_all || port.is_usb)
        .collect();
    if visible.is_empty() {
        println!(
            "No USB serial ports found ({} non-USB port(s) hidden; use --all to show them).",
            ports.len()
        );
        return Ok(());
    }

    for port in &visible {
        println!("{:<20} {}", port.name, port.kind);
    }
    if !show_all && visible.len() == 1 {
        println!(
            "\nAuto-selected when --port is omitted: {}",
            visible[0].name
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(name: &str, kind: &str, is_usb: bool) -> serial::PortSummary {
        serial::PortSummary {
            name: name.into(),
            kind: kind.into(),
            is_usb,
        }
    }

    #[test]
    fn auto_detection_ignores_linux_builtin_ports_when_one_usb_port_exists() {
        let ports = [
            port("/dev/ttyS0", "PCI", false),
            port("/dev/ttyS1", "PCI", false),
            port("/dev/ttyUSB0", "USB 0403:6001", true),
        ];

        assert_eq!(auto_detect_port_from(&ports).unwrap(), "/dev/ttyUSB0");
    }

    #[test]
    fn auto_detection_only_lists_usb_candidates_when_there_are_several() {
        let ports = [
            port("/dev/ttyS0", "PCI", false),
            port("/dev/ttyUSB0", "USB 0403:6001", true),
            port("/dev/ttyACM0", "USB 10c4:ea60", true),
        ];

        let error = auto_detect_port_from(&ports).unwrap_err().to_string();
        assert!(error.contains("/dev/ttyUSB0"));
        assert!(error.contains("/dev/ttyACM0"));
        assert!(!error.contains("/dev/ttyS0"));
    }
}
