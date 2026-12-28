use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::{Board, Config, Libc, ProjectKind, ProjectLanguage, Toolchain};
use crate::docker;
use crate::init;
use crate::toolchain::{self, Needs};

const LIBRARY_LINKER_SCRIPT: &str = "libs/build/lib/ld/serial/hugerom_rosco_m68k_program.ld";

/// The project is mounted below here under its own directory name, which is
/// what both boards' Makefiles name their output after.
const CONTAINER_WORKSPACE: &str = "/workspace";

#[derive(Debug)]
pub struct BuildOutput {
    pub artifact: PathBuf,
}

pub fn build(project_root: &Path, config: &Config, clean: bool) -> Result<BuildOutput> {
    make(project_root, config, clean, false)
}

/// Not optimised, and apart from the ordinary build, where the Makefile knows
/// `DEBUG=1`. Others build what they always do.
pub fn build_for_debugging(
    project_root: &Path,
    config: &Config,
    clean: bool,
) -> Result<BuildOutput> {
    make(project_root, config, clean, true)
}

fn make(project_root: &Path, config: &Config, clean: bool, debug: bool) -> Result<BuildOutput> {
    let runner = Runner::prepare(project_root, config)?;
    add_missing_support(project_root, config)?;

    if clean {
        runner
            .run(&config.build.working_directory, &config.build.clean_args)
            .context("clean command failed")?;
    }

    // Only costs anything on a project's first build.
    if needs_bundled_m68k_libraries(project_root, config) {
        runner
            .run(
                Path::new("."),
                &["-C".to_string(), "libs".to_string(), "install".to_string()],
            )
            .context("library installation failed")?;
    }

    let mut args = config.build.args.clone();
    if config.project.board == Board::RoscoM68k && config.project.kind == ProjectKind::Program {
        // Explicit, because software.mk goes by the name of the mount.
        args.push(format!(
            "PROGRAM_BASENAME={}",
            config.program_name(project_root)?
        ));
    }
    if debug && config.build.program == "make" {
        args.push("DEBUG=1".into());
    }
    runner
        .run(&config.build.working_directory, &args)
        .context("build command failed")?;

    let mut artifact = config.artifact_path(project_root)?;
    if debug && let Some(name) = artifact.file_name() {
        let apart = config
            .build_directory(project_root)
            .join("build/debug")
            .join(name);
        if apart.is_file() {
            artifact = apart;
        } else {
            eprintln!(
                "This Makefile has no debug build (DEBUG=1), so this is the ordinary one: \
                 steps may jump about and some variables be missing."
            );
        }
    }
    if !artifact.is_file() {
        bail!(
            "build succeeded but artifact was not found at {}; set project.artifact in rosco.toml",
            artifact.display()
        );
    }
    Ok(BuildOutput { artifact })
}

fn needs_bundled_m68k_libraries(project_root: &Path, config: &Config) -> bool {
    config.project.board == Board::RoscoM68k
        && config.project.kind == ProjectKind::Program
        && config.project.libc == Libc::Bundled
        && !uses_external_m68k_libraries(config)
        && !project_root.join(LIBRARY_LINKER_SCRIPT).is_file()
}

fn uses_external_m68k_libraries(config: &Config) -> bool {
    // An empty value overrides the host's and selects the bundled libraries.
    if let Some(directory) = config.build.environment.get("ROSCO_M68K_DIR") {
        return !directory.is_empty();
    }
    config.build.toolchain == Toolchain::Host
        && std::env::var_os("ROSCO_M68K_DIR").is_some_and(|directory| !directory.is_empty())
}

const MAKEFILES: &[&str] = &["GNUmakefile", "makefile", "Makefile"];

/// Lets a directory with nothing but sources build, by adding what is missing
/// from the `rosco init` templates. Projects with a build of their own are left
/// alone.
fn add_missing_support(project_root: &Path, config: &Config) -> Result<()> {
    if config.project.kind != ProjectKind::Program
        || config.build.program != "make"
        || config.build_directory(project_root) != project_root
    {
        return Ok(());
    }

    let board = config.project.board;
    let has_makefile = MAKEFILES
        .iter()
        .any(|name| project_root.join(name).is_file());
    let needs_libraries = board == Board::RoscoM68k
        && config.project.libc == Libc::Bundled
        && !uses_external_m68k_libraries(config)
        && !project_root.join("libs/Makefile").is_file();
    if has_makefile && !needs_libraries {
        return Ok(());
    }

    let language = source_language(project_root, board)?.with_context(|| {
        format!(
            "{} has no Makefile and no C or assembly sources to build.\n  \
             Start a project with `rosco init`, or add a source file here.",
            project_root.display()
        )
    })?;
    let added = init::add_missing_support(board, language, config.project.libc, project_root)?;
    if !added.is_empty() {
        eprintln!(
            "Added what the {board} {} template builds with: {}",
            language.label(),
            added.join(", ")
        );
    }
    Ok(())
}

/// C wins, because a C program may have assembly beside it.
fn source_language(directory: &Path, board: Board) -> Result<Option<ProjectLanguage>> {
    let assembly: &[&str] = match board {
        Board::RoscoM68k => &["asm", "S", "s"],
        Board::Rosco6502 => &["s", "asm"],
    };
    let mut language = None;
    let entries = std::fs::read_dir(directory)
        .with_context(|| format!("could not read {}", directory.display()))?;
    for entry in entries {
        let path = entry?.path();
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("c" | "cpp") => return Ok(Some(ProjectLanguage::C)),
            Some(extension) if assembly.contains(&extension) => {
                language = Some(ProjectLanguage::Asm)
            }
            _ => {}
        }
    }
    Ok(language)
}

/// Where the project is inside a container.
pub fn container_workspace(project_root: &Path, config: &Config) -> Result<String> {
    let name = config.program_name(project_root)?;
    Ok(format!("{CONTAINER_WORKSPACE}/{name}"))
}

struct Runner<'a> {
    project_root: &'a Path,
    config: &'a Config,
    /// Mount point inside the container, when building in Docker.
    workspace: Option<String>,
}

impl<'a> Runner<'a> {
    /// Fails before the first command runs if the toolchain is missing.
    fn prepare(project_root: &'a Path, config: &'a Config) -> Result<Self> {
        let workspace = match config.build.toolchain {
            Toolchain::Docker => {
                docker::ensure_available()?;
                // Without spaces, so Makefiles that use $(CURDIR) work too.
                Some(container_workspace(project_root, config)?)
            }
            Toolchain::Host => {
                ensure_host_toolchain(Needs::of_project(project_root, config))?;
                None
            }
        };
        Ok(Self {
            project_root,
            config,
            workspace,
        })
    }

    fn run(&self, directory: &Path, args: &[String]) -> Result<()> {
        let (program, arguments) = match &self.workspace {
            Some(workspace) => ("docker", self.docker_arguments(workspace, directory, args)),
            None => (self.config.build.program.as_str(), args.to_vec()),
        };

        eprintln!("$ {program} {}", arguments.join(" "));
        let mut command = Command::new(program);
        command.args(&arguments);
        if self.workspace.is_none() {
            command.current_dir(self.project_root.join(directory));
            command.envs(&self.config.build.environment);
        }

        let status = command
            .status()
            .with_context(|| format!("could not start {program}"))?;
        if !status.success() {
            bail!("{program} exited with {status}");
        }
        Ok(())
    }

    fn docker_arguments(&self, workspace: &str, directory: &Path, args: &[String]) -> Vec<String> {
        let mut arguments = vec!["run".to_string(), "--rm".to_string()];
        if let Some(platform) = &self.config.build.docker.platform {
            arguments.extend(["--platform".to_string(), platform.clone()]);
        }
        // Generated files stay on the host and should belong to the user.
        if let Some(user) = docker::host_user() {
            arguments.extend(["--user".to_string(), user]);
        }
        arguments.extend(["--env".to_string(), "HOME=/tmp".to_string()]);
        for (name, value) in &self.config.build.environment {
            arguments.extend(["--env".to_string(), format!("{name}={value}")]);
        }
        arguments.extend([
            "--volume".to_string(),
            format!("{}:{workspace}", docker::volume_source(self.project_root)),
            "--workdir".to_string(),
            container_path(workspace, directory),
            self.config.build.docker.image.clone(),
            self.config.build.program.clone(),
        ]);
        arguments.extend(args.iter().cloned());
        arguments
    }
}

/// Joined with `/`, whatever the host's separator is.
fn container_path(workspace: &str, directory: &Path) -> String {
    let relative = directory
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if relative.is_empty() {
        workspace.to_string()
    } else {
        format!("{workspace}/{relative}")
    }
}

/// Names everything that is missing at once, and what installs it.
pub fn ensure_host_toolchain(needs: Needs) -> Result<()> {
    let missing = toolchain::missing(needs);
    if missing.is_empty() {
        return Ok(());
    }

    let names: Vec<&str> = missing.iter().map(|tool| tool.command).collect();
    let mut message = format!(
        "the {} toolchain is not on PATH: {} {} missing.",
        needs.board,
        names.join(", "),
        if names.len() == 1 { "is" } else { "are" }
    );
    for (index, hint) in toolchain::install_hints(needs).iter().enumerate() {
        let lead = if index == 0 { "Install it" } else { "Or" };
        message.push_str(&format!("\n  {lead} with `{hint}`."));
    }
    message.push_str(
        "\n  Or build in the toolchain image instead, with `rosco build --docker` or \
         `rosco config set build.toolchain docker`.",
    );
    bail!("{message}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Board;
    use std::path::Path;

    fn runner_for(config: &Config, root: &Path) -> Vec<String> {
        let runner = Runner {
            project_root: root,
            config,
            workspace: Some("/workspace/hello".to_string()),
        };
        runner.docker_arguments(
            "/workspace/hello",
            &config.build.working_directory,
            &["all".to_string()],
        )
    }

    #[test]
    fn a_lone_kmain_is_given_its_makefile_and_libraries() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("kmain.c"), "void kmain(void) {}").unwrap();

        add_missing_support(dir.path(), &Config::default()).unwrap();

        assert!(dir.path().join("Makefile").is_file());
        assert!(dir.path().join("software.mk").is_file());
        assert!(dir.path().join("libs/Makefile").is_file());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("kmain.c")).unwrap(),
            "void kmain(void) {}"
        );
    }

    #[test]
    fn a_newlib_project_is_never_given_the_bundled_libraries() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.c"), "int main(void) {}").unwrap();
        let mut config = Config::default();
        config.project.libc = Libc::Newlib;

        add_missing_support(dir.path(), &config).unwrap();

        assert!(dir.path().join("Makefile").is_file());
        assert!(!dir.path().join("libs").exists());
        assert!(!needs_bundled_m68k_libraries(dir.path(), &config));
    }

    #[test]
    fn libraries_kept_elsewhere_are_not_copied_in() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("kmain.c"), "").unwrap();
        std::fs::write(dir.path().join("Makefile"), "").unwrap();
        let mut config = Config::default();
        config
            .build
            .environment
            .insert("ROSCO_M68K_DIR".into(), "../rosco_m68k".into());

        add_missing_support(dir.path(), &config).unwrap();

        assert!(!dir.path().join("libs").exists());
    }

    #[test]
    fn an_empty_directory_is_told_how_to_start() {
        let dir = tempfile::tempdir().unwrap();

        let error = add_missing_support(dir.path(), &Config::default())
            .unwrap_err()
            .to_string();

        assert!(error.contains("rosco init"), "{error}");
        assert!(!dir.path().join("libs").exists());
    }

    #[test]
    fn bundled_m68k_libraries_are_installed_only_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.build.toolchain = Toolchain::Docker;
        assert!(needs_bundled_m68k_libraries(dir.path(), &config));

        config
            .build
            .environment
            .insert("ROSCO_M68K_DIR".into(), "../rosco_m68k".into());
        assert!(!needs_bundled_m68k_libraries(dir.path(), &config));

        config
            .build
            .environment
            .insert("ROSCO_M68K_DIR".into(), String::new());
        assert!(needs_bundled_m68k_libraries(dir.path(), &config));

        let linker_script = dir.path().join(LIBRARY_LINKER_SCRIPT);
        std::fs::create_dir_all(linker_script.parent().unwrap()).unwrap();
        std::fs::write(linker_script, "").unwrap();
        assert!(!needs_bundled_m68k_libraries(dir.path(), &config));
    }

    #[test]
    fn linker_script_path_matches_the_library_install_target() {
        assert_eq!(
            LIBRARY_LINKER_SCRIPT,
            "libs/build/lib/ld/serial/hugerom_rosco_m68k_program.ld"
        );
    }

    #[test]
    fn the_project_keeps_its_directory_name_inside_the_container() {
        let arguments = runner_for(&Config::default(), Path::new("/work/hello"));
        let volume = arguments
            .windows(2)
            .find(|pair| pair[0] == "--volume")
            .expect("the project is mounted");

        assert_eq!(volume[1], "/work/hello:/workspace/hello");
        assert!(arguments.contains(&"/workspace/hello".to_string()));
    }

    #[test]
    fn a_build_directory_is_selected_with_the_containers_own_separator() {
        assert_eq!(
            container_path("/workspace/hello", Path::new(".")),
            "/workspace/hello"
        );
        assert_eq!(
            container_path(
                "/workspace/hello",
                &["firmware", "boot"].iter().collect::<PathBuf>()
            ),
            "/workspace/hello/firmware/boot"
        );
    }

    #[test]
    fn build_variables_reach_the_container() {
        let mut config = Config::default();
        config
            .build
            .environment
            .insert("ROSCO_M68K_DIR".into(), "../rosco_m68k".into());

        let arguments = runner_for(&config, Path::new("/work/hello"));

        assert!(arguments.contains(&"ROSCO_M68K_DIR=../rosco_m68k".to_string()));
    }

    #[test]
    fn an_arm_host_can_ask_for_the_published_platform() {
        let mut config = Config::default();
        config.build.docker.platform = Some("linux/amd64".into());

        let arguments = runner_for(&config, Path::new("/work/hello"));

        assert_eq!(arguments[2], "--platform");
        assert_eq!(arguments[3], "linux/amd64");
    }

    #[test]
    fn a_missing_6502_toolchain_names_what_to_install() {
        // Nothing is asserted about this machine: the message is built from
        // the tool list, and one of the two paths out of it is always offered.
        let mut config = Config::default();
        config.project.board = Board::Rosco6502;
        let needs = Needs::of_project(Path::new("."), &config);
        let message = match ensure_host_toolchain(needs) {
            Ok(()) => return,
            Err(error) => error.to_string(),
        };

        assert!(message.contains("rosco_6502 toolchain"), "{message}");
        assert!(message.contains("--docker"), "{message}");
    }
}
