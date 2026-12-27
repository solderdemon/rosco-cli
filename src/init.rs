//! What `rosco init` creates: the project templates and its `rosco.toml`.

pub mod remembered;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use include_dir::{Dir, DirEntry, include_dir};
use serde::{Deserialize, Serialize};

use crate::config::{
    Board, CONFIG_FILE, EmulatorSource, Libc, ProjectKind, ProjectLanguage, Target, Toolchain,
};

static M68K_COMMON: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_m68k/common");
static M68K_C: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_m68k/c");
static M68K_NEWLIB: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_m68k/newlib");
static M68K_ASM: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_m68k/asm");
static MOS6502_COMMON: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_6502/common");
static MOS6502_C: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_6502/c");
static MOS6502_ASM: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_6502/asm");
static M68K_FIRMWARE: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_m68k/firmware");
static MOS6502_FIRMWARE: Dir<'_> =
    include_dir!("$CARGO_MANIFEST_DIR/templates/rosco_6502/firmware");

#[derive(Clone, Debug)]
pub struct ProjectPlan {
    pub board: Board,
    pub kind: ProjectKind,
    pub language: ProjectLanguage,
    pub libc: Libc,
    pub toolchain: Toolchain,
    pub target: Target,
    pub emulator: EmulatorSetup,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum EmulatorSetup {
    /// Nothing is saved: `ROSCO_EMULATOR` or `PATH` decides each run.
    #[default]
    EachRun,
    Docker,
    Program(PathBuf),
}

/// `EmulatorSetup` without the path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EmulatorChoice {
    #[default]
    EachRun,
    Docker,
    Program,
}

impl EmulatorSetup {
    pub fn choice(&self) -> EmulatorChoice {
        match self {
            Self::EachRun => EmulatorChoice::EachRun,
            Self::Docker => EmulatorChoice::Docker,
            Self::Program(_) => EmulatorChoice::Program,
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::EachRun => "no emulator saved".to_string(),
            Self::Docker => "docker emulator".to_string(),
            Self::Program(path) => format!("emulator {}", path.display()),
        }
    }
}

impl ProjectPlan {
    /// One line naming every choice. A firmware never got to choose its
    /// language or its target, so they are left out.
    pub fn describe(&self) -> String {
        let board = self.board;
        let what = match self.kind {
            ProjectKind::Program => {
                // Only the unusual choice is worth a mention.
                let offered = offers_libc(board, self.kind, self.language);
                let libc = if offered && self.libc == Libc::Bundled {
                    "+libs"
                } else {
                    ""
                };
                format!("{board}/{}{libc}, {}", self.language.label(), self.target)
            }
            ProjectKind::Firmware => format!("{board} firmware"),
        };
        format!(
            "{what}, {} build, {}",
            self.toolchain,
            self.emulator.summary()
        )
    }
}

/// Only an m68k C program has a choice of C library.
pub fn offers_libc(board: Board, kind: ProjectKind, language: ProjectLanguage) -> bool {
    board == Board::RoscoM68k && kind == ProjectKind::Program && language == ProjectLanguage::C
}

/// What a new project gets. `Libc::default()` is something else: what a
/// `rosco.toml` that does not say means, which has to stay `bundled`.
pub fn default_libc(board: Board, kind: ProjectKind, language: ProjectLanguage) -> Libc {
    if offers_libc(board, kind, language) {
        Libc::Newlib
    } else {
        Libc::Bundled
    }
}

pub fn create(plan: &ProjectPlan, destination: &Path) -> Result<()> {
    if fs::symlink_metadata(destination).is_ok() {
        bail!("destination already exists: {}", destination.display());
    }

    for template in templates(plan) {
        copy_dir(template, destination)?;
    }

    let settings = destination.join(CONFIG_FILE);
    fs::write(&settings, project_settings(plan))
        .with_context(|| format!("could not write {}", settings.display()))?;
    Ok(())
}

/// Copied in order. A firmware shares nothing with a program.
fn templates(plan: &ProjectPlan) -> Vec<&'static Dir<'static>> {
    match (plan.kind, plan.board) {
        (ProjectKind::Firmware, Board::RoscoM68k) => vec![&M68K_FIRMWARE],
        (ProjectKind::Firmware, Board::Rosco6502) => vec![&MOS6502_FIRMWARE],
        (ProjectKind::Program, board) => program_templates(board, plan.language, plan.libc),
    }
}

fn program_templates(
    board: Board,
    language: ProjectLanguage,
    libc: Libc,
) -> Vec<&'static Dir<'static>> {
    match (board, language) {
        // The toolchain brings the libraries.
        (Board::RoscoM68k, ProjectLanguage::C) if libc == Libc::Newlib => vec![&M68K_NEWLIB],
        (Board::RoscoM68k, ProjectLanguage::C) => vec![&M68K_COMMON, &M68K_C],
        (Board::RoscoM68k, ProjectLanguage::Asm) => vec![&M68K_COMMON, &M68K_ASM],
        (Board::Rosco6502, ProjectLanguage::C) => vec![&MOS6502_COMMON, &MOS6502_C],
        (Board::Rosco6502, ProjectLanguage::Asm) => vec![&MOS6502_COMMON, &MOS6502_ASM],
    }
}

/// Left out of a directory that has sources of its own.
const ONLY_FOR_NEW_PROJECTS: &[&str] = &["kmain.c", "kmain.asm", "main.c", "main.s", ".gitignore"];

/// Adds what a directory with only sources needs to build, without replacing
/// anything. Returns the top-level entries that were added.
pub fn add_missing_support(
    board: Board,
    language: ProjectLanguage,
    libc: Libc,
    destination: &Path,
) -> Result<Vec<String>> {
    let mut added = Vec::new();
    for template in program_templates(board, language, libc) {
        for entry in template.entries() {
            if ONLY_FOR_NEW_PROJECTS.contains(&entry.path().to_string_lossy().as_ref()) {
                continue;
            }
            if copy_missing(entry, destination)? {
                let mut name = entry.path().display().to_string();
                if matches!(entry, DirEntry::Dir(_)) {
                    name.push('/');
                }
                if !added.contains(&name) {
                    added.push(name);
                }
            }
        }
    }
    Ok(added)
}

/// Whether anything was missing.
fn copy_missing(entry: &DirEntry<'_>, destination: &Path) -> Result<bool> {
    match entry {
        DirEntry::Dir(dir) => {
            let mut wrote = false;
            for child in dir.entries() {
                wrote |= copy_missing(child, destination)?;
            }
            Ok(wrote)
        }
        DirEntry::File(file) => {
            if fs::symlink_metadata(destination.join(file.path())).is_ok() {
                return Ok(false);
            }
            copy_entry(entry, destination)?;
            Ok(true)
        }
    }
}

/// Only the board and what differs from the defaults: a default written here
/// would override the user's own settings.
fn project_settings(plan: &ProjectPlan) -> String {
    let mut settings = String::from(
        "# Settings for this project. `rosco config list` shows every setting,\n\
         # its value, and which file decided it.\n\n[project]\n",
    );
    let _ = writeln!(settings, "board = \"{}\"", plan.board);
    if plan.kind != ProjectKind::default() {
        let _ = write!(
            settings,
            "# This builds the machine's firmware rather than a program for it\n\
             # to load, so it is a ROM image and only the emulator can run it.\n\
             type = \"{}\"\n",
            plan.kind
        );
    }

    if plan.libc != Libc::default() {
        let _ = write!(
            settings,
            "# The complete C library from the toolchain, rather than one in libs/.\n\
             libc = \"{}\"\n",
            plan.libc
        );
    }

    if plan.toolchain != Toolchain::default() {
        let _ = write!(
            settings,
            "\n[build]\n# The compilers on this computer, rather than the toolchain image.\n\
             toolchain = \"{}\"\n",
            plan.toolchain
        );
    }
    match &plan.emulator {
        // With nothing here, the user's settings and the environment decide.
        EmulatorSetup::EachRun => {}
        EmulatorSetup::Docker => {
            let _ = write!(
                settings,
                "\n[emulator]\n# The emulator image, rather than a build of it on this computer.\n\
                 source = \"{}\"\n",
                EmulatorSource::Docker
            );
        }
        EmulatorSetup::Program(path) => {
            let _ = write!(
                settings,
                "\n[emulator]\n# The emulator this project runs on, so no command needs \
                 --emulator-path.\nprogram = {}\n",
                toml_string(&path.display().to_string())
            );
        }
    }
    if plan.target != Target::default() {
        let _ = write!(
            settings,
            "\n[defaults]\n# Where run and upload send the program without a flag.\n\
             target = \"{}\"\n",
            plan.target
        );
    }
    settings
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

fn copy_dir(template: &Dir<'_>, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)
        .with_context(|| format!("could not create {}", destination.display()))?;
    for entry in template.entries() {
        copy_entry(entry, destination)?;
    }
    Ok(())
}

fn copy_entry(entry: &DirEntry<'_>, destination: &Path) -> Result<()> {
    match entry {
        DirEntry::Dir(dir) => {
            let path = destination.join(dir.path());
            fs::create_dir_all(&path)
                .with_context(|| format!("could not create {}", path.display()))?;
            for child in dir.entries() {
                copy_entry(child, destination)?;
            }
        }
        DirEntry::File(file) => {
            let path = destination.join(file.path());
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("could not create {}", parent.display()))?;
            }
            fs::write(&path, file.contents())
                .with_context(|| format!("could not write {}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(board: Board, language: ProjectLanguage) -> ProjectPlan {
        ProjectPlan {
            board,
            kind: ProjectKind::Program,
            language,
            libc: Libc::Bundled,
            toolchain: Toolchain::Docker,
            target: Target::Hardware,
            emulator: EmulatorSetup::EachRun,
        }
    }

    fn plan_with_bundled_libraries(plan: ProjectPlan) -> ProjectPlan {
        ProjectPlan {
            board: Board::RoscoM68k,
            language: ProjectLanguage::C,
            libc: Libc::Bundled,
            ..plan
        }
    }

    fn create_in(plan: &ProjectPlan, name: &str) -> tempfile::TempDir {
        let parent = tempfile::tempdir().unwrap();
        create(plan, &parent.path().join(name)).unwrap();
        parent
    }

    #[test]
    fn a_68k_project_gets_the_shared_libraries_and_its_language() {
        let parent = create_in(&plan(Board::RoscoM68k, ProjectLanguage::C), "hello");
        let project = parent.path().join("hello");

        assert!(project.join("software.mk").is_file());
        assert!(project.join("libs/Makefile").is_file());
        assert!(project.join("kmain.c").is_file());
        assert!(project.join("Makefile").is_file());
    }

    #[test]
    fn a_newlib_project_carries_no_libraries_and_says_which_it_uses() {
        let plan = ProjectPlan {
            libc: Libc::Newlib,
            ..plan(Board::RoscoM68k, ProjectLanguage::C)
        };
        let parent = create_in(&plan, "hello");
        let project = parent.path().join("hello");

        assert!(project.join("main.c").is_file());
        assert!(project.join("Makefile").is_file());
        assert!(!project.join("libs").exists());
        assert!(!project.join("software.mk").exists());
        let ignored = fs::read_to_string(project.join(".gitignore")).unwrap();
        assert!(ignored.contains("compile_commands.json"), "{ignored}");

        let settings = fs::read_to_string(project.join(CONFIG_FILE)).unwrap();
        let config: crate::config::Config = toml::from_str(&settings).unwrap();
        assert_eq!(config.project.libc, Libc::Newlib);
        assert!(!plan.describe().contains("newlib"), "{}", plan.describe());
    }

    #[test]
    fn a_6502_project_gets_the_linker_configuration_and_the_hardware_defines() {
        let parent = create_in(&plan(Board::Rosco6502, ProjectLanguage::Asm), "hello");
        let project = parent.path().join("hello");

        assert!(project.join("rosco_6502.cfg").is_file());
        assert!(project.join("inc/defines.inc").is_file());
        assert!(project.join("main.s").is_file());
        assert!(project.join("console.s").is_file());
        assert!(!project.join("main.c").exists());
    }

    #[test]
    fn a_firmware_project_gets_the_firmware_template_and_nothing_else() {
        let parent = create_in(
            &ProjectPlan {
                kind: ProjectKind::Firmware,
                ..plan(Board::Rosco6502, ProjectLanguage::Asm)
            },
            "hello",
        );
        let project = parent.path().join("hello");

        assert!(project.join("firmware.s").is_file());
        assert!(project.join("rosco_6502.cfg").is_file());
        // Nothing a program links against, because there is nothing under it
        // to link against.
        assert!(!project.join("main.s").exists());
        assert!(!project.join("inc/defines.inc").exists());
    }

    #[test]
    fn a_lone_source_file_is_given_everything_else_and_keeps_itself() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("kmain.c"), "int main(void) { return 0; }").unwrap();
        fs::write(dir.path().join("Makefile"), "# mine").unwrap();

        let added = add_missing_support(
            Board::RoscoM68k,
            ProjectLanguage::C,
            Libc::Bundled,
            dir.path(),
        )
        .unwrap();

        assert!(dir.path().join("libs/Makefile").is_file());
        assert!(dir.path().join("software.mk").is_file());
        assert_eq!(
            fs::read_to_string(dir.path().join("kmain.c")).unwrap(),
            "int main(void) { return 0; }"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("Makefile")).unwrap(),
            "# mine"
        );
        assert!(added.contains(&"libs/".to_string()), "{added:?}");
        assert!(!added.contains(&"Makefile".to_string()), "{added:?}");
    }

    #[test]
    fn a_6502_source_file_does_not_get_a_second_main() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("game.c"), "int main(void) { return 0; }").unwrap();

        add_missing_support(
            Board::Rosco6502,
            ProjectLanguage::C,
            Libc::Bundled,
            dir.path(),
        )
        .unwrap();

        assert!(dir.path().join("Makefile").is_file());
        assert!(dir.path().join("console.s").is_file());
        assert!(dir.path().join("inc/defines.inc").is_file());
        assert!(!dir.path().join("main.c").exists());
    }

    #[test]
    fn an_m68k_firmware_project_is_not_given_the_libraries() {
        let parent = create_in(
            &ProjectPlan {
                kind: ProjectKind::Firmware,
                ..plan(Board::RoscoM68k, ProjectLanguage::C)
            },
            "hello",
        );
        let project = parent.path().join("hello");

        assert!(project.join("firmware.asm").is_file());
        assert!(!project.join("libs").exists());
        assert!(!project.join("software.mk").exists());
    }

    #[test]
    fn a_firmware_project_says_so_where_every_command_will_see_it() {
        let written = project_settings(&ProjectPlan {
            kind: ProjectKind::Firmware,
            ..plan(Board::Rosco6502, ProjectLanguage::Asm)
        });

        let config: crate::config::Config = toml::from_str(&written).unwrap();
        assert_eq!(config.project.kind, ProjectKind::Firmware);
    }

    #[test]
    fn the_board_is_recorded_so_every_later_command_knows_it() {
        let parent = create_in(&plan(Board::Rosco6502, ProjectLanguage::C), "hello");
        let settings = fs::read_to_string(parent.path().join("hello").join(CONFIG_FILE)).unwrap();

        let config: crate::config::Config = toml::from_str(&settings).unwrap();
        assert_eq!(config.project.board, Board::Rosco6502);
    }

    #[test]
    fn choices_that_match_the_defaults_are_left_out_of_the_project_file() {
        let written = project_settings(&plan(Board::RoscoM68k, ProjectLanguage::C));

        assert!(written.contains("board = \"rosco_m68k\""), "{written}");
        assert!(!written.contains("toolchain"), "{written}");
        assert!(!written.contains("target"), "{written}");
    }

    #[test]
    fn choices_that_do_not_are_written_down() {
        let written = project_settings(&ProjectPlan {
            toolchain: Toolchain::Host,
            target: Target::Emulator,
            ..plan(Board::Rosco6502, ProjectLanguage::Asm)
        });

        let config: crate::config::Config = toml::from_str(&written).unwrap();
        assert_eq!(config.build.toolchain, Toolchain::Host);
        assert_eq!(config.defaults.target, Target::Emulator);
        // Nothing was said about the emulator, so nothing decides it here.
        assert!(!written.contains("[emulator]"), "{written}");
    }

    #[test]
    fn an_emulator_run_from_the_image_needs_no_flag_afterwards() {
        let written = project_settings(&ProjectPlan {
            emulator: EmulatorSetup::Docker,
            ..plan(Board::RoscoM68k, ProjectLanguage::C)
        });

        let config: crate::config::Config = toml::from_str(&written).unwrap();
        assert_eq!(config.emulator.source, EmulatorSource::Docker);
        assert!(config.emulator.program.is_none());
    }

    #[test]
    fn an_emulator_on_this_computer_is_recorded_by_path() {
        let written = project_settings(&ProjectPlan {
            emulator: EmulatorSetup::Program("/home/me/rosco-emulator/rosco".into()),
            ..plan(Board::Rosco6502, ProjectLanguage::C)
        });

        let config: crate::config::Config = toml::from_str(&written).unwrap();
        assert_eq!(
            config.emulator.program.as_deref(),
            Some(Path::new("/home/me/rosco-emulator/rosco"))
        );
        assert_eq!(config.emulator.source, EmulatorSource::Host);
    }

    #[test]
    fn a_windows_path_survives_being_written_as_toml() {
        let written = project_settings(&ProjectPlan {
            emulator: EmulatorSetup::Program(r"C:\emulator\rosco.exe".into()),
            ..plan(Board::RoscoM68k, ProjectLanguage::C)
        });

        let config: crate::config::Config = toml::from_str(&written).unwrap();
        assert_eq!(
            config.emulator.program.as_deref(),
            Some(Path::new(r"C:\emulator\rosco.exe"))
        );
    }

    #[test]
    fn a_firmware_summary_leaves_out_what_it_never_chose() {
        let plan = ProjectPlan {
            kind: ProjectKind::Firmware,
            toolchain: Toolchain::Host,
            target: Target::Emulator,
            emulator: EmulatorSetup::Docker,
            ..plan(Board::RoscoM68k, ProjectLanguage::Asm)
        };
        let summary = plan.describe();

        assert!(summary.contains("rosco_m68k firmware"), "{summary}");
        // The language and the target were never questions.
        assert!(!summary.contains("asm"), "{summary}");
        assert!(!summary.contains("emulator,"), "{summary}");
    }

    #[test]
    fn the_summary_says_what_was_chosen_on_one_line_of_a_terminal() {
        let plan = ProjectPlan {
            toolchain: Toolchain::Host,
            target: Target::Emulator,
            emulator: EmulatorSetup::Docker,
            ..plan(Board::Rosco6502, ProjectLanguage::Asm)
        };
        let summary = plan.describe();

        assert!(summary.contains("rosco_6502"), "{summary}");
        assert!(summary.contains("asm"), "{summary}");
        assert!(summary.contains("host build"), "{summary}");
        assert!(summary.contains("docker emulator"), "{summary}");
        // The question it sits in indents it, and it has to fit beside the
        // label on the narrowest terminal anyone still uses.
        assert!(summary.chars().count() <= 58, "{summary}");

        // The longest one there is.
        let summary = ProjectPlan {
            toolchain: Toolchain::Docker,
            ..plan_with_bundled_libraries(plan)
        }
        .describe();
        assert!(summary.contains("c+libs"), "{summary}");
        assert!(summary.chars().count() <= 58, "{summary}");
    }

    #[test]
    fn an_existing_directory_is_never_written_into() {
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("hello");
        fs::create_dir(&destination).unwrap();

        let error = create(&plan(Board::Rosco6502, ProjectLanguage::C), &destination)
            .unwrap_err()
            .to_string();

        assert!(error.contains("already exists"), "{error}");
    }
}
