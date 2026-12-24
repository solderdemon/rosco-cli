//! What the toolchain and the emulator images both need from Docker.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::process;

pub enum Probe {
    Ready,
    Missing,
    Refused(String),
}

pub fn ensure_available() -> Result<()> {
    match probe()? {
        Probe::Ready => Ok(()),
        Probe::Missing => bail!("{NO_DOCKER}"),
        Probe::Refused(stderr) => bail!("{}", refusal_message(&stderr)),
    }
}

pub fn probe() -> Result<Probe> {
    let output = Command::new("docker")
        .arg("info")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output();

    match output {
        Ok(output) if output.status.success() => Ok(Probe::Ready),
        Ok(output) => Ok(Probe::Refused(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Probe::Missing),
        Err(error) => Err(error).context("could not run docker"),
    }
}

const NO_DOCKER: &str = "docker is not installed, or is not on PATH.\n  The toolchain runs in a container, so a build needs it: install Docker Desktop or Docker Engine, or build with the compilers on this computer with `rosco build --host`.";

/// Quotes Docker's own words and adds the remedy.
pub fn refusal_message(stderr: &str) -> String {
    let (headline, remedy) = if stderr.contains("permission denied") {
        (
            "docker is installed but this user cannot reach its daemon.",
            "Add yourself to the docker group with `sudo usermod -aG docker $USER`, then log in again.",
        )
    } else {
        (
            "docker is installed but its daemon is not answering.",
            "Start Docker Desktop, or `sudo systemctl start docker` on Linux.",
        )
    };

    format!("{headline}\n  docker: {}\n  {remedy}", complaint(stderr))
}

fn complaint(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    lines
        .iter()
        .find(|line| {
            line.starts_with("ERROR:") || line.contains("connect") || line.contains("denied")
        })
        .or_else(|| lines.first())
        .map(|line| line.trim_start_matches("ERROR:").trim().to_string())
        .unwrap_or_else(|| "docker info failed".to_string())
}

pub fn image_available(image: &str) -> bool {
    process::succeeds(Command::new("docker").args(["image", "inspect", image]))
}

/// Announces the pull, which would otherwise look like a hang.
pub fn ensure_image(image: &str, platform: Option<&str>) -> Result<()> {
    if image_available(image) {
        return Ok(());
    }

    eprintln!("Pulling {image}");
    let mut command = Command::new("docker");
    command.arg("pull");
    if let Some(platform) = platform {
        command.args(["--platform", platform]);
    }
    command.arg(image);
    let status = command
        .status()
        .context("could not run docker to pull the emulator image")?;
    if !status.success() {
        bail!("could not pull {image}; docker exited with {status}");
    }
    Ok(())
}

pub fn remove_container(container: &str) {
    let _ = process::run_silently(Command::new("docker").args(["rm", "--force", container]));
}

/// For files a container writes to belong to the user.
#[cfg(unix)]
pub fn host_user() -> Option<String> {
    Some(format!("{}:{}", unsafe { libc::geteuid() }, unsafe {
        libc::getegid()
    }))
}

#[cfg(not(unix))]
pub fn host_user() -> Option<String> {
    None
}

pub fn volume_source(path: &Path) -> String {
    strip_windows_verbatim_prefix(&path.display().to_string())
}

fn strip_windows_verbatim_prefix(path: &str) -> String {
    if let Some(stripped) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{stripped}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_daemon_is_explained_in_dockers_own_words() {
        let message = refusal_message(
            "failed to connect to the docker API at unix:///home/me/.docker/desktop/docker.sock; \
             check if the path is correct and if the daemon is running\n",
        );

        assert!(message.contains("daemon is not answering"), "{message}");
        assert!(message.contains("docker.sock"), "{message}");
        assert!(message.contains("systemctl start docker"), "{message}");
    }

    #[test]
    fn a_socket_this_user_cannot_open_suggests_the_group_instead() {
        let message = refusal_message(
            "ERROR: permission denied while trying to connect to the Docker daemon socket\n",
        );

        assert!(message.contains("cannot reach its daemon"), "{message}");
        assert!(message.contains("usermod -aG docker"), "{message}");
        assert!(!message.starts_with("ERROR:"), "{message}");
    }

    #[test]
    fn dockers_noise_around_the_complaint_is_dropped() {
        let message = refusal_message(
            "Client:\n Version: 27.0.3\n\nServer:\nERROR: Cannot connect to the Docker daemon.\nerrors pretty printing info\n",
        );

        assert!(
            message.contains("Cannot connect to the Docker daemon."),
            "{message}"
        );
        assert!(!message.contains("pretty printing"), "{message}");
    }

    #[test]
    fn strips_windows_verbatim_drive_prefix() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\savcu\hello"),
            r"C:\Users\savcu\hello"
        );
    }

    #[test]
    fn strips_windows_verbatim_unc_prefix() {
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\server\share\hello"),
            r"\\server\share\hello"
        );
    }

    #[test]
    fn leaves_standard_path_unchanged() {
        assert_eq!(
            volume_source(Path::new(r"C:\Users\savcu\hello")),
            r"C:\Users\savcu\hello"
        );
    }
}
