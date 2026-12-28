//! The compilers a build on this computer needs, and what installs them.

use std::path::Path;
use std::process::Command;

use crate::config::{Board, Config, Libc, ProjectKind};
use crate::init::{self, ProjectPlan};
use crate::process;

#[derive(Clone, Copy, Debug)]
pub struct Tool {
    pub command: &'static str,
    /// Shown by `doctor`.
    pub purpose: &'static str,
}

const M68K_TOOLS: &[Tool] = &[
    Tool {
        command: "make",
        purpose: "build driver",
    },
    Tool {
        command: "m68k-elf-rosco-gcc",
        purpose: "C compiler",
    },
    Tool {
        command: "m68k-elf-rosco-ld",
        purpose: "linker",
    },
];

/// Separate because not every newlib project needs it, and the solderdemon_m68k
/// SDK does not bring it.
const VASM: Tool = Tool {
    command: "vasmm68k_mot",
    purpose: "assembler",
};

const MOS6502_TOOLS: &[Tool] = &[
    Tool {
        command: "make",
        purpose: "build driver",
    },
    Tool {
        command: "ca65",
        purpose: "assembler",
    },
    Tool {
        command: "ld65",
        purpose: "linker",
    },
    Tool {
        command: "cl65",
        purpose: "C compiler and linker",
    },
];

/// What decides which programs a build calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Needs {
    pub board: Board,
    /// Links the toolchain's own newlib, which the solderdemon_m68k SDK can do
    /// too.
    newlib: bool,
    /// For the bundled libraries, a firmware, or the project's own sources.
    vasm: bool,
}

impl Needs {
    fn new(board: Board, kind: ProjectKind, libc: Libc, has_asm: bool) -> Self {
        let m68k = board == Board::RoscoM68k;
        let newlib = m68k && kind == ProjectKind::Program && libc == Libc::Newlib;
        Self {
            board,
            newlib,
            vasm: m68k && (!newlib || has_asm),
        }
    }

    pub fn of_project(project_root: &Path, config: &Config) -> Self {
        Self::new(
            config.project.board,
            config.project.kind,
            config.project.libc,
            has_asm_sources(&config.build_directory(project_root)),
        )
    }

    pub fn sdk_is_enough(self) -> bool {
        self.newlib && !self.vasm
    }

    /// The newlib template has no assembly in it.
    pub fn of_plan(plan: &ProjectPlan) -> Self {
        let offered = init::offers_libc(plan.board, plan.kind, plan.language);
        let libc = if offered { plan.libc } else { Libc::Bundled };
        Self::new(plan.board, plan.kind, libc, false)
    }
}

/// The newlib Makefile only assembles files directly in its directory.
fn has_asm_sources(directory: &Path) -> bool {
    std::fs::read_dir(directory).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|name| name == "asm"))
    })
}

pub fn required(needs: Needs) -> Vec<&'static Tool> {
    let tools = match needs.board {
        Board::RoscoM68k => M68K_TOOLS,
        Board::Rosco6502 => MOS6502_TOOLS,
    };
    tools.iter().chain(needs.vasm.then_some(&VASM)).collect()
}

pub fn missing(needs: Needs) -> Vec<&'static Tool> {
    required(needs)
        .into_iter()
        .filter(|tool| !available(tool.command))
        .collect()
}

/// Whether it starts is all that counts: some tools fail after printing their
/// version.
pub fn available(command: &str) -> bool {
    process::run_silently(Command::new(command).arg("--version")).is_ok()
}

/// `make install` needs the compiler that the first step builds, hence PATH.
const SDK_INSTALL: &str = "cd solderdemon_m68k-sdk && toolchain/build-toolchain.sh && \
     export PATH=\"$HOME/opt/solderdemon_m68k/bin:$PATH\" && make install";

const TAP_INSTALL: &str = "brew tap rosco-m68k/toolchain && \
     brew install rosco-m68k-toolchain@13 vasm-all srecord";

/// Best first; any one of them is enough. There may be none.
pub fn install_hints(needs: Needs) -> Vec<String> {
    match needs.board {
        // No distribution has the cross-compiler, and neither way of installing
        // it is for Windows.
        Board::RoscoM68k if cfg!(windows) => Vec::new(),
        Board::RoscoM68k if needs.newlib => {
            let mut sdk = SDK_INSTALL.to_string();
            if needs.vasm {
                sdk.push_str(" && brew tap rosco-m68k/toolchain && brew install vasm-all");
            }
            vec![sdk, TAP_INSTALL.to_string()]
        }
        Board::RoscoM68k => vec![TAP_INSTALL.to_string()],
        Board::Rosco6502 => package_manager()
            .map(|manager| manager.install("cc65"))
            .into_iter()
            .collect(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
    Apt,
    Dnf,
    Pacman,
    Zypper,
    Homebrew,
}

impl PackageManager {
    pub fn install(self, package: &str) -> String {
        match self {
            Self::Apt => format!("sudo apt install {package}"),
            Self::Dnf => format!("sudo dnf install {package}"),
            Self::Pacman => format!("sudo pacman -S {package}"),
            Self::Zypper => format!("sudo zypper install {package}"),
            Self::Homebrew => format!("brew install {package}"),
        }
    }
}

fn package_manager() -> Option<PackageManager> {
    if cfg!(target_os = "macos") {
        return Some(PackageManager::Homebrew);
    }
    if cfg!(windows) {
        return None;
    }

    let release = std::fs::read_to_string("/etc/os-release").ok()?;
    from_os_release(&release)
}

/// `ID_LIKE` covers the derivatives.
fn from_os_release(release: &str) -> Option<PackageManager> {
    let names: Vec<String> = release
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| *key == "ID" || *key == "ID_LIKE")
        .flat_map(|(_, value)| {
            value
                .trim_matches('"')
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .collect::<Vec<_>>()
        })
        .collect();

    names.iter().find_map(|name| match name.as_str() {
        "debian" | "ubuntu" => Some(PackageManager::Apt),
        "fedora" | "rhel" | "centos" => Some(PackageManager::Dnf),
        "arch" => Some(PackageManager::Pacman),
        "opensuse" | "suse" => Some(PackageManager::Zypper),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProjectLanguage, Target, Toolchain};
    use crate::init::EmulatorSetup;

    fn calls(needs: Needs, command: &str) -> bool {
        required(needs).iter().any(|tool| tool.command == command)
    }

    fn config(kind: ProjectKind, libc: Libc) -> Config {
        let mut config = Config::default();
        config.project.board = Board::RoscoM68k;
        config.project.kind = kind;
        config.project.libc = libc;
        config
    }

    fn plan(kind: ProjectKind, language: ProjectLanguage, libc: Libc) -> ProjectPlan {
        ProjectPlan {
            board: Board::RoscoM68k,
            kind,
            language,
            libc,
            toolchain: Toolchain::Host,
            target: Target::Emulator,
            emulator: EmulatorSetup::Docker,
        }
    }

    #[test]
    fn a_derivative_is_recognised_by_the_family_it_names() {
        let mint = "NAME=\"Linux Mint\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n";
        assert_eq!(from_os_release(mint), Some(PackageManager::Apt));
    }

    #[test]
    fn its_own_id_is_enough_when_there_is_no_family() {
        assert_eq!(
            from_os_release("ID=arch\nNAME=\"Arch Linux\"\n"),
            Some(PackageManager::Pacman)
        );
    }

    #[test]
    fn an_unknown_distribution_gets_no_advice_rather_than_wrong_advice() {
        assert_eq!(from_os_release("ID=plan9\n"), None);
    }

    #[test]
    fn the_6502_toolchain_is_one_package() {
        assert_eq!(PackageManager::Apt.install("cc65"), "sudo apt install cc65");
    }

    #[test]
    fn each_board_names_the_programs_its_build_calls() {
        let mos6502 = Needs::new(Board::Rosco6502, ProjectKind::Program, Libc::Bundled, true);
        assert!(calls(mos6502, "ca65"));
        assert!(!calls(mos6502, "vasmm68k_mot"));

        let m68k = Needs::new(Board::RoscoM68k, ProjectKind::Program, Libc::Newlib, false);
        assert!(calls(m68k, "m68k-elf-rosco-gcc"));
    }

    #[test]
    fn a_newlib_project_needs_vasm_only_for_assembly_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.c"), "").unwrap();
        let config = config(ProjectKind::Program, Libc::Newlib);
        assert!(!calls(
            Needs::of_project(dir.path(), &config),
            "vasmm68k_mot"
        ));

        std::fs::write(dir.path().join("fast.asm"), "").unwrap();
        assert!(calls(
            Needs::of_project(dir.path(), &config),
            "vasmm68k_mot"
        ));
    }

    #[test]
    fn assembly_is_looked_for_where_the_build_runs() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("src");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("fast.asm"), "").unwrap();
        let mut config = config(ProjectKind::Program, Libc::Newlib);
        assert!(!Needs::of_project(dir.path(), &config).vasm);

        config.build.working_directory = "src".into();
        assert!(Needs::of_project(dir.path(), &config).vasm);
    }

    #[test]
    fn bundled_libraries_and_firmware_always_need_vasm() {
        let dir = tempfile::tempdir().unwrap();
        for config in [
            config(ProjectKind::Program, Libc::Bundled),
            config(ProjectKind::Firmware, Libc::Bundled),
            config(ProjectKind::Firmware, Libc::Newlib),
        ] {
            assert!(calls(
                Needs::of_project(dir.path(), &config),
                "vasmm68k_mot"
            ));
        }
    }

    #[test]
    fn a_new_project_needs_vasm_unless_it_is_newlib_c() {
        use ProjectKind::{Firmware, Program};
        use ProjectLanguage::{Asm, C};
        for (kind, language, libc, vasm) in [
            (Program, C, Libc::Newlib, false),
            (Program, C, Libc::Bundled, true),
            (Program, Asm, Libc::Bundled, true),
            (Program, Asm, Libc::Newlib, true),
            (Firmware, Asm, Libc::Bundled, true),
        ] {
            let plan = plan(kind, language, libc);
            assert_eq!(
                calls(Needs::of_plan(&plan), "vasmm68k_mot"),
                vasm,
                "{plan:?}"
            );
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn only_newlib_projects_are_pointed_at_the_sdk() {
        let hints = |libc, has_asm| {
            install_hints(Needs::new(
                Board::RoscoM68k,
                ProjectKind::Program,
                libc,
                has_asm,
            ))
        };

        let newlib = hints(Libc::Newlib, false);
        assert!(newlib[0].contains("toolchain/build-toolchain.sh"));
        assert!(newlib[0].contains("opt/solderdemon_m68k/bin"));
        assert!(!newlib[0].contains("vasm"));
        assert!(newlib[1].contains("rosco-m68k-toolchain"));
        // The SDK brings no vasm, so a project that needs it is told.
        assert!(hints(Libc::Newlib, true)[0].contains("vasm-all"));

        assert_eq!(hints(Libc::Bundled, false), [TAP_INSTALL]);
    }
}
