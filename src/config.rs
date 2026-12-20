use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct LensConfig {
    pub project_name: String,
    pub project_root: PathBuf,
    pub output_dir: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
struct RawConfig {
    project_name: Option<String>,
    project_root: Option<PathBuf>,
    output_dir: Option<PathBuf>,
}

impl LensConfig {
    /// A configuration for project `root` writing to `root/target/analysis`,
    /// which it creates.
    #[cfg(test)]
    pub(crate) fn fixture(root: &Path) -> Self {
        let output_dir = root.join("target/analysis");
        std::fs::create_dir_all(&output_dir).expect("fixture output directory");
        Self {
            project_name: "fixture".into(),
            project_root: root.into(),
            output_dir,
        }
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let raw = if let Some(path) = path {
            let path = path
                .canonicalize()
                .with_context(|| format!("could not resolve config path {}", path.display()))?;
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("could not read config {}", path.display()))?;
            toml::from_str::<RawConfig>(&text)
                .with_context(|| format!("could not parse config {}", path.display()))?
        } else {
            RawConfig::default()
        };

        let project_root = absolutize_from(raw.project_root.unwrap_or_else(|| PathBuf::from(".")))?;
        let output_dir = raw
            .output_dir
            .unwrap_or_else(|| PathBuf::from("target/analysis"));
        let output_dir = if output_dir.is_absolute() {
            output_dir
        } else {
            project_root.join(output_dir)
        };

        Ok(Self {
            project_name: raw.project_name.unwrap_or_else(|| {
                project_root
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string()
            }),
            project_root,
            output_dir,
        })
    }
}

fn absolutize_from(path: PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

/// The run store the config file at `path` names (`database = "path"`,
/// relative to the project root like `output_dir`), if it names one.
pub(crate) fn database(path: Option<&Path>) -> Result<Option<PathBuf>> {
    #[derive(Default, Deserialize)]
    struct Store {
        database: Option<PathBuf>,
    }
    let Some(path) = path else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read config {}", path.display()))?;
    let store: Store = toml::from_str(&text)
        .with_context(|| format!("could not parse config {}", path.display()))?;
    let root = LensConfig::load(Some(path))?.project_root;
    Ok(store.database.map(|database| {
        if database.is_absolute() {
            database
        } else {
            root.join(database).components().collect()
        }
    }))
}
