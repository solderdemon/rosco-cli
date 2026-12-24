//! `rosco doctor`: what is set up on this computer, and what is not.

use std::path::Path;
use std::process::Command;

use anyhow::Result;

use super::Project;
use crate::config::{self, Config};
use crate::docker;
use crate::emulator::{self, Runner};
use crate::install;
use crate::process;
use crate::serial;
use crate::toolchain::{self, Needs};

pub fn report(project: &Project) -> Result<()> {
    let config = &project.config;
    println!(
        "[ -- ] project: {}, built with the {} toolchain",
        config.project.board, config.build.toolchain
    );

    check_docker(config);
    check_tools(Needs::of_project(&project.root, config));
    check_emulator(config);
    check_settings();
    check_uart();
    Ok(())
}

fn check_docker(config: &Config) {
    match docker::ensure_available() {
        Ok(()) => {
            print_check("Docker", "docker", true);
            check_image(
                "toolchain image",
                &config.build.docker.image,
                "the image is pulled on the first build",
            );
        }
        Err(error) => println!("[WARN] Docker: {error:#}"),
    }
}

/// Only looks: the command that needs an image is what pulls it.
fn check_image(label: &str, image: &str, otherwise: &str) {
    let pulled = docker::image_available(image);
    print_check(label, image, pulled);
    if !pulled {
        println!("[ -- ] {otherwise}");
    }
}

fn check_tools(needs: Needs) {
    let mut absent = false;
    for tool in toolchain::required(needs) {
        let available = toolchain::available(tool.command);
        absent |= !available;
        print_check(tool.purpose, tool.command, available);
    }
    if absent {
        for (index, hint) in toolchain::install_hints(needs).iter().enumerate() {
            let lead = if index == 0 {
                "a build on this computer needs"
            } else {
                "or"
            };
            println!("[ -- ] {lead}: {hint}");
        }
    }
}

fn check_emulator(config: &Config) {
    match emulator::resolve_runner(config, None) {
        Ok(Runner::Program(program)) => {
            let found = install::locate(&program).is_some_and(|program| runs(&program));
            print_check("emulator", &program.display().to_string(), found);
            if !found {
                println!("[ -- ] a run that needs the emulator offers to get one");
            }
        }
        Ok(Runner::Image { name, .. }) => check_image(
            "emulator image",
            &name,
            "the image is pulled on the first emulator run",
        ),
        Err(error) => println!("[WARN] emulator: {error:#}"),
    }
}

fn check_settings() {
    match config::global_config_path() {
        Ok(path) if path.is_file() => {
            print_check("user settings", &path.display().to_string(), true)
        }
        Ok(path) => println!("[ -- ] user settings: {} (not created yet)", path.display()),
        Err(error) => println!("[WARN] user settings: {error:#}"),
    }
}

fn check_uart() {
    match serial::list_ports() {
        Ok(ports) if ports.is_empty() => println!("[WARN] UART: no serial ports found"),
        Ok(ports) => {
            let usb_count = ports.iter().filter(|port| port.is_usb).count();
            if usb_count == 0 {
                println!(
                    "[WARN] UART: no USB serial ports found ({} non-USB port(s) ignored)",
                    ports.len()
                );
            } else {
                println!("[ OK ] UART: {usb_count} USB serial port(s) found");
            }
        }
        Err(error) => println!("[WARN] UART: {error:#}"),
    }
}

fn runs(program: &Path) -> bool {
    process::succeeds(Command::new(program).arg("-help"))
}

fn print_check(label: &str, program: &str, available: bool) {
    let status = if available { " OK " } else { "WARN" };
    println!("[{status}] {label}: {program}");
}
