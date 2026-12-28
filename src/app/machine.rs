//! Runs in the emulator.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::{Project, watch};
use crate::cli::{DebugArgs, EmulatorArgs, WatchArgs};
use crate::config::{Card, Config, ProjectKind, Target};
use crate::console::{self, ConsoleKind};
use crate::debug::Debugger;
use crate::emulator::{self, EmulatorOptions, EmulatorSession, Firmware};
use crate::install;
use crate::panel::{About, Panel};

/// The flags decide, then `defaults.target`.
pub fn is_wanted(config: &Config, args: &EmulatorArgs) -> Result<bool> {
    let emulator = if args.hardware {
        false
    } else if args.emulator || args.ui {
        true
    } else {
        config.defaults.target == Target::Emulator
    };

    if !emulator && config.project.kind == ProjectKind::Firmware {
        bail!(
            "this project builds firmware, which a board reads from its ROM rather than \
             over the UART.\n  Run it here with `rosco run --emulator`, or burn the image \
             to an EEPROM and put it in the socket."
        );
    }

    if !emulator {
        for (flag, given) in [
            ("--machine", args.machine.is_some()),
            ("--rom-path", args.rom_path.is_some()),
            ("--sd-card", args.sd_card.is_some()),
            ("--card", !args.cards.is_empty()),
        ] {
            if given {
                bail!(
                    "{flag} only applies to the emulator; pass --emulator or run \
                     `rosco config set defaults.target emulator`"
                );
            }
        }
    }
    Ok(emulator)
}

pub fn runner(project: &Project, args: &EmulatorArgs) -> Result<emulator::Runner> {
    install::ready(
        &project.config,
        Some(&project.root),
        args.emulator_path.as_deref(),
    )
}

/// In a firmware project `artifact` is the machine's ROM rather than a program
/// loaded into it.
pub fn options(
    config: &Config,
    args: &EmulatorArgs,
    artifact: Option<&Path>,
    runner: emulator::Runner,
) -> Result<EmulatorOptions> {
    let artifact = artifact.map(Path::to_path_buf);
    let (program_binary, firmware) = match config.project.kind {
        ProjectKind::Program => (artifact, None),
        ProjectKind::Firmware => {
            let rom_file = config.project.board.rom_file().to_string();
            (None, artifact.map(|image| Firmware { image, rom_file }))
        }
    };
    Ok(EmulatorOptions {
        runner,
        machine: args
            .machine
            .clone()
            .unwrap_or_else(|| config.emulator.machine.clone()),
        program_binary,
        firmware,
        rom_path: args
            .rom_path
            .clone()
            .or_else(|| config.emulator.rom_path.clone()),
        sd_card: args
            .sd_card
            .clone()
            .or_else(|| config.emulator.sd_card.clone()),
        cards: cards(config, args)?,
        bridge: args.ui,
        gdb_port: None,
        extra_args: config.emulator.args.clone(),
    })
}

/// Not counting the slot the host board is in.
const CARD_SLOTS: usize = 4;

/// What `--ui` plugs in when nothing says which cards to use.
const PANEL_CARDS: &[Card] = &[Card::Gpio, Card::Video, Card::Ym2149];

fn cards(config: &Config, args: &EmulatorArgs) -> Result<Vec<Card>> {
    let mut cards = if args.cards.is_empty() {
        config.emulator.cards.clone()
    } else {
        args.cards.clone()
    };
    // The PS/2 adapter is not on the bus but on the GPIO card.
    let ps2 = cards.contains(&Card::Ps2);
    cards.retain(|card| *card != Card::Ps2);
    if cards.is_empty() && args.ui {
        cards = PANEL_CARDS.to_vec();
    }
    if ps2 && !cards.contains(&Card::Gpio) {
        cards.push(Card::Gpio);
    }
    if cards.len() > CARD_SLOTS {
        bail!(
            "{} expansion cards were asked for, but the busboard has room for {CARD_SLOTS}",
            cards.len()
        );
    }
    if ps2 {
        cards.push(Card::Ps2);
    }
    Ok(cards)
}

fn panel(
    project: &Project,
    args: &EmulatorArgs,
    options: &EmulatorOptions,
) -> Result<Option<Panel>> {
    if !args.ui {
        return Ok(None);
    }
    let cards: Vec<String> = options.cards.iter().map(Card::to_string).collect();
    if args.cards.is_empty() && project.config.emulator.cards.is_empty() {
        eprintln!(
            "Plugged in {}; set emulator.cards or pass --card for others",
            cards.join(", ")
        );
    }
    let panel = Panel::serve(
        &About {
            project: project.name(),
            machine: options.machine.clone(),
            cards,
        },
        args.ui_port,
    )?;
    eprintln!("Panel: {}", panel.url());
    if !args.no_open {
        panel.open_in_browser();
    }
    Ok(Some(panel))
}

pub fn launch(
    project: &Project,
    args: &EmulatorArgs,
    options: &EmulatorOptions,
    watching: &WatchArgs,
) -> Result<()> {
    let panel = panel(project, args, options)?;
    if let Some(firmware) = &options.firmware {
        eprintln!(
            "Starting {} on {}",
            options.machine,
            firmware.image.display()
        );
    } else if let Some(binary) = &options.program_binary {
        eprintln!("Loading {} into {}", binary.display(), options.machine);
    } else {
        eprintln!("Starting {}", options.machine);
    }

    let mut session = start(options)?;
    let stream = session.console()?;
    // Time reads out so Ctrl-] is noticed promptly.
    stream
        .set_read_timeout(Some(Duration::from_millis(50)))
        .context("could not set a read timeout on the emulator console")?;
    let writer = session.console()?;

    let reader: Box<dyn std::io::Read + Send> = match (&panel, session.take_bridge()) {
        (Some(panel), Some(bridge)) => {
            panel.attach(session.console()?, bridge)?;
            Box::new(panel.tee(stream))
        }
        _ => Box::new(stream),
    };

    console::console(
        reader,
        Box::new(writer),
        ConsoleKind::Emulator,
        &watch(watching),
    )
}

/// Under a debugger. With `--server`, the debugger is somebody else's.
pub fn launch_debugger(
    project: &Project,
    args: &DebugArgs,
    options: &EmulatorOptions,
    debugger: &Debugger,
) -> Result<()> {
    let panel = panel(project, &args.emulator, options)?;
    let mut session = start(options)?;
    let stream = session.console()?;
    let reader: Box<dyn std::io::Read + Send> = match &panel {
        Some(panel) => {
            let console = session.console()?;
            let connect = panel.connector();
            session.when_bridged(move |bridge| {
                let _ = connect.attach(console, bridge);
            });
            Box::new(panel.tee(session.console()?))
        }
        None => Box::new(session.console()?),
    };

    const TOO_OLD: &str =
        "the emulator stopped; `rosco debug` needs a rosco-emulator newer than 1.3.0";
    // One that does not know the machine's CPU stops right after it has opened
    // the port.
    std::thread::sleep(Duration::from_millis(500));
    if session.failed() {
        bail!(TOO_OLD);
    }

    if args.server {
        eprintln!("{}", debugger.instructions());
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .context("could not set a read timeout on the emulator console")?;
        console::console(
            reader,
            Box::new(stream),
            ConsoleKind::Emulator,
            &Default::default(),
        )?;
    } else {
        console::print_in_background(reader);
        let result = debugger.run(session.container(), &args.gdb_args);
        if session.failed() {
            bail!(TOO_OLD);
        }
        result?;
    }
    Ok(())
}

fn start(options: &EmulatorOptions) -> Result<EmulatorSession> {
    emulator::start(options).map_err(|error| {
        if options.cards.is_empty() {
            error
        } else {
            error.context(if options.cards.contains(&Card::Ps2) {
                "the ps2 card needs a rosco-emulator newer than 1.2.0"
            } else {
                "expansion cards need rosco-emulator 1.2.0 or newer"
            })
        }
    })
}

/// For the commands that do not build one themselves.
pub fn built_firmware(project: &Project) -> Result<Option<PathBuf>> {
    if project.config.project.kind != ProjectKind::Firmware {
        return Ok(None);
    }

    let image = project.config.artifact_path(&project.root)?;
    if !image.is_file() {
        bail!(
            "no firmware image at {}; `rosco build` makes one",
            image.display()
        );
    }
    Ok(Some(image))
}

/// For `run`, which knows what it built. `upload` takes any file and trusts the
/// caller.
pub fn require_family(machine: &str, expected: emulator::Family) -> Result<()> {
    match emulator::family(machine) {
        Some(family) if family == expected => Ok(()),
        Some(family) => bail!(
            "this project builds {expected} code, but {machine} is a {family} machine; \
             set emulator.machine in rosco.toml or pass --machine"
        ),
        None => bail!("unknown machine {machine}; expected a rosco_m68k or rosco_6502 machine"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Board;

    #[test]
    fn a_68k_project_refuses_to_run_on_the_6502_machine() {
        let error = require_family("rosco_6502", emulator::Family::M68k)
            .unwrap_err()
            .to_string();
        assert!(error.contains("builds 68k code"), "{error}");
        assert!(error.contains("rosco_6502"), "{error}");
    }

    #[test]
    fn every_68k_variant_is_accepted_because_they_run_the_same_binary() {
        for machine in [
            "rosco_m68k_000",
            "rosco_m68k_010",
            "rosco_m68k_020",
            "rosco_m68k_030",
        ] {
            require_family(machine, emulator::Family::M68k).unwrap();
        }
    }

    #[test]
    fn an_unrecognised_machine_is_rejected() {
        let error = require_family("commodore64", emulator::Family::M68k)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown machine"), "{error}");
    }

    #[test]
    fn a_6502_project_refuses_to_run_on_an_m68k_machine() {
        let error = require_family("rosco_m68k_010", emulator::board_family(Board::Rosco6502))
            .unwrap_err()
            .to_string();
        assert!(error.contains("builds 6502 code"), "{error}");
    }

    #[test]
    fn the_saved_target_decides_when_no_flag_is_passed() {
        let mut config = Config::default();
        let args = EmulatorArgs::default();
        assert!(!is_wanted(&config, &args).unwrap());

        config.defaults.target = Target::Emulator;
        assert!(is_wanted(&config, &args).unwrap());
    }

    #[test]
    fn hardware_beats_a_saved_emulator_default() {
        let mut config = Config::default();
        config.defaults.target = Target::Emulator;
        let args = EmulatorArgs {
            hardware: true,
            ..EmulatorArgs::default()
        };

        assert!(!is_wanted(&config, &args).unwrap());
    }

    #[test]
    fn emulator_only_flags_are_refused_when_targeting_hardware() {
        let args = EmulatorArgs {
            machine: Some("rosco_6502".into()),
            ..EmulatorArgs::default()
        };

        let error = is_wanted(&Config::default(), &args)
            .unwrap_err()
            .to_string();
        assert!(error.contains("--machine"), "{error}");
    }

    #[test]
    fn a_firmware_project_cannot_be_sent_to_a_board() {
        let mut config = Config::default();
        config.project.kind = ProjectKind::Firmware;

        let error = is_wanted(&config, &EmulatorArgs::default())
            .unwrap_err()
            .to_string();

        assert!(error.contains("reads from its ROM"), "{error}");
        assert!(error.contains("--emulator"), "{error}");
    }

    #[test]
    fn a_firmware_project_is_the_machine_rather_than_something_loaded_into_it() {
        let mut config = Config::default();
        config.project.board = Board::Rosco6502;
        config.project.kind = ProjectKind::Firmware;

        let options = options(
            &config,
            &EmulatorArgs::default(),
            Some(Path::new("/work/hello/hello.rom")),
            emulator::Runner::Program("rosco-emulator".into()),
        )
        .unwrap();

        assert!(options.program_binary.is_none());
        let firmware = options.firmware.expect("the image runs as the firmware");
        assert_eq!(firmware.image, Path::new("/work/hello/hello.rom"));
        assert_eq!(firmware.rom_file, "rosco_6502.rom");
    }

    #[test]
    fn the_ps2_adapter_brings_its_gpio_card_and_takes_no_slot() {
        let plugged = |ui: bool, wanted: &[Card]| {
            let args = EmulatorArgs {
                ui,
                cards: wanted.to_vec(),
                ..EmulatorArgs::default()
            };
            cards(&Config::default(), &args)
        };

        assert_eq!(plugged(false, &[]).unwrap(), []);
        assert_eq!(plugged(true, &[]).unwrap(), PANEL_CARDS);
        assert_eq!(
            plugged(false, &[Card::Ps2]).unwrap(),
            [Card::Gpio, Card::Ps2]
        );
        assert_eq!(
            plugged(true, &[Card::Ps2]).unwrap(),
            [Card::Gpio, Card::Video, Card::Ym2149, Card::Ps2]
        );
        let full = [Card::Ps2, Card::Ram, Card::Gpio, Card::Video, Card::Ym2149];
        assert_eq!(plugged(false, &full).unwrap().len(), 5);
        // No slot is left for the GPIO card that the adapter needs
        let video = [Card::Ps2, Card::Ram, Card::Video, Card::Ym2149, Card::Ram];
        assert!(plugged(false, &video).is_err());
    }
}
