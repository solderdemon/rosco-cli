//! Folds the settings files together, and knows which of them set what.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::{Board, CONFIG_FILE, Config, global_config_path};

#[derive(Clone, Debug)]
pub struct Layer {
    pub path: PathBuf,
    pub table: toml::Table,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Default,
    Global,
    Project,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Default => "default",
            Self::Global => "global",
            Self::Project => "project",
        })
    }
}

/// Lowest precedence first.
#[derive(Clone, Debug, Default)]
pub struct Layers {
    pub global_path: Option<PathBuf>,
    pub project_path: Option<PathBuf>,
    pub global: Option<Layer>,
    pub project: Option<Layer>,
}

impl Layers {
    pub fn load(project_root: &Path) -> Result<Self> {
        // There may be no home directory.
        Self::load_from(global_config_path().ok().as_deref(), Some(project_root))
    }

    pub fn load_from(global_path: Option<&Path>, project_root: Option<&Path>) -> Result<Self> {
        let project_path = project_root.map(|root| root.join(CONFIG_FILE));
        Ok(Self {
            global: global_path.map(read_layer).transpose()?.flatten(),
            project: project_path
                .as_deref()
                .map(read_layer)
                .transpose()?
                .flatten(),
            global_path: global_path.map(Path::to_path_buf),
            project_path,
        })
    }

    pub fn config(&self) -> Result<Config> {
        let mut files = toml::Table::new();
        for layer in [self.global.as_ref(), self.project.as_ref()]
            .into_iter()
            .flatten()
        {
            merge_tables(&mut files, layer.table.clone());
        }

        // The board's defaults go underneath both files.
        let mut merged = board_defaults(board_in(&files));
        merge_tables(&mut merged, files);
        let mut config: Config = toml::Value::Table(merged)
            .try_into()
            .context("could not combine the settings files")?;
        if self.origin("build.docker.image") == Origin::Default {
            let root = self.project_path.as_deref().and_then(Path::parent);
            config.build.docker.image = config
                .default_docker_image(root.unwrap_or(Path::new(".")))
                .into();
        }
        Ok(config)
    }

    pub fn origin(&self, key: &str) -> Origin {
        let has = |layer: &Option<Layer>| {
            layer
                .as_ref()
                .is_some_and(|layer| lookup(&layer.table, key).is_some())
        };
        if has(&self.project) {
            Origin::Project
        } else if has(&self.global) {
            Origin::Global
        } else {
            Origin::Default
        }
    }
}

fn board_defaults(board: Board) -> toml::Table {
    let mut table = toml::Table::new();
    table.insert(
        "emulator".into(),
        toml::Value::Table(toml::Table::from_iter([(
            "machine".to_string(),
            toml::Value::from(board.machine()),
        )])),
    );
    table
}

/// A misspelled board is left for the schema to report.
fn board_in(table: &toml::Table) -> Board {
    lookup(table, "project.board")
        .and_then(|value| value.clone().try_into().ok())
        .unwrap_or_default()
}

fn read_layer(path: &Path) -> Result<Option<Layer>> {
    if !path.exists() {
        return Ok(None);
    }

    let source =
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    // The schema first, because its errors name the line and the field.
    toml::from_str::<Config>(&source).with_context(|| format!("invalid {}", path.display()))?;
    let table = toml::from_str(&source).with_context(|| format!("invalid {}", path.display()))?;
    Ok(Some(Layer {
        path: path.to_path_buf(),
        table,
    }))
}

/// Tables merge key by key; anything else is replaced, arrays included.
fn merge_tables(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(incoming)) => {
                merge_tables(existing, incoming);
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

pub fn lookup<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let mut parts = key.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

pub fn flatten(value: &toml::Value) -> Vec<(String, toml::Value)> {
    let mut leaves = Vec::new();
    walk(String::new(), value, &mut leaves);
    leaves
}

fn walk(prefix: String, value: &toml::Value, leaves: &mut Vec<(String, toml::Value)>) {
    match value {
        toml::Value::Table(table) => {
            for (key, child) in table {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                walk(path, child, leaves);
            }
        }
        leaf => leaves.push((prefix, leaf.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{GLOBAL_CONFIG_FILE, Target};

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn a_6502_project_gets_its_own_toolchain_image_and_machine() {
        let project = tempfile::tempdir().unwrap();
        write(
            &project.path().join(CONFIG_FILE),
            "[project]\nboard = \"rosco_6502\"\n",
        );

        let layers = Layers::load_from(None, Some(project.path())).unwrap();
        let config = layers.config().unwrap();

        assert_eq!(config.project.board, Board::Rosco6502);
        assert_eq!(config.build.docker.image, "solderdemon/rosco_6502:latest");
        assert_eq!(config.emulator.machine, "rosco_6502");
        // They came with the board rather than from a file, and say so.
        assert_eq!(layers.origin("build.docker.image"), Origin::Default);
    }

    #[test]
    fn only_what_the_sdk_can_build_gets_the_sdk_image() {
        const SDK: &str = "solderdemon/m68k-sdk:latest";
        const OLD: &str = "solderdemon/rosco_m68k:latest";
        const NEWLIB: &str = "[project]\nlibc = \"newlib\"\n";
        for (settings, source, image) in [
            (NEWLIB, "main.c", SDK),
            (NEWLIB, "fast.asm", OLD),
            ("[project]\nlibc = \"bundled\"\n", "kmain.c", OLD),
            ("", "kmain.c", OLD),
            (
                "[project]\nlibc = \"newlib\"\ntype = \"firmware\"\n",
                "main.c",
                OLD,
            ),
            (
                "[project]\nlibc = \"newlib\"\n[build.docker]\nimage = \"mine\"\n",
                "main.c",
                "mine",
            ),
        ] {
            let project = tempfile::tempdir().unwrap();
            write(&project.path().join(CONFIG_FILE), settings);
            write(&project.path().join(source), "");

            let layers = Layers::load_from(None, Some(project.path())).unwrap();

            assert_eq!(
                layers.config().unwrap().build.docker.image,
                image,
                "{settings}{source}"
            );
        }
    }

    #[test]
    fn what_a_board_brings_is_still_only_a_default() {
        let project = tempfile::tempdir().unwrap();
        write(
            &project.path().join(CONFIG_FILE),
            "[project]\nboard = \"rosco_6502\"\n\n[emulator]\nmachine = \"rosco_6502_dev\"\n",
        );

        let config = Layers::load_from(None, Some(project.path()))
            .unwrap()
            .config()
            .unwrap();

        assert_eq!(config.emulator.machine, "rosco_6502_dev");
    }

    #[test]
    fn a_board_the_settings_do_not_name_is_left_to_the_schema_to_reject() {
        let project = tempfile::tempdir().unwrap();
        write(
            &project.path().join(CONFIG_FILE),
            "[project]\nboard = \"rosco_z80\"\n",
        );

        let error = Layers::load_from(None, Some(project.path()))
            .unwrap_err()
            .to_string();

        assert!(error.contains("rosco.toml"), "{error}");
    }

    #[test]
    fn the_project_overrides_the_user_but_keeps_its_other_settings() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let global = home.path().join(GLOBAL_CONFIG_FILE);
        write(
            &global,
            "[serial]\nport = \"/dev/ttyUSB0\"\nbaud = 9600\n\n[defaults]\ntarget = \"emulator\"\n",
        );
        write(
            &project.path().join(CONFIG_FILE),
            "[serial]\nport = \"COM3\"\n",
        );

        let layers = Layers::load_from(Some(&global), Some(project.path())).unwrap();
        let config = layers.config().unwrap();

        assert_eq!(config.serial.port.as_deref(), Some("COM3"));
        // Untouched by the project file, so the user's value survives.
        assert_eq!(config.serial.baud, 9_600);
        assert_eq!(config.defaults.target, Target::Emulator);
        assert_eq!(config.serial.read_timeout_ms, 50);

        assert_eq!(layers.origin("serial.port"), Origin::Project);
        assert_eq!(layers.origin("serial.baud"), Origin::Global);
        assert_eq!(layers.origin("serial.read_timeout_ms"), Origin::Default);
    }

    #[test]
    fn user_settings_apply_when_the_project_has_no_file() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let global = home.path().join(GLOBAL_CONFIG_FILE);
        write(&global, "[emulator]\nmachine = \"rosco_6502\"\n");

        let config = Layers::load_from(Some(&global), Some(project.path()))
            .unwrap()
            .config()
            .unwrap();

        assert_eq!(config.emulator.machine, "rosco_6502");
    }

    #[test]
    fn a_broken_settings_file_names_itself() {
        let home = tempfile::tempdir().unwrap();
        let global = home.path().join(GLOBAL_CONFIG_FILE);
        write(&global, "[serial]\nbauds = 38400\n");

        let error = Layers::load_from(Some(&global), None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(GLOBAL_CONFIG_FILE), "{message}");
        assert!(message.contains("unknown field"), "{message}");
    }

    #[test]
    fn flattening_produces_the_dotted_keys_used_by_the_config_command() {
        let value = Config::default().to_value().unwrap();
        let keys: Vec<_> = flatten(&value).into_iter().map(|(key, _)| key).collect();

        assert!(keys.contains(&"serial.baud".to_string()));
        assert!(keys.contains(&"build.docker.image".to_string()));
        assert!(keys.contains(&"defaults.target".to_string()));
        // Unset optional settings have nothing to show.
        assert!(!keys.contains(&"serial.port".to_string()));
    }
}
