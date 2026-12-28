//! `rosco debug`: GDB, connected to the machine in the emulator.

use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::build;
use crate::config::{Board, Config, Libc, M68K_SDK_IMAGE, ProjectKind, Toolchain};
use crate::docker;
use crate::emulator::CONTAINER_PREFIX;
use crate::toolchain;

const GDB: &str = "m68k-elf-gdb";

pub struct Debugger {
    project_root: PathBuf,
    sources: PathBuf,
    /// With the program's symbols.
    elf: PathBuf,
    entry: &'static str,
    /// Where the emulator waits for the debugger.
    pub port: u16,
    /// Where the project is in the container that GDB runs in, if it does.
    workspace: Option<String>,
}

impl Debugger {
    pub fn check(config: &Config) -> Result<()> {
        if config.project.board != Board::RoscoM68k {
            bail!("`rosco debug` works with rosco_m68k programs only");
        }
        if config.project.kind != ProjectKind::Program {
            bail!("`rosco debug` works with programs, not with firmware");
        }
        Ok(())
    }

    /// GDB comes from where the compilers do.
    pub fn find(project_root: &Path, config: &Config, somebody_elses: bool) -> Result<Self> {
        let workspace = match config.build.toolchain {
            Toolchain::Docker => Some(build::container_workspace(project_root, config)?),
            Toolchain::Host => None,
        };
        if !somebody_elses {
            if workspace.is_some() {
                docker::ensure_available()?;
                docker::ensure_image(M68K_SDK_IMAGE, None)?;
            } else if !toolchain::available(GDB) {
                bail!(
                    "{GDB} is not on PATH.\n  \
                     Build it with `toolchain/build-gdb.sh` in a checkout of the \
                     solderdemon_m68k SDK, or take it from the SDK's image with \
                     `rosco debug --docker`."
                );
            }
        }
        Ok(Self {
            project_root: project_root.to_path_buf(),
            sources: config.build_directory(project_root),
            elf: PathBuf::new(),
            entry: match config.project.libc {
                Libc::Newlib => "main",
                Libc::Bundled => "kmain",
            },
            port: 0,
            workspace,
        })
    }

    pub fn load(&mut self, artifact: &Path, port: Option<u16>) -> Result<()> {
        self.elf = artifact.with_extension("elf");
        if !self.elf.is_file() {
            bail!(
                "no {} beside the binary; a debugger needs the symbols in it",
                self.elf.display()
            );
        }
        self.port = match port {
            Some(port) => port,
            None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .and_then(|listener| listener.local_addr())
                .context("could not find a free port for the debugger")?
                .port(),
        };
        Ok(())
    }

    pub fn instructions(&self) -> String {
        format!(
            "Waiting for a debugger; the machine starts when it continues.\n  \
             {GDB} {:?} -ex \"target remote 127.0.0.1:{}\"",
            self.elf, self.port
        )
    }

    /// Until the user leaves GDB. `emulator` is the container it runs in.
    pub fn run(&self, emulator: Option<&str>, extra: &[String]) -> Result<()> {
        let mut command = match &self.workspace {
            None => {
                let mut command = Command::new(GDB);
                // Finds the sources of a program that was built in a container.
                command.current_dir(&self.sources);
                command
            }
            Some(workspace) => self.in_container(workspace, emulator),
        };
        command.args(self.gdb_arguments(emulator)?);
        command.args(extra);

        let _signals = SignalsLeftToGdb::start();
        let status = command.status().context("could not start GDB")?;
        if self.workspace.is_some() {
            // It is still there if the terminal was closed.
            docker::remove_container(&container_name());
        }
        if !status.success() {
            bail!("GDB exited with {status}");
        }
        Ok(())
    }

    fn in_container(&self, workspace: &str, emulator: Option<&str>) -> Command {
        use std::io::IsTerminal;

        let mut command = Command::new("docker");
        command.args(["run", "--rm", "--interactive", "--name", &container_name()]);
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            command.arg("--tty");
        }
        match emulator {
            Some(emulator) => command.args(["--network", &format!("container:{emulator}")]),
            // Docker Desktop's host network is that of its virtual machine.
            None if cfg!(target_os = "linux") => command.args(["--network", "host"]),
            None => &mut command,
        };
        command.args(["--env", "HOME=/tmp", "--env", "TERM=xterm-256color"]);
        command.args([
            "--volume",
            &format!(
                "{}:{workspace}:ro",
                docker::volume_source(&self.project_root)
            ),
            "--workdir",
            workspace,
            M68K_SDK_IMAGE,
            GDB,
        ]);
        command
    }

    fn gdb_arguments(&self, emulator: Option<&str>) -> Result<Vec<String>> {
        let (elf, host) = match &self.workspace {
            None => (self.elf.display().to_string(), "127.0.0.1"),
            Some(workspace) => {
                let inside = self
                    .elf
                    .strip_prefix(&self.project_root)
                    .context("the program is outside the project")?;
                let parts: Vec<_> = inside.iter().map(|part| part.to_string_lossy()).collect();
                let direct = emulator.is_some() || cfg!(target_os = "linux");
                (
                    format!("{workspace}/{}", parts.join("/")),
                    if direct {
                        "127.0.0.1"
                    } else {
                        "host.docker.internal"
                    },
                )
            }
        };
        let mut arguments = vec!["-q".to_string(), elf];
        for command in [
            // Leaving GDB ends the session, so there is nothing to confirm.
            "set confirm off".to_string(),
            format!("target remote {host}:{}", self.port),
            format!("tbreak {}", self.entry),
            "continue".to_string(),
        ] {
            arguments.extend(["-ex".to_string(), command]);
        }
        Ok(arguments)
    }
}

fn container_name() -> String {
    format!("{CONTAINER_PREFIX}{}-gdb", std::process::id())
}

/// Signals that reach every program in the terminal, and that GDB acts on:
/// Ctrl-C stops the program, and a closed terminal ends GDB. This process has
/// to outlive it, to stop the emulator.
struct SignalsLeftToGdb {
    #[cfg(unix)]
    before: [(libc::c_int, libc::sighandler_t); 3],
}

impl SignalsLeftToGdb {
    /// With a handler rather than SIG_IGN, which GDB would inherit.
    #[cfg(unix)]
    fn start() -> Self {
        extern "C" fn nothing(_: libc::c_int) {}
        let handler = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
        Self {
            before: [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP]
                .map(|signal| (signal, unsafe { libc::signal(signal, handler) })),
        }
    }

    #[cfg(not(unix))]
    fn start() -> Self {
        Self {}
    }
}

#[cfg(unix)]
impl Drop for SignalsLeftToGdb {
    fn drop(&mut self) {
        for (signal, handler) in self.before {
            unsafe { libc::signal(signal, handler) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn debugger(workspace: Option<&str>) -> Debugger {
        Debugger {
            project_root: "/home/me/my game".into(),
            sources: "/home/me/my game".into(),
            elf: Path::new("/home/me/my game").join("build/debug/my_game.elf"),
            entry: "main",
            port: 4321,
            workspace: workspace.map(str::to_string),
        }
    }

    #[test]
    fn gdb_on_this_computer_stops_at_main() {
        let arguments = debugger(None).gdb_arguments(None).unwrap();

        assert!(arguments[1].ends_with("my_game.elf"), "{arguments:?}");
        assert!(arguments.contains(&"target remote 127.0.0.1:4321".to_string()));
        assert!(arguments.contains(&"tbreak main".to_string()));
        assert_eq!(arguments.last().unwrap(), "continue");
    }

    #[test]
    fn gdb_in_a_container_is_given_the_programs_path_there() {
        let debugger = debugger(Some("/workspace/my_game"));
        let arguments = debugger.gdb_arguments(Some("rosco-cli-1-2")).unwrap();

        assert_eq!(arguments[1], "/workspace/my_game/build/debug/my_game.elf");
        // It shares the emulator's network.
        assert!(arguments.contains(&"target remote 127.0.0.1:4321".to_string()));
    }

    #[test]
    fn only_rosco_m68k_programs_can_be_debugged() {
        let mut config = Config::default();
        assert!(Debugger::check(&config).is_ok());

        config.project.kind = ProjectKind::Firmware;
        assert!(Debugger::check(&config).is_err());

        config.project.kind = ProjectKind::Program;
        config.project.board = Board::Rosco6502;
        assert!(Debugger::check(&config).is_err());
    }
}
