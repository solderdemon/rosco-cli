//! The commands, in terms of the modules that do the work.

mod board;
mod create;
mod doctor;
mod machine;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::build;
use crate::cli::{
    BuildArgs, Cli, DebugArgs, MonitorArgs, RoscoCommand, RunArgs, ToolchainArgs, UploadArgs,
    WatchArgs,
};
use crate::config::{Config, resolve_from};
use crate::console::Watch;
use crate::debug::Debugger;
use crate::emulator;
use crate::settings;
use crate::update;

pub fn run(cli: Cli) -> Result<()> {
    let Cli { project, command } = cli;

    match command {
        // These work without a project on disk.
        RoscoCommand::Update => update::run(),
        RoscoCommand::Init(args) => create::init(&args, &project),
        RoscoCommand::Config(args) => {
            let root = absolute_project_root(&project).ok();
            settings::run(root.as_deref(), args.command)
        }

        RoscoCommand::Build(args) => build(Project::open(&project)?, &args),
        RoscoCommand::Upload(args) => upload(&Project::open(&project)?, &args),
        RoscoCommand::Monitor(args) => monitor(&Project::open(&project)?, &args),
        RoscoCommand::Run(args) => build_and_run(Project::open(&project)?, &args),
        RoscoCommand::Debug(args) => debug(Project::open(&project)?, &args),
        RoscoCommand::Doctor => doctor::report(&Project::open(&project)?),
        RoscoCommand::Ports(args) => {
            // Only so that a broken rosco.toml is reported here too.
            Project::open(&project)?;
            board::print_ports(args.all)
        }
    }
}

struct Project {
    root: PathBuf,
    config: Config,
}

impl Project {
    fn open(path: &Path) -> Result<Self> {
        let root = absolute_project_root(path)?;
        if !root.is_dir() {
            bail!("project directory does not exist: {}", root.display());
        }
        let config = Config::load(&root)?;
        Ok(Self { root, config })
    }

    fn name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

fn build(mut project: Project, args: &BuildArgs) -> Result<()> {
    choose_toolchain(&mut project.config, args.toolchain);
    let output = build::build(&project.root, &project.config, args.clean)?;
    eprintln!("Built {}", output.artifact.display());
    Ok(())
}

fn upload(project: &Project, args: &UploadArgs) -> Result<()> {
    let config = &project.config;
    let file = match &args.file {
        Some(path) => resolve_from(&project.root, path),
        None => config.artifact_path(&project.root)?,
    };
    if !file.is_file() {
        bail!("binary does not exist: {}", file.display());
    }

    if machine::is_wanted(config, &args.emulator)? {
        // Nothing persists between emulator runs, so uploading means running.
        let runner = machine::runner(project, &args.emulator)?;
        let options = machine::options(config, &args.emulator, Some(&file), runner)?;
        return machine::launch(project, &args.emulator, &options, &args.watch);
    }

    if args.watch.is_set() {
        bail!(
            "--expect, --fail-on and --timeout watch the console, which `upload` \
             only opens in the emulator; use `rosco run` to upload to a board \
             and watch it"
        );
    }
    let mut port = board::open(config, &args.serial)?;
    board::upload(&mut *port, &file, config)
}

fn monitor(project: &Project, args: &MonitorArgs) -> Result<()> {
    let config = &project.config;
    if machine::is_wanted(config, &args.emulator)? {
        // A firmware project is the machine, so there is something to boot.
        let firmware = machine::built_firmware(project)?;
        let runner = machine::runner(project, &args.emulator)?;
        let options = machine::options(config, &args.emulator, firmware.as_deref(), runner)?;
        return machine::launch(project, &args.emulator, &options, &args.watch);
    }

    let port = board::open(config, &args.serial)?;
    board::monitor(port, &watch(&args.watch))
}

fn build_and_run(mut project: Project, args: &RunArgs) -> Result<()> {
    choose_toolchain(&mut project.config, args.toolchain);
    let config = &project.config;

    // Before the build, so a bad flag or a missing emulator shows up at once.
    let runner = machine::is_wanted(config, &args.emulator)?
        .then(|| machine::runner(&project, &args.emulator))
        .transpose()?;
    let artifact = build::build(&project.root, config, args.clean)?.artifact;

    if let Some(runner) = runner {
        let options = machine::options(config, &args.emulator, Some(&artifact), runner)?;
        machine::require_family(
            &options.machine,
            emulator::board_family(config.project.board),
        )?;
        return machine::launch(&project, &args.emulator, &options, &args.watch);
    }

    // The port stays open, so none of the program's first output is lost.
    let mut port = board::open(config, &args.serial)?;
    board::upload(&mut *port, &artifact, config)?;
    board::monitor(port, &watch(&args.watch))
}

fn debug(mut project: Project, args: &DebugArgs) -> Result<()> {
    choose_toolchain(&mut project.config, args.toolchain);
    let config = &project.config;
    Debugger::check(config)?;
    if args.emulator.hardware {
        bail!("`rosco debug` works in the emulator only");
    }
    let mut debugger = Debugger::find(&project.root, config, args.server)?;
    let runner = machine::runner(&project, &args.emulator)?;

    let artifact = build::build_for_debugging(&project.root, config, args.clean)?.artifact;
    debugger.load(&artifact, args.gdb_port)?;

    let mut options = machine::options(config, &args.emulator, Some(&artifact), runner)?;
    machine::require_family(
        &options.machine,
        emulator::board_family(config.project.board),
    )?;
    options.gdb_port = Some(debugger.port);
    machine::launch_debugger(&project, args, &options, &debugger)
}

fn watch(args: &WatchArgs) -> Watch {
    Watch::new(args.expect.clone(), args.fail_on.clone(), args.timeout)
}

fn choose_toolchain(config: &mut Config, args: ToolchainArgs) {
    if let Some(toolchain) = args.requested() {
        config.build.toolchain = toolchain;
    }
}

fn absolute_project_root(path: &Path) -> Result<PathBuf> {
    std::env::current_dir()
        .context("could not determine current directory")?
        .join(path)
        .canonicalize()
        .with_context(|| format!("could not resolve project directory {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Toolchain;

    #[test]
    fn a_flag_beats_the_saved_toolchain_for_one_run() {
        let mut config = Config::default();
        config.build.toolchain = Toolchain::Docker;

        choose_toolchain(
            &mut config,
            ToolchainArgs {
                host: true,
                docker: false,
            },
        );
        assert_eq!(config.build.toolchain, Toolchain::Host);

        // Nothing passed leaves the settings in charge.
        choose_toolchain(&mut config, ToolchainArgs::default());
        assert_eq!(config.build.toolchain, Toolchain::Host);
    }
}
