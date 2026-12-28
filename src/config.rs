//! The settings and their defaults.

mod layers;
mod paths;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::toolchain::Needs;

pub use layers::{Layer, Layers, Origin, flatten, lookup};
pub use paths::{CONFIG_HOME_ENV, DATA_HOME_ENV, GLOBAL_CONFIG_FILE, data_dir, global_config_path};

pub const CONFIG_FILE: &str = "rosco.toml";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub project: ProjectConfig,
    pub build: BuildConfig,
    pub serial: SerialConfig,
    pub upload: UploadConfig,
    pub emulator: EmulatorConfig,
    pub defaults: DefaultsConfig,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    pub board: Board,
    /// `type` in the settings file, which is a keyword here.
    #[serde(rename = "type")]
    pub kind: ProjectKind,
    pub libc: Libc,
    /// Relative to the project root. Defaults to `<directory-name>.bin`, as in
    /// software.mk, or `.rom` for a firmware.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<PathBuf>,
}

/// A program is loaded into RAM by the firmware. A firmware is what the machine
/// starts in, so it goes into ROM and can only be run in the emulator here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectKind {
    #[default]
    Program,
    Firmware,
}

impl fmt::Display for ProjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Program => "program",
            Self::Firmware => "firmware",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ProjectLanguage {
    C,
    Asm,
}

impl ProjectLanguage {
    pub fn label(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Asm => "asm",
        }
    }
}

/// `bundled` is the small set of libraries a project carries in `libs/`.
/// `newlib` is the complete C library that comes with the toolchain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Libc {
    #[default]
    Bundled,
    Newlib,
}

impl fmt::Display for Libc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bundled => "bundled",
            Self::Newlib => "newlib",
        })
    }
}

/// Decides the toolchain, the emulated machine and the upload protocol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
pub enum Board {
    #[default]
    #[serde(rename = "rosco_m68k")]
    #[value(name = "rosco_m68k")]
    RoscoM68k,
    #[serde(rename = "rosco_6502")]
    #[value(name = "rosco_6502")]
    Rosco6502,
}

/// The solderdemon_m68k SDK: C and C++ with newlib, without vasm.
pub const M68K_SDK_IMAGE: &str = "solderdemon/m68k-sdk:latest";

impl Board {
    pub fn docker_image(self) -> &'static str {
        match self {
            Self::RoscoM68k => "solderdemon/rosco_m68k:latest",
            Self::Rosco6502 => "solderdemon/rosco_6502:latest",
        }
    }

    /// The four m68k machines all run the same code.
    pub fn machine(self) -> &'static str {
        match self {
            Self::RoscoM68k => "rosco_m68k_010",
            Self::Rosco6502 => "rosco_6502",
        }
    }

    /// The name the emulator looks for this board's firmware under.
    pub fn rom_file(self) -> &'static str {
        match self {
            Self::RoscoM68k => "rosco_m68k.rom",
            Self::Rosco6502 => "rosco_6502.rom",
        }
    }
}

impl fmt::Display for Board {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::RoscoM68k => "rosco_m68k",
            Self::Rosco6502 => "rosco_6502",
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct BuildConfig {
    pub toolchain: Toolchain,
    pub program: String,
    pub args: Vec<String>,
    pub clean_args: Vec<String>,
    pub working_directory: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub docker: DockerConfig,
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            toolchain: Toolchain::default(),
            program: "make".into(),
            args: vec!["all".into()],
            clean_args: vec!["clean".into()],
            working_directory: PathBuf::from("."),
            environment: BTreeMap::new(),
            docker: DockerConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Toolchain {
    #[default]
    Docker,
    Host,
}

impl fmt::Display for Toolchain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Docker => "docker",
            Self::Host => "host",
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DockerConfig {
    pub image: String,
    /// For example `linux/amd64` on ARM hosts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            image: Board::default().docker_image().into(),
            platform: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SerialConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    pub baud: u32,
    pub read_timeout_ms: u64,
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            port: None,
            baud: 38_400,
            read_timeout_ms: 50,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmulatorConfig {
    pub source: EmulatorSource,
    /// Falls back to `ROSCO_EMULATOR`, then `rosco-emulator` on `PATH`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<PathBuf>,
    pub machine: String,
    /// Defaults to the emulator's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rom_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sd_card: Option<PathBuf>,
    /// In slot order.
    pub cards: Vec<Card>,
    pub args: Vec<String>,
    pub docker: EmulatorDockerConfig,
}

impl Default for EmulatorConfig {
    fn default() -> Self {
        Self {
            source: EmulatorSource::default(),
            program: None,
            machine: Board::default().machine().into(),
            rom_path: None,
            sd_card: None,
            cards: Vec::new(),
            args: Vec::new(),
            docker: EmulatorDockerConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Card {
    /// 32 GPIO pins.
    Gpio,
    /// VGA picture.
    Video,
    /// YM2149 sound.
    Ym2149,
    /// More memory.
    Ram,
    /// PS/2 keyboard and mouse, on the GPIO card.
    Ps2,
}

impl fmt::Display for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The emulator uses the same names.
        f.write_str(match self {
            Self::Gpio => "gpio",
            Self::Video => "video",
            Self::Ym2149 => "ym2149",
            Self::Ram => "ram",
            Self::Ps2 => "ps2",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EmulatorSource {
    #[default]
    Host,
    Docker,
}

impl fmt::Display for EmulatorSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Host => "host",
            Self::Docker => "docker",
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmulatorDockerConfig {
    pub image: String,
    /// For example `linux/amd64` on ARM hosts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

impl Default for EmulatorDockerConfig {
    fn default() -> Self {
        Self {
            image: "solderdemon/rosco-emulator:latest".into(),
            platform: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UploadConfig {
    pub max_retries: u32,
    pub packet_timeout_ms: u64,
    /// Only for the rosco_6502; an m68k binary carries its address itself.
    pub load_address: u32,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            max_retries: 6,
            packet_timeout_ms: 5_000,
            load_address: 0x0800,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultsConfig {
    pub target: Target,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    /// A board attached over UART.
    #[default]
    Hardware,
    /// The rosco emulator.
    Emulator,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Hardware => "hardware",
            Self::Emulator => "emulator",
        })
    }
}

/// Settings with no default, which serializing does not show. Keep in step with
/// the `Option` fields.
pub const OPTIONAL_SETTINGS: &[&str] = &[
    "build.docker.platform",
    "emulator.docker.platform",
    "emulator.program",
    "emulator.rom_path",
    "emulator.sd_card",
    "project.artifact",
    "serial.port",
];

impl Config {
    pub fn load(project_root: &Path) -> Result<Self> {
        Layers::load(project_root)?.config()
    }

    /// The toolchain image of a project that does not name one.
    pub fn default_docker_image(&self, project_root: &Path) -> &'static str {
        if Needs::of_project(project_root, self).sdk_is_enough() {
            M68K_SDK_IMAGE
        } else {
            self.project.board.docker_image()
        }
    }

    pub fn build_directory(&self, project_root: &Path) -> PathBuf {
        // `components` drops the `.` of the default working directory.
        project_root
            .join(&self.build.working_directory)
            .components()
            .collect()
    }

    pub fn artifact_path(&self, project_root: &Path) -> Result<PathBuf> {
        if let Some(path) = &self.project.artifact {
            return Ok(resolve_from(project_root, path));
        }

        let name = self
            .program_name(project_root)
            .context("cannot infer artifact name; set project.artifact in rosco.toml")?;
        let extension = match self.project.kind {
            ProjectKind::Program => "bin",
            ProjectKind::Firmware => "rom",
        };
        Ok(self
            .build_directory(project_root)
            .join(format!("{name}.{extension}")))
    }

    /// What the build names its output after: the directory it runs in, with
    /// `_` for the characters that make and the shell would trip over. The
    /// templates and the SDK's program.mk replace the same ones.
    pub fn program_name(&self, project_root: &Path) -> Result<String> {
        let build_dir = self.build_directory(project_root);
        let name = build_dir
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .context("cannot determine project directory name")?;
        Ok(name.replace([' ', '(', ')', '\'', '&', ';'], "_"))
    }

    pub fn to_value(&self) -> Result<toml::Value> {
        toml::Value::try_from(self).context("could not render the settings as TOML")
    }
}

pub fn resolve_from(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_rosco_m68k_docker_conventions() {
        let config = Config::default();
        let root = Path::new("/work/hello");
        assert_eq!(config.artifact_path(root).unwrap(), root.join("hello.bin"));
        assert_eq!(config.serial.baud, 38_400);
        assert_eq!(config.build.program, "make");
        assert_eq!(config.build.docker.image, "solderdemon/rosco_m68k:latest");
        assert_eq!(config.emulator.machine, "rosco_m68k_010");
        assert!(config.emulator.program.is_none());
        assert_eq!(config.defaults.target, Target::Hardware);
        assert_eq!(config.project.board, Board::RoscoM68k);
        assert_eq!(config.project.kind, ProjectKind::Program);
        assert_eq!(config.build.toolchain, Toolchain::Docker);
        assert_eq!(config.upload.load_address, 0x0800);
    }

    #[test]
    fn a_directory_name_make_cannot_handle_is_changed_for_the_program() {
        let config = Config::default();
        for (directory, program) in [
            ("/My Projects/hello", "hello.bin"),
            ("/work/my game", "my_game.bin"),
            ("/work/game (1)", "game__1_.bin"),
            ("/work/Mike's game", "Mike_s_game.bin"),
            ("/work/моя гра", "моя_гра.bin"),
        ] {
            let root = Path::new(directory);
            assert_eq!(config.artifact_path(root).unwrap(), root.join(program));
        }
    }

    #[test]
    fn a_firmware_project_builds_a_rom_image_rather_than_a_binary() {
        let mut config = Config::default();
        config.project.kind = ProjectKind::Firmware;

        let root = Path::new("/work/hello");
        assert_eq!(config.artifact_path(root).unwrap(), root.join("hello.rom"));
    }

    #[test]
    fn parses_emulator_settings() {
        let config: Config = toml::from_str(
            r#"
                [emulator]
                program = "/opt/rosco/rosco"
                machine = "rosco_6502"
                args = ["-nothrottle"]
            "#,
        )
        .unwrap();

        assert_eq!(
            config.emulator.program.as_deref(),
            Some(Path::new("/opt/rosco/rosco"))
        );
        assert_eq!(config.emulator.machine, "rosco_6502");
        assert_eq!(config.emulator.args, ["-nothrottle"]);
    }

    #[test]
    fn parses_custom_cross_platform_builder() {
        let config: Config = toml::from_str(
            r#"
                [project]
                artifact = "out/program.bin"

                [build]
                program = "mingw32-make"
                args = ["release"]
                working_directory = "firmware"

                [build.docker]
                image = "example/rosco-toolchain:v1"
                platform = "linux/amd64"

                [serial]
                port = "COM4"
            "#,
        )
        .unwrap();

        assert_eq!(config.build.program, "mingw32-make");
        assert_eq!(config.build.clean_args, ["clean"]);
        assert_eq!(config.build.docker.platform.as_deref(), Some("linux/amd64"));
        assert_eq!(config.serial.port.as_deref(), Some("COM4"));
    }

    #[test]
    fn rejects_misspelled_fields() {
        let error = toml::from_str::<Config>("[serial]\nbauds = 38400").unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }

    #[test]
    fn every_optional_setting_is_a_real_one() {
        for key in OPTIONAL_SETTINGS {
            let (section, field) = key.rsplit_once('.').unwrap();
            let source = format!("[{section}]\n{field} = \"x\"\n");
            toml::from_str::<Config>(&source).unwrap_or_else(|error| panic!("{key}: {error}"));
        }
    }
}
