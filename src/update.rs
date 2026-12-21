//! `rosco update`: replace this binary with the latest release.
//!
//! The release's own installer does the work, so an update lands exactly as a
//! fresh install would, with no second copy of the download logic here.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

const RELEASES: &str = "https://github.com/solderdemon/rosco-cli/releases/latest/download";

#[cfg(windows)]
const INSTALLER: &str = "rosco-cli-installer.ps1";
#[cfg(not(windows))]
const INSTALLER: &str = "rosco-cli-installer.sh";

/// How each installer spells the version it installs.
#[cfg(windows)]
const VERSION_LINE: (&str, char) = ("$app_version = '", '\'');
#[cfg(not(windows))]
const VERSION_LINE: (&str, char) = ("APP_VERSION=\"", '"');

pub fn run() -> Result<()> {
    let exe = installed_path().context("cannot tell where rosco is installed")?;
    let root = install_root(&exe)?;

    let script = download(&format!("{RELEASES}/{INSTALLER}"))?;
    let latest = installer_version(&script).context("the latest installer names no version")?;
    let current = env!("CARGO_PKG_VERSION");
    if parse_version(latest)? <= parse_version(current)? {
        eprintln!("rosco {current} is up to date");
        return Ok(());
    }

    eprintln!("Updating rosco {current} to {latest}");
    install(&script, root, &exe)?;
    eprintln!("Updated to rosco {latest}");
    Ok(())
}

/// The file to replace, which behind a symlink is not the path that was run.
#[cfg(not(windows))]
fn installed_path() -> std::io::Result<PathBuf> {
    std::env::current_exe().and_then(fs::canonicalize)
}

/// Left as Windows reports it: `canonicalize` would yield a `\\?\` path,
/// which PowerShell does not accept.
#[cfg(windows)]
fn installed_path() -> std::io::Result<PathBuf> {
    std::env::current_exe()
}

/// The installer writes to `<root>/bin`, so only a binary in a `bin`
/// directory can be replaced where it is.
fn install_root(exe: &Path) -> Result<&Path> {
    exe.parent()
        .filter(|dir| dir.file_name().is_some_and(|name| name == "bin"))
        .and_then(Path::parent)
        .with_context(|| {
            format!(
                "{} is not an installed copy, so `rosco update` leaves it alone",
                exe.display()
            )
        })
}

/// `curl`, which Windows and macOS ship, or else `wget`, which is what some
/// Linux distributions have instead.
fn download(url: &str) -> Result<String> {
    let curl: &[&str] = &["--proto", "=https", "--tlsv1.2", "-LsSf", url];
    for (program, args) in [("curl", curl), ("wget", &["-qO-", url])] {
        let output = match Command::new(program)
            .args(args)
            .stderr(Stdio::inherit())
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("cannot run {program}")),
        };
        if !output.status.success() {
            bail!("cannot download {url}");
        }
        return String::from_utf8(output.stdout).context("the installer is not text");
    }
    bail!("`rosco update` needs curl or wget, and neither was found")
}

fn installer_version(script: &str) -> Option<&str> {
    let (prefix, quote) = VERSION_LINE;
    script
        .lines()
        .find_map(|line| line.trim().strip_prefix(prefix))
        .and_then(|rest| rest.split(quote).next())
}

fn parse_version(version: &str) -> Result<(u64, u64, u64)> {
    let mut parts = version.split('.').map(str::parse);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) => Ok((major, minor, patch)),
        _ => bail!("not a release version: {version}"),
    }
}

/// Point the installer at the running copy and leave `PATH` as it is.
fn configure<'a>(command: &'a mut Command, root: &Path) -> &'a mut Command {
    command
        .env("ROSCO_CLI_INSTALL_DIR", root)
        .env("ROSCO_CLI_NO_MODIFY_PATH", "1")
}

#[cfg(not(windows))]
fn install(script: &str, root: &Path, _exe: &Path) -> Result<()> {
    let mut child = configure(&mut Command::new("sh"), root)
        .stdin(Stdio::piped())
        .spawn()
        .context("cannot run sh")?;
    // Dropping the pipe after the write is what tells `sh` the script ended.
    child
        .stdin
        .take()
        .context("sh has no input")?
        .write_all(script.as_bytes())?;
    if !child.wait()?.success() {
        bail!("the installer failed");
    }
    Ok(())
}

#[cfg(windows)]
fn install(script: &str, root: &Path, exe: &Path) -> Result<()> {
    // Windows will not overwrite a running program but will let it be
    // renamed. The renamed file is removed by the next update.
    let old = exe.with_extension("exe.old");
    let _ = fs::remove_file(&old);
    let file = std::env::temp_dir().join(format!("rosco-update-{}.ps1", std::process::id()));
    fs::File::create(&file)?.write_all(script.as_bytes())?;
    fs::rename(exe, &old).with_context(|| format!("cannot move {}", exe.display()))?;

    // Under PowerShell 7 this variable names modules that Windows PowerShell
    // cannot load, and the installer needs its own.
    let status = configure(&mut Command::new("powershell"), root)
        .env_remove("PSModulePath")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&file)
        .status();
    let _ = fs::remove_file(&file);

    if !status.is_ok_and(|status| status.success()) || !exe.is_file() {
        fs::rename(&old, exe).context("cannot put the previous version back")?;
        bail!("the installer failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_the_installer_carries() {
        let (prefix, quote) = VERSION_LINE;
        let script = format!("# comment\n{prefix}1.2.3{quote}\n");
        assert_eq!(installer_version(&script), Some("1.2.3"));
        assert_eq!(installer_version("echo hello"), None);
    }

    #[test]
    fn compares_versions_by_number() {
        assert!(parse_version("0.10.0").unwrap() > parse_version("0.9.1").unwrap());
        assert!(parse_version("1.0").is_err());
    }

    #[test]
    fn only_replaces_an_installed_copy() {
        let root = install_root(Path::new("/home/a/.cargo/bin/rosco")).unwrap();
        assert_eq!(root, Path::new("/home/a/.cargo"));
        assert!(install_root(Path::new("/src/target/debug/rosco")).is_err());
    }
}
