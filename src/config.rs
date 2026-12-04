//! Configuration (`$XDG_CONFIG_HOME/fileshred/config.json`).
//!
//! fileshred only reads its configuration. `schema_version` 2 is current;
//! files without `schema_version` are version 1 and are migrated in memory.
//! Newer versions are refused instead of guessed at.

use crate::wipe::Pattern;
use anyhow::{bail, Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_SCHEMA_VERSION: u32 = 2;
pub const MAX_PASSES: u32 = 35;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HddOverwrite {
    #[serde(default = "default_passes")]
    pub passes: u32,
    #[serde(default)]
    pub pattern: Pattern,
}

impl Default for HddOverwrite {
    fn default() -> Self {
        Self {
            passes: default_passes(),
            pattern: Pattern::Cycle,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    /// Passes and pattern used whenever fileshred overwrites (HDD by
    /// default; also with `--force` on other storage).
    #[serde(default)]
    pub hdd_overwrite: HddOverwrite,
    /// Refuse a `delete` naming more files than this (guards against an
    /// unintended glob expansion).
    #[serde(default = "default_max_batch")]
    pub max_batch_files: usize,
}

fn default_passes() -> u32 {
    3
}

fn default_max_batch() -> usize {
    256
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            hdd_overwrite: HddOverwrite::default(),
            max_batch_files: default_max_batch(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Loaded {
    pub config: Config,
    pub path: Option<PathBuf>,
    /// Version found on disk before migration.
    pub file_schema_version: Option<u32>,
    pub notes: Vec<String>,
}

pub fn default_path() -> Option<PathBuf> {
    ProjectDirs::from("dev", "r3dg0d", "fileshred").map(|d| d.config_dir().join("config.json"))
}

/// Parse and migrate config text.
pub fn parse(text: &str) -> Result<(Config, u32, Vec<String>)> {
    let mut v: serde_json::Value =
        serde_json::from_str(text).context("config is not valid JSON")?;
    let obj = v.as_object_mut().context("config must be a JSON object")?;
    let ver = match obj.get("schema_version") {
        None => 1,
        Some(x) => x.as_u64().context("schema_version must be an integer")? as u32,
    };
    let mut notes = Vec::new();
    if ver > CONFIG_SCHEMA_VERSION {
        bail!(
            "config schema_version {ver} is newer than this fileshred supports ({CONFIG_SCHEMA_VERSION}); upgrade fileshred"
        );
    }
    if ver == 1 {
        // v1: { overwrite_passes, prefer_shred }
        let passes = obj.remove("overwrite_passes");
        if obj.remove("prefer_shred").is_some() {
            notes.push("prefer_shred (config v1) is obsolete and ignored".into());
        }
        if let Some(k) = obj.keys().next() {
            bail!("unknown config key in schema_version 1 file: {k}");
        }
        let mut hdd = serde_json::Map::new();
        if let Some(p) = passes {
            hdd.insert("passes".into(), p);
        }
        obj.insert("hdd_overwrite".into(), hdd.into());
        notes.push(
            "migrated config from schema_version 1 (in memory; the file is not rewritten)".into(),
        );
    }
    obj.insert("schema_version".into(), CONFIG_SCHEMA_VERSION.into());
    let cfg: Config = serde_json::from_value(v).context("invalid config")?;
    if cfg.hdd_overwrite.passes == 0 || cfg.hdd_overwrite.passes > MAX_PASSES {
        bail!(
            "hdd_overwrite.passes must be between 1 and {MAX_PASSES} (got {})",
            cfg.hdd_overwrite.passes
        );
    }
    if cfg.max_batch_files == 0 {
        bail!("max_batch_files must be at least 1");
    }
    Ok((cfg, ver, notes))
}

impl Config {
    pub fn load(explicit: Option<&Path>) -> Result<Loaded> {
        let path = match explicit {
            Some(p) => Some(p.to_path_buf()),
            None => default_path().filter(|p| p.exists()),
        };
        let Some(path) = path else {
            return Ok(Loaded {
                config: Config::default(),
                path: None,
                file_schema_version: None,
                notes: Vec::new(),
            });
        };
        let text =
            fs::read_to_string(&path).with_context(|| format!("read config {}", path.display()))?;
        let (config, ver, notes) =
            parse(&text).with_context(|| format!("config {}", path.display()))?;
        Ok(Loaded {
            config,
            path: Some(path),
            file_schema_version: Some(ver),
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_is_migrated() {
        let (c, v, notes) = parse(r#"{"overwrite_passes": 7, "prefer_shred": true}"#).unwrap();
        assert_eq!(v, 1);
        assert_eq!(c.hdd_overwrite.passes, 7);
        assert_eq!(c.hdd_overwrite.pattern, Pattern::Cycle);
        assert_eq!(c.schema_version, 2);
        assert!(notes.iter().any(|n| n.contains("prefer_shred")));
        let (c, _, _) = parse("{}").unwrap();
        assert_eq!(c, Config::default());
    }

    #[test]
    fn v2_parses_pattern() {
        let (c, v, _) = parse(
            r#"{"schema_version":2,"hdd_overwrite":{"passes":1,"pattern":"random-then-zero"},"max_batch_files":10}"#,
        )
        .unwrap();
        assert_eq!(v, 2);
        assert_eq!(c.hdd_overwrite.pattern, Pattern::RandomThenZero);
        assert_eq!(c.max_batch_files, 10);
    }

    #[test]
    fn invalid_configs_are_refused() {
        assert!(parse(r#"{"schema_version":3}"#)
            .unwrap_err()
            .to_string()
            .contains("newer"));
        assert!(parse(r#"{"schema_version":2,"hdd_overwrite":{"passes":0}}"#).is_err());
        assert!(parse(r#"{"schema_version":2,"hdd_overwrite":{"passes":99}}"#).is_err());
        assert!(parse(r#"{"schema_version":2,"hdd_overwrite":{"pattern":"gutmann"}}"#).is_err());
        assert!(parse(r#"{"schema_version":2,"typo":1}"#).is_err());
        assert!(parse(r#"{"surprise":1}"#).is_err());
        assert!(parse("[]").is_err());
    }
}
