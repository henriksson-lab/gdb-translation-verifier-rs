//! TOML config file loader. See `examples/config.toml` for the schema.
//!
//! Merge semantics:
//! - scalars: CLI overrides config (if CLI flag was given)
//! - vectors (args, skip lists, sync points, name maps): config values come
//!   first, then CLI-supplied values are appended
//! - the `trace` bool is true if either config or CLI sets it

use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub c_bin: Option<PathBuf>,
    pub rust_bin: Option<PathBuf>,
    #[serde(default)]
    pub c_args: Vec<String>,
    #[serde(default)]
    pub rust_args: Vec<String>,

    pub timeout: Option<u64>,
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub trace: bool,
    pub reorder_window: Option<usize>,

    #[serde(default)]
    pub skip_c_funcs: Vec<String>,
    #[serde(default)]
    pub skip_rust_funcs: Vec<String>,
    #[serde(default)]
    pub skip_c_files: Vec<String>,
    #[serde(default)]
    pub skip_rust_files: Vec<String>,

    #[serde(default, rename = "sync")]
    pub sync_points: Vec<SyncSpec>,

    pub entry: Option<EntrySpec>,

    #[serde(default, rename = "name_map")]
    pub name_map: Vec<NameMapSpec>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncSpec {
    pub c: String,
    pub rust: String,
    pub when_c: Option<String>,
    pub when_rust: Option<String>,
    #[serde(default, rename = "return")]
    pub compare_return: bool,
    /// `[["c_name", "rust_name"], ...]`.
    #[serde(default)]
    pub arg_map: Vec<(String, String)>,
    /// `[["c_expr", "rust_expr"], ...]`.
    #[serde(default)]
    pub watch_map: Vec<(String, String)>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntrySpec {
    pub c: String,
    pub rust: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NameMapSpec {
    pub c: String,
    pub rust: String,
}

impl Config {
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
        let cfg = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("parsing {}: {e}", path.display()))?;
        Ok(cfg)
    }
}
