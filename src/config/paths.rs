use std::path::PathBuf;

use anyhow::{Context, Result};

pub const GLOBAL_CONFIG_FILE: &str = "config.toml";
pub const CONFIG_HOME_ENV: &str = "ROSCO_CONFIG_HOME";
pub const DATA_HOME_ENV: &str = "ROSCO_DATA_HOME";

pub fn global_config_path() -> Result<PathBuf> {
    if let Some(dir) = non_empty_var(CONFIG_HOME_ENV) {
        return Ok(PathBuf::from(dir).join(GLOBAL_CONFIG_FILE));
    }

    let dir = if cfg!(windows) {
        PathBuf::from(non_empty_var("APPDATA").context(
            "could not locate the settings directory; APPDATA is unset. \
             Set ROSCO_CONFIG_HOME to choose one.",
        )?)
    } else if let Some(base) = non_empty_var("XDG_CONFIG_HOME") {
        PathBuf::from(base)
    } else {
        PathBuf::from(non_empty_var("HOME").context(
            "could not locate the settings directory; HOME is unset. \
             Set ROSCO_CONFIG_HOME to choose one.",
        )?)
        .join(".config")
    };

    Ok(dir.join("rosco").join(GLOBAL_CONFIG_FILE))
}

/// For what is too large for a settings file, such as an emulator built here.
pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = non_empty_var(DATA_HOME_ENV) {
        return Ok(PathBuf::from(dir));
    }

    let dir = if cfg!(windows) {
        PathBuf::from(non_empty_var("LOCALAPPDATA").context(
            "could not locate a directory to install into; LOCALAPPDATA is unset. \
             Set ROSCO_DATA_HOME to choose one.",
        )?)
    } else if let Some(base) = non_empty_var("XDG_DATA_HOME") {
        PathBuf::from(base)
    } else {
        PathBuf::from(non_empty_var("HOME").context(
            "could not locate a directory to install into; HOME is unset. \
             Set ROSCO_DATA_HOME to choose one.",
        )?)
        .join(".local")
        .join("share")
    };

    Ok(dir.join("rosco"))
}

fn non_empty_var(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}
