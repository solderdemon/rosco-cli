//! What `rosco init` was told last time, kept beside the user's settings. Only
//! used to offer the same answers again.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{EmulatorChoice, EmulatorSetup, ProjectPlan, default_libc};
use crate::config::{self, Board, Libc, ProjectKind, ProjectLanguage, Target, Toolchain};

const FILE: &str = "init.toml";

const HEADER: &str = "\
# The answers `rosco init` was given last time, which it offers back as\n\
# \"Previous setup\". Delete this file to be asked from the defaults again.\n\n";

/// A file that cannot be read is the same as none.
pub fn load() -> Option<ProjectPlan> {
    let source = fs::read_to_string(path().ok()?).ok()?;
    let file: Remembered = toml::from_str(&source).ok()?;
    Some(file.last.into())
}

pub fn save(plan: &ProjectPlan) -> Result<()> {
    let path = path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let file = Remembered { last: plan.into() };
    let body = toml::to_string_pretty(&file).context("could not render the last answers")?;
    fs::write(&path, format!("{HEADER}{body}"))
        .with_context(|| format!("could not write {}", path.display()))
}

fn path() -> Result<PathBuf> {
    Ok(config::global_config_path()?.with_file_name(FILE))
}

#[derive(Debug, Deserialize, Serialize)]
struct Remembered {
    last: Answers,
}

/// `ProjectPlan` as the file spells it.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Answers {
    board: Board,
    /// Missing from older files.
    #[serde(default, rename = "type")]
    kind: ProjectKind,
    language: ProjectLanguage,
    /// Only read, and ignored: 0.6 wrote it whether or not it was chosen, so
    /// it would keep the old default alive.
    #[serde(default, rename = "libc", skip_serializing)]
    _libc: Option<Libc>,
    toolchain: Toolchain,
    target: Target,
    emulator: EmulatorChoice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emulator_program: Option<PathBuf>,
}

impl From<&ProjectPlan> for Answers {
    fn from(plan: &ProjectPlan) -> Self {
        Self {
            board: plan.board,
            kind: plan.kind,
            language: plan.language,
            _libc: None,
            toolchain: plan.toolchain,
            target: plan.target,
            emulator: plan.emulator.choice(),
            emulator_program: match &plan.emulator {
                EmulatorSetup::Program(path) => Some(path.clone()),
                EmulatorSetup::EachRun | EmulatorSetup::Docker => None,
            },
        }
    }
}

impl From<Answers> for ProjectPlan {
    fn from(answers: Answers) -> Self {
        Self {
            board: answers.board,
            kind: answers.kind,
            language: answers.language,
            libc: default_libc(answers.board, answers.kind, answers.language),
            toolchain: answers.toolchain,
            target: answers.target,
            emulator: match (answers.emulator, answers.emulator_program) {
                (EmulatorChoice::Docker, _) => EmulatorSetup::Docker,
                (EmulatorChoice::Program, Some(path)) => EmulatorSetup::Program(path),
                // `Program` without a path is no answer.
                _ => EmulatorSetup::EachRun,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers are kept beside the per-user settings, so the environment
    /// that moves those moves these too.
    fn with_settings_home<T>(body: impl FnOnce() -> T) -> T {
        let home = tempfile::tempdir().unwrap();
        // SAFETY: the tests that set this all run under the same lock.
        unsafe { std::env::set_var(config::CONFIG_HOME_ENV, home.path()) };
        body()
    }

    /// `set_var` is process-wide, so the tests that move the settings home
    /// take turns.
    static SETTINGS_HOME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn the_last_answers_come_back_the_way_they_went_in() {
        let _guard = SETTINGS_HOME.lock().unwrap();
        with_settings_home(|| {
            let plan = ProjectPlan {
                toolchain: Toolchain::Host,
                target: Target::Emulator,
                emulator: EmulatorSetup::Program("/opt/rosco/rosco".into()),
                board: Board::Rosco6502,
                kind: ProjectKind::Program,
                language: ProjectLanguage::Asm,
                libc: Libc::Bundled,
            };

            save(&plan).unwrap();
            let remembered = load().expect("the answers were just saved");

            assert_eq!(remembered.board, Board::Rosco6502);
            assert_eq!(remembered.language, ProjectLanguage::Asm);
            assert_eq!(remembered.toolchain, Toolchain::Host);
            assert_eq!(remembered.target, Target::Emulator);
            assert_eq!(
                remembered.emulator,
                EmulatorSetup::Program("/opt/rosco/rosco".into())
            );
        });
    }

    #[test]
    fn answers_from_before_the_full_c_library_was_the_default_still_load() {
        let _guard = SETTINGS_HOME.lock().unwrap();
        for libc in ["", "libc = \"bundled\"\n", "libc = \"newlib\"\n"] {
            with_settings_home(|| {
                let path = path().unwrap();
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(
                    &path,
                    format!(
                        "[last]\nboard = \"rosco_m68k\"\ntype = \"program\"\nlanguage = \"c\"\n\
                         {libc}toolchain = \"host\"\ntarget = \"emulator\"\nemulator = \"docker\"\n"
                    ),
                )
                .unwrap();

                let remembered = load().expect("an older file is still an answer");
                assert_eq!(remembered.toolchain, Toolchain::Host);
                assert_eq!(remembered.libc, Libc::Newlib);
            });
        }
    }

    #[test]
    fn nothing_remembered_yet_is_not_an_error() {
        let _guard = SETTINGS_HOME.lock().unwrap();
        with_settings_home(|| assert!(load().is_none()));
    }

    #[test]
    fn a_memory_that_cannot_be_read_is_the_same_as_none() {
        let _guard = SETTINGS_HOME.lock().unwrap();
        with_settings_home(|| {
            let path = path().unwrap();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "[last]\nboard = \"rosco_z80\"\n").unwrap();

            assert!(load().is_none());
        });
    }
}
