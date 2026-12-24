//! A build of the emulator on this computer.

use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::session::{EmulatorSession, Listeners, Process, Scratch};
use super::{EmulatorOptions, Firmware, Layout, absolute, arguments, bridge_script, quiet};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) fn start(options: &EmulatorOptions, program: &Path) -> Result<EmulatorSession> {
    let listeners = Listeners::open(Ipv4Addr::LOCALHOST, options.bridge)?;

    // MAME writes cfg, nvram and more to the working directory, which is the
    // user's project.
    let scratch = Scratch::create(listeners.console.port)?;

    // MAME looks for ROMs relative to the working directory as well.
    let rom_path = match &options.firmware {
        Some(firmware) => Some(rom_set(scratch.path(), &options.machine, firmware)?),
        None => options
            .rom_path
            .clone()
            .or_else(|| default_rom_path(program)),
    };
    let script = match &listeners.bridge {
        Some(bridge) => Some(bridge_script(
            scratch.path(),
            &format!("127.0.0.1:{}", bridge.port),
        )?),
        None => None,
    };

    let layout = Layout {
        program_binary: options.program_binary.as_deref().map(absolute_arg),
        sd_card: options.sd_card.as_deref().map(absolute_arg),
        rom_path: rom_path.as_deref().map(absolute_arg),
        directories: scratch.path().into(),
        console: format!("127.0.0.1:{}", listeners.console.port),
        script: script.map(PathBuf::into_os_string),
    };

    let mut command = Command::new(program);
    // Even with `-video none` MAME opens an empty window, unless SDL uses its
    // dummy driver.
    command.env("SDL_VIDEODRIVER", "dummy");
    command.args(arguments(options, &layout));
    quiet(&mut command);

    let child = command.spawn().with_context(|| {
        format!(
            "could not start the emulator {}; check that it is there and can run, or take \
             one from the image with `rosco config set emulator.source docker`",
            program.display(),
        )
    })?;
    let process = Process {
        child,
        container: None,
        _scratch: Some(scratch),
    };
    EmulatorSession::attach(
        process,
        &listeners,
        CONNECT_TIMEOUT,
        options.firmware.is_some(),
    )
}

/// A directory named after the machine, with the firmware in it.
fn rom_set(scratch: &Path, machine: &str, firmware: &Firmware) -> Result<PathBuf> {
    if !firmware.image.is_file() {
        bail!(
            "firmware image does not exist: {}",
            firmware.image.display()
        );
    }

    let roms = scratch.join("roms");
    let set = roms.join(machine);
    std::fs::create_dir_all(&set).with_context(|| format!("could not create {}", set.display()))?;
    let target = set.join(&firmware.rom_file);
    std::fs::copy(&firmware.image, &target).with_context(|| {
        format!(
            "could not copy {} to {}",
            firmware.image.display(),
            target.display()
        )
    })?;
    Ok(roms)
}

/// The emulator keeps its firmware next to the binary.
fn default_rom_path(program: &Path) -> Option<PathBuf> {
    let roms = program.canonicalize().ok()?.parent()?.join("roms");
    roms.is_dir().then_some(roms)
}

fn absolute_arg(path: &Path) -> OsString {
    absolute(path).into_os_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_firmware_is_laid_out_as_the_rom_set_the_emulator_expects() {
        let scratch = tempfile::tempdir().unwrap();
        let image = scratch.path().join("hello.rom");
        std::fs::write(&image, b"\x00\x10\x00\x00").unwrap();

        let roms = rom_set(
            scratch.path(),
            "rosco_6502",
            &Firmware {
                image,
                rom_file: "rosco_6502.rom".into(),
            },
        )
        .unwrap();

        assert_eq!(roms, scratch.path().join("roms"));
        assert!(roms.join("rosco_6502").join("rosco_6502.rom").is_file());
    }

    #[test]
    fn an_image_that_was_never_built_says_so_rather_than_booting_the_stock_firmware() {
        let scratch = tempfile::tempdir().unwrap();
        let error = rom_set(
            scratch.path(),
            "rosco_6502",
            &Firmware {
                image: "/nowhere/hello.rom".into(),
                rom_file: "rosco_6502.rom".into(),
            },
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("does not exist"), "{error}");
    }

    #[test]
    fn rom_path_is_taken_from_beside_the_emulator_binary() {
        let dir = std::env::temp_dir().join(format!("rosco-emu-test-{}", std::process::id()));
        let bin = dir.join("rosco");
        std::fs::create_dir_all(dir.join("roms")).unwrap();
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();

        assert_eq!(
            default_rom_path(&bin),
            Some(dir.canonicalize().unwrap().join("roms"))
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rom_path_is_absent_when_there_is_no_roms_directory() {
        assert_eq!(default_rom_path(Path::new("/nonexistent/rosco")), None);
    }
}
