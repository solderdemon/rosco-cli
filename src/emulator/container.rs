//! The emulator image, which has the firmware ROM sets in it.

use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};

use super::session::{EmulatorSession, Listeners, Process, Scratch};
use super::{EmulatorOptions, Layout, absolute, arguments, bridge_script, quiet};
use crate::docker;

/// Longer than on the host, because a container has to start first.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// `/work` is the image's working directory, `/opt/rosco/roms` its firmware.
const CONTAINER_PROGRAM: &str = "/work/program";
const CONTAINER_SD_CARD: &str = "/work/sd";
const CONTAINER_ROMS: &str = "/work/roms";
const CONTAINER_BRIDGE: &str = "/work/panel.lua";
const IMAGE_ROMS: &str = "/opt/rosco/roms";

const DOCKER_HOST_ALIAS: &str = "host.docker.internal";

/// Also how abandoned containers are recognised.
pub const CONTAINER_PREFIX: &str = "rosco-cli-";

pub(super) fn start(
    options: &EmulatorOptions,
    image: &str,
    platform: Option<&str>,
) -> Result<EmulatorSession> {
    docker::ensure_available()?;
    docker::ensure_image(image, platform)?;
    remove_abandoned_containers();

    // The container cannot reach our loopback, so listen on every interface.
    let listeners = Listeners::open(Ipv4Addr::UNSPECIFIED, options.bridge)?;
    let port = listeners.console.port;
    let container = format!("{CONTAINER_PREFIX}{}-{port}", std::process::id());

    let mut mounts = Mounts::default();
    let mut layout = container_layout(options, port, &mut mounts)?;
    let scratch = match &listeners.bridge {
        Some(bridge) => {
            let scratch = Scratch::create(port)?;
            let address = format!("{DOCKER_HOST_ALIAS}:{}", bridge.port);
            let script = bridge_script(scratch.path(), &address)?;
            mounts.add(&script, CONTAINER_BRIDGE, ReadOnly);
            layout.script = Some(CONTAINER_BRIDGE.into());
            Some(scratch)
        }
        None => None,
    };

    let mut command = Command::new("docker");
    command.args(["run", "--rm", "--name", &container]);
    if let Some(platform) = platform {
        command.args(["--platform", platform]);
    }
    command.args(["--add-host", &format!("{DOCKER_HOST_ALIAS}:host-gateway")]);
    command.args(["--env", "SDL_VIDEODRIVER=dummy"]);
    if let Some(port) = options.gdb_port {
        command.args(["--publish", &format!("127.0.0.1:{port}:{port}")]);
    }
    command.args(&mounts.0);
    // The image's entrypoint is the emulator.
    command.arg(image);
    command.args(arguments(options, &layout));
    quiet(&mut command, options);

    let child = command
        .spawn()
        .context("could not start docker to run the emulator image")?;
    let process = Process {
        child,
        container: Some(container),
        _scratch: scratch,
    };
    EmulatorSession::attach(process, listeners, CONNECT_TIMEOUT, options)
}

fn container_layout(options: &EmulatorOptions, port: u16, mounts: &mut Mounts) -> Result<Layout> {
    Ok(Layout {
        program_binary: options
            .program_binary
            .as_deref()
            .map(|binary| mounts.add_into(binary, CONTAINER_PROGRAM, ReadOnly))
            .transpose()?,
        sd_card: options
            .sd_card
            .as_deref()
            .map(|image| mounts.add_into(image, CONTAINER_SD_CARD, Writable))
            .transpose()?,
        // Our own firmware replaces the image's. A ROM directory only goes in
        // front of it, so a partial set still boots.
        rom_path: match (&options.firmware, options.rom_path.as_deref()) {
            (Some(firmware), _) => {
                mounts.add(
                    &firmware.image,
                    &format!("{CONTAINER_ROMS}/{}/{}", options.machine, firmware.rom_file),
                    ReadOnly,
                );
                Some(OsString::from(CONTAINER_ROMS))
            }
            (None, Some(roms)) => {
                mounts.add(roms, CONTAINER_ROMS, ReadOnly);
                Some(OsString::from(format!("{CONTAINER_ROMS};{IMAGE_ROMS}")))
            }
            (None, None) => None,
        },
        directories: OsString::from("/tmp"),
        console: format!("{DOCKER_HOST_ALIAS}:{port}"),
        debugger_host: "0.0.0.0",
        script: None,
    })
}

use Access::{ReadOnly, Writable};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    ReadOnly,
    Writable,
}

/// The `--volume` options.
#[derive(Default)]
struct Mounts(Vec<OsString>);

impl Mounts {
    fn add(&mut self, path: &Path, target: &str, access: Access) {
        self.0.push("--volume".into());
        self.0.push(OsString::from(format!(
            "{}:{target}{}",
            docker::volume_source(&absolute(path)),
            if access == ReadOnly { ":ro" } else { "" }
        )));
    }

    /// Keeps the file's name, because the emulator goes by its extension.
    fn add_into(&mut self, path: &Path, directory: &str, access: Access) -> Result<OsString> {
        let source = absolute(path);
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .with_context(|| {
                format!(
                    "{} has no name the container could be given it under",
                    path.display()
                )
            })?;
        let target = format!("{directory}/{name}");
        self.add(path, &target, access);
        Ok(target.into())
    }
}

/// Stops containers whose session was killed outright. Their name has the id of
/// the process that started them.
fn remove_abandoned_containers() {
    let listed = Command::new("docker")
        .args([
            "ps",
            "--filter",
            &format!("name={CONTAINER_PREFIX}"),
            "--format",
            "{{.Names}}",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(listed) = listed else { return };

    for name in String::from_utf8_lossy(&listed.stdout).lines() {
        let owner = name
            .strip_prefix(CONTAINER_PREFIX)
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok());
        if owner.is_some_and(|owner| !process_exists(owner)) {
            docker::remove_container(name);
        }
    }
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    // Signal 0 only checks.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// Leaving a container running is the safer mistake.
#[cfg(not(unix))]
fn process_exists(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulator::Firmware;
    use crate::emulator::tests::{options, value_after};

    #[test]
    fn a_container_is_given_the_binary_under_the_name_it_had() {
        let mut options = options("rosco_m68k_010");
        options.program_binary = Some("/home/me/hello/hello.bin".into());

        let mut mounts = Mounts::default();
        let layout = container_layout(&options, 5000, &mut mounts).unwrap();

        // The emulator decides what a file is by its extension, so the name
        // has to survive the crossing.
        assert_eq!(
            mounts.0,
            [
                "--volume",
                "/home/me/hello/hello.bin:/work/program/hello.bin:ro"
            ]
        );
        let arguments = arguments(&options, &layout);
        assert_eq!(
            value_after(&arguments, "-quik").as_deref(),
            Some("/work/program/hello.bin")
        );
        assert_eq!(
            value_after(&arguments, "-bitb").as_deref(),
            Some("socket.host.docker.internal:5000")
        );
    }

    #[test]
    fn an_sd_card_is_writable_and_the_roms_are_not() {
        let mut options = options("rosco_m68k_010");
        options.sd_card = Some("/home/me/sd.img".into());
        options.rom_path = Some("/home/me/roms".into());

        let mut mounts = Mounts::default();
        let layout = container_layout(&options, 5000, &mut mounts).unwrap();

        assert!(
            mounts
                .0
                .contains(&OsString::from("/home/me/sd.img:/work/sd/sd.img")),
            "{:?}",
            mounts.0
        );
        assert!(
            mounts
                .0
                .contains(&OsString::from("/home/me/roms:/work/roms:ro")),
            "{:?}",
            mounts.0
        );
        // The image's own firmware stays behind what was handed in, so a
        // directory holding one ROM set still boots the others.
        let arguments = arguments(&options, &layout);
        assert_eq!(
            value_after(&arguments, "-rompath").as_deref(),
            Some("/work/roms;/opt/rosco/roms")
        );
    }

    #[test]
    fn a_firmware_reaches_the_container_where_the_emulator_looks_for_it() {
        let mut options = options("rosco_m68k_010");
        options.firmware = Some(Firmware {
            image: "/home/me/hello/hello.rom".into(),
            rom_file: "rosco_m68k.rom".into(),
        });

        let mut mounts = Mounts::default();
        let layout = container_layout(&options, 5000, &mut mounts).unwrap();

        // Docker makes the set directory around the one file it is given.
        assert_eq!(
            mounts.0,
            [
                "--volume",
                "/home/me/hello/hello.rom:/work/roms/rosco_m68k_010/rosco_m68k.rom:ro"
            ]
        );
        let arguments = arguments(&options, &layout);
        assert_eq!(
            value_after(&arguments, "-rompath").as_deref(),
            Some("/work/roms")
        );
    }
}
