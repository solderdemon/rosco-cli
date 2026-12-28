//! Runs programs in the rosco emulator, whose console MAME puts on a TCP
//! socket.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::{Board, Card, Config};

mod container;
mod host;
mod resolve;
mod session;

pub(crate) use container::CONTAINER_PREFIX;
pub(crate) use resolve::same_file;
pub use resolve::{DEFAULT_PROGRAM, PROGRAM_ENV, resolve_program, resolve_runner};
pub use session::EmulatorSession;

#[derive(Clone, Debug)]
pub struct EmulatorOptions {
    pub runner: Runner,
    /// For example `rosco_m68k_010`.
    pub machine: String,
    pub program_binary: Option<PathBuf>,
    /// Replaces the firmware that the emulator ships.
    pub firmware: Option<Firmware>,
    pub rom_path: Option<PathBuf>,
    pub sd_card: Option<PathBuf>,
    /// In slot order.
    pub cards: Vec<Card>,
    /// Whether the emulator reports what the cards do, for the panel.
    pub bridge: bool,
    /// Waits, stopped, for a debugger on this port of this computer.
    pub gdb_port: Option<u16>,
    pub extra_args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firmware {
    pub image: PathBuf,
    /// The name the emulator looks for, for example `rosco_6502.rom`.
    pub rom_file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Runner {
    Program(PathBuf),
    Image {
        name: String,
        platform: Option<String>,
    },
}

impl Runner {
    pub fn image(config: &Config) -> Self {
        Self::Image {
            name: config.emulator.docker.image.clone(),
            platform: config.emulator.docker.platform.clone(),
        }
    }
}

impl std::fmt::Display for Runner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Program(path) => write!(f, "{}", path.display()),
            Self::Image { name, .. } => write!(f, "{name} (docker)"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    M68k,
    Mos6502,
}

impl std::fmt::Display for Family {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::M68k => "68k",
            Self::Mos6502 => "6502",
        })
    }
}

/// The emulator names its machines after the boards.
pub fn family(machine: &str) -> Option<Family> {
    if machine.starts_with("rosco_m68k") {
        Some(Family::M68k)
    } else if machine.starts_with("rosco_6502") {
        Some(Family::Mos6502)
    } else {
        None
    }
}

pub fn board_family(board: Board) -> Family {
    match board {
        Board::RoscoM68k => Family::M68k,
        Board::Rosco6502 => Family::Mos6502,
    }
}

pub fn start(options: &EmulatorOptions) -> Result<EmulatorSession> {
    match &options.runner {
        Runner::Program(program) => host::start(options, program),
        Runner::Image { name, platform } => container::start(options, name, platform.as_deref()),
    }
}

fn arguments(options: &EmulatorOptions, layout: &Layout) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = vec![
        options.machine.clone().into(),
        "-skip_gameinfo".into(),
        "-video".into(),
        "none".into(),
        "-sound".into(),
        "none".into(),
    ];
    for option in [
        "-cfg_directory",
        "-nvram_directory",
        "-snapshot_directory",
        "-diff_directory",
        "-input_directory",
        "-state_directory",
        "-comment_directory",
    ] {
        arguments.push(option.into());
        arguments.push(layout.directories.clone());
    }
    arguments.extend([
        "-terminal".into(),
        "null_modem".into(),
        "-bitb".into(),
        OsString::from(format!("socket.{}", layout.console)),
    ]);
    for (option, value) in [
        ("-rompath", &layout.rom_path),
        ("-quik", &layout.program_binary),
        ("-hard1", &layout.sd_card),
    ] {
        if let Some(value) = value {
            arguments.push(option.into());
            arguments.push(value.clone());
        }
    }
    if let Some(script) = &layout.script {
        arguments.extend([
            "-autoboot_delay".into(),
            "0".into(),
            "-autoboot_script".into(),
            script.clone(),
        ]);
    }
    // The host board itself is in the first slot.
    let on_the_bus = options.cards.iter().filter(|card| **card != Card::Ps2);
    for (slot, card) in (2..).zip(on_the_bus) {
        arguments.push(format!("-bus{slot}").into());
        arguments.push(card.to_string().into());
        if *card == Card::Gpio && options.cards.contains(&Card::Ps2) {
            // Header J2, where the adapter's own examples expect it.
            arguments.push(format!("-bus{slot}:gpio:j2").into());
            arguments.push(Card::Ps2.to_string().into());
        }
    }
    if let Some(port) = options.gdb_port {
        arguments.extend([
            "-debug".into(),
            "-debugger".into(),
            "gdbstub".into(),
            "-debugger_host".into(),
            layout.debugger_host.into(),
            "-debugger_port".into(),
            port.to_string().into(),
        ]);
    }
    arguments.extend(options.extra_args.iter().map(OsString::from));
    arguments
}

#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;

/// Where things are as the emulator sees them: on this computer, or inside the
/// container.
struct Layout {
    program_binary: Option<OsString>,
    sd_card: Option<OsString>,
    rom_path: Option<OsString>,
    directories: OsString,
    console: String,
    /// The address the debugger's port is opened on.
    debugger_host: &'static str,
    /// Connects the cards to the panel.
    script: Option<OsString>,
}

fn bridge_script(scratch: &Path, address: &str) -> Result<PathBuf> {
    let path = scratch.join("panel.lua");
    let script = include_str!("../panel/bridge.lua").replace("@ADDRESS@", address);
    std::fs::write(&path, script).with_context(|| format!("could not write {}", path.display()))?;
    Ok(path)
}

fn quiet(command: &mut Command, options: &EmulatorOptions) {
    command.stdin(Stdio::null());
    command.stdout(Stdio::null());
    command.stderr(Stdio::piped());
    if options.gdb_port.is_some() {
        // It says there when the debugger can connect.
        command.stdout(Stdio::piped());
        // Ctrl-C is for GDB, which stops the program and not the emulator.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(command, CREATE_NEW_PROCESS_GROUP);
    }
}

/// Collects what the machine prints in `seconds`, for scripted checks.
pub fn capture(options: &EmulatorOptions, seconds: u32) -> Result<String> {
    let mut options = options.clone();
    options.extra_args.extend([
        "-seconds_to_run".into(),
        seconds.to_string(),
        "-nothrottle".into(),
    ]);

    let session = start(&options)?;
    let mut console = session.console()?;
    console
        .set_read_timeout(Some(Duration::from_secs(seconds as u64 + 30)))
        .context("could not set a read timeout on the emulator console")?;

    let mut output = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        match console.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => output.extend_from_slice(&buffer[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(error) => return Err(error).context("emulator console read failed"),
        }
    }

    Ok(String::from_utf8_lossy(&output).into_owned())
}

fn absolute(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn options(machine: &str) -> EmulatorOptions {
        EmulatorOptions {
            runner: Runner::Image {
                name: "solderdemon/rosco-emulator:latest".into(),
                platform: None,
            },
            machine: machine.into(),
            program_binary: None,
            firmware: None,
            rom_path: None,
            sd_card: None,
            cards: Vec::new(),
            bridge: false,
            gdb_port: None,
            extra_args: Vec::new(),
        }
    }

    pub(super) fn value_after(arguments: &[OsString], option: &str) -> Option<String> {
        arguments
            .windows(2)
            .find(|pair| pair[0] == option)
            .map(|pair| pair[1].to_string_lossy().into_owned())
    }

    #[test]
    fn cards_go_into_the_slots_after_the_host_board() {
        let mut options = options("rosco_m68k_010");
        options.cards = vec![Card::Ps2, Card::Video, Card::Gpio];
        let arguments = arguments(
            &options,
            &Layout {
                program_binary: None,
                sd_card: None,
                rom_path: None,
                directories: "/tmp".into(),
                console: "127.0.0.1:4321".into(),
                debugger_host: "127.0.0.1",
                script: Some("/tmp/panel.lua".into()),
            },
        );
        assert_eq!(value_after(&arguments, "-bus2").as_deref(), Some("video"));
        assert_eq!(value_after(&arguments, "-bus3").as_deref(), Some("gpio"));
        assert_eq!(
            value_after(&arguments, "-bus3:gpio:j2").as_deref(),
            Some("ps2")
        );
        assert_eq!(value_after(&arguments, "-bus4"), None);
        assert_eq!(
            value_after(&arguments, "-autoboot_script").as_deref(),
            Some("/tmp/panel.lua")
        );
    }

    #[test]
    fn the_console_is_where_the_emulator_is_told_to_dial() {
        let arguments = arguments(
            &options("rosco_6502"),
            &Layout {
                program_binary: None,
                sd_card: None,
                rom_path: None,
                directories: "/tmp".into(),
                console: "127.0.0.1:4321".into(),
                debugger_host: "127.0.0.1",
                script: None,
            },
        );

        assert_eq!(arguments[0], "rosco_6502");
        assert_eq!(
            value_after(&arguments, "-bitb").as_deref(),
            Some("socket.127.0.0.1:4321")
        );
        // Nothing was handed to it, so it is not told to load anything.
        assert!(value_after(&arguments, "-quik").is_none());
        assert!(value_after(&arguments, "-rompath").is_none());
    }

    #[test]
    fn machine_names_map_to_cpu_families() {
        assert_eq!(family("rosco_m68k_000"), Some(Family::M68k));
        assert_eq!(family("rosco_m68k_030"), Some(Family::M68k));
        assert_eq!(family("rosco_6502"), Some(Family::Mos6502));
        assert_eq!(family("something_else"), None);
    }
}
