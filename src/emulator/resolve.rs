//! Which emulator to use.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::Runner;
use crate::config::{Config, EmulatorSource};

/// A path on the command line means a build here, whatever the settings say.
pub fn resolve_runner(config: &Config, from_cli: Option<&Path>) -> Result<Runner> {
    if from_cli.is_none() && config.emulator.source == EmulatorSource::Docker {
        return Ok(Runner::image(config));
    }
    Ok(Runner::Program(resolve_program(config, from_cli)?))
}

/// The command line wins, then `rosco.toml`, the environment, and `PATH`.
pub fn resolve_program(config: &Config, from_cli: Option<&Path>) -> Result<PathBuf> {
    let from_env = std::env::var_os(PROGRAM_ENV).map(PathBuf::from);
    resolve_program_with(config, from_cli, from_env)
}

/// Takes the environment as an argument to be testable.
fn resolve_program_with(
    config: &Config,
    from_cli: Option<&Path>,
    from_env: Option<PathBuf>,
) -> Result<PathBuf> {
    let program = from_cli
        .map(Path::to_path_buf)
        .or_else(|| config.emulator.program.clone())
        .or(from_env)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PROGRAM));

    // The emulator's own build is called `rosco` too, so this could be us.
    if let Ok(current) = std::env::current_exe() {
        if same_file(&program, &current) {
            bail!(
                "the configured emulator ({}) is this CLI itself; \
                 point emulator.program or ROSCO_EMULATOR at the emulator binary",
                program.display()
            );
        }
    }

    Ok(program)
}

pub const DEFAULT_PROGRAM: &str = "rosco-emulator";

pub const PROGRAM_ENV: &str = "ROSCO_EMULATOR";

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_saved_source_decides_what_runs_the_machine() {
        let mut config = Config::default();
        assert!(matches!(
            resolve_runner(&config, None).unwrap(),
            Runner::Program(_)
        ));

        config.emulator.source = EmulatorSource::Docker;
        assert_eq!(
            resolve_runner(&config, None).unwrap(),
            Runner::Image {
                name: "solderdemon/rosco-emulator:latest".into(),
                platform: None,
            }
        );
    }

    #[test]
    fn a_path_on_the_command_line_is_a_build_on_this_computer() {
        let mut config = Config::default();
        config.emulator.source = EmulatorSource::Docker;

        let runner = resolve_runner(&config, Some(Path::new("/from/cli"))).unwrap();

        assert_eq!(runner, Runner::Program("/from/cli".into()));
    }

    fn env(path: &str) -> Option<PathBuf> {
        Some(PathBuf::from(path))
    }

    #[test]
    fn command_line_beats_config_and_environment() {
        let mut config = Config::default();
        config.emulator.program = Some(PathBuf::from("/from/config"));
        let resolved =
            resolve_program_with(&config, Some(Path::new("/from/cli")), env("/from/env")).unwrap();
        assert_eq!(resolved, PathBuf::from("/from/cli"));
    }

    #[test]
    fn config_beats_the_environment() {
        let mut config = Config::default();
        config.emulator.program = Some(PathBuf::from("/from/config"));
        let resolved = resolve_program_with(&config, None, env("/from/env")).unwrap();
        assert_eq!(resolved, PathBuf::from("/from/config"));
    }

    #[test]
    fn environment_is_used_when_nothing_else_says_otherwise() {
        let resolved = resolve_program_with(&Config::default(), None, env("/from/env")).unwrap();
        assert_eq!(resolved, PathBuf::from("/from/env"));
    }

    #[test]
    fn falls_back_to_a_name_looked_up_on_path() {
        let resolved = resolve_program_with(&Config::default(), None, None).unwrap();
        assert_eq!(resolved, PathBuf::from(DEFAULT_PROGRAM));
    }

    #[test]
    fn refuses_to_run_this_cli_as_the_emulator() {
        let current = std::env::current_exe().unwrap();
        let error = resolve_program_with(&Config::default(), Some(&current), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("this CLI itself"), "{error}");
    }
}
