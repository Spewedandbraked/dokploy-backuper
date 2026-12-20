use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{RetentionPolicy, SourceOverride};

pub const ENV_BASE_URL: &str = "DOKPLOY_BACKUPER_BASE_URL";
pub const ENV_API_KEY: &str = "DOKPLOY_BACKUPER_API_KEY";
pub const ENV_INSECURE_TLS: &str = "DOKPLOY_BACKUPER_INSECURE_TLS";
pub const ENV_STORAGE_ROOT: &str = "DOKPLOY_BACKUPER_STORAGE_ROOT";

/// Which fields were overridden by environment variables (kept out of config.toml on save).
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvOverrides {
    pub base_url: bool,
    pub api_key: bool,
    pub insecure_tls: bool,
    pub storage_root: bool,
}

impl EnvOverrides {
    pub fn any(&self) -> bool {
        self.base_url || self.api_key || self.insecure_tls || self.storage_root
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub storage: StorageConfig,
    pub scheduler: SchedulerConfig,
    pub defaults: DefaultsConfig,
    pub apps: BTreeMap<String, SourceOverride>,
    #[serde(skip)]
    pub env_overrides: EnvOverrides,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            storage: StorageConfig::default(),
            scheduler: SchedulerConfig::default(),
            defaults: DefaultsConfig::default(),
            apps: BTreeMap::new(),
            env_overrides: EnvOverrides::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// Dokploy base URL, e.g. `https://dokploy.example.com`.
    pub base_url: String,
    /// Dokploy API key (`x-api-key`).
    pub api_key: String,
    /// Skip TLS certificate verification (self-signed setups).
    pub insecure_tls: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            api_key: String::new(),
            insecure_tls: false,
        }
    }
}

impl ServerConfig {
    pub fn is_configured(&self) -> bool {
        !self.base_url.trim().is_empty() && !self.api_key.trim().is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Local root directory where backups are mirrored.
    pub root: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            root: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SchedulerConfig {
    /// How often the scheduler evaluates due sources (seconds).
    pub tick_seconds: u64,
    /// How often to re-discover sources from Dokploy (minutes).
    pub rediscover_minutes: u64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            tick_seconds: 30,
            rediscover_minutes: 30,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultsConfig {
    /// Default cron schedule for sources without an override (5-field cron).
    pub schedule: DefaultSchedule,
    pub retention: RetentionPolicy,
}

impl Default for DefaultsConfig {
    fn default() -> Self {
        Self {
            schedule: DefaultSchedule::default(),
            retention: RetentionPolicy::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultSchedule {
    pub cron: String,
}

impl Default for DefaultSchedule {
    fn default() -> Self {
        Self {
            cron: "0 3 * * *".to_string(),
        }
    }
}

impl Config {
    pub fn config_dir() -> Result<PathBuf> {
        let dir = dirs::config_dir()
            .context("cannot determine OS config directory")?
            .join("dokploy-backuper");
        Ok(dir)
    }

    pub fn default_path() -> Result<PathBuf> {
        Ok(Self::config_dir()?.join("config.toml"))
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            let mut cfg = Config::default();
            cfg.save(path)?;
            cfg.apply_env();
            return Ok(cfg);
        }
        let mut cfg = Self::load_raw(path)?;
        cfg.apply_env();
        Ok(cfg)
    }

    /// Load exactly what is on disk, ignoring environment overrides.
    fn load_raw(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let cfg: Config = toml::from_str(&text)
            .with_context(|| format!("parsing config {}", path.display()))?;
        Ok(cfg)
    }

    /// Apply `DOKPLOY_BACKUPER_*` environment variables on top of the file config.
    pub fn apply_env(&mut self) {
        if let Some(v) = env_non_empty(ENV_BASE_URL) {
            self.server.base_url = v;
            self.env_overrides.base_url = true;
        }
        if let Some(v) = env_non_empty(ENV_API_KEY) {
            self.server.api_key = v;
            self.env_overrides.api_key = true;
        }
        if let Some(v) = env_non_empty(ENV_INSECURE_TLS) {
            self.server.insecure_tls = parse_env_bool(&v);
            self.env_overrides.insecure_tls = true;
        }
        if let Some(v) = env_non_empty(ENV_STORAGE_ROOT) {
            self.storage.root = v;
            self.env_overrides.storage_root = true;
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut out = self.clone();
        if out.env_overrides.any() {
            // Values supplied through the environment must not leak into config.toml.
            let raw = Self::load_raw(path).unwrap_or_default();
            let eo = out.env_overrides;
            if eo.base_url {
                out.server.base_url = raw.server.base_url;
            }
            if eo.api_key {
                out.server.api_key = raw.server.api_key;
            }
            if eo.insecure_tls {
                out.server.insecure_tls = raw.server.insecure_tls;
            }
            if eo.storage_root {
                out.storage.root = raw.storage.root;
            }
        }
        out.env_overrides = EnvOverrides::default();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(&out).context("serializing config")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }

    pub fn state_path(config_path: &Path) -> PathBuf {
        config_path
            .parent()
            .map(|p| p.join("state.json"))
            .unwrap_or_else(|| PathBuf::from("state.json"))
    }

    pub fn storage_root(&self) -> Result<PathBuf> {
        let root = self.storage.root.trim();
        if root.is_empty() {
            bail!("storage.root is not configured");
        }
        Ok(PathBuf::from(root))
    }

    pub fn effective_override(&self, key: &str) -> SourceOverride {
        self.apps.get(key).cloned().unwrap_or_default()
    }

    pub fn effective_schedule(&self, key: &str) -> String {
        self.apps
            .get(key)
            .and_then(|o| o.schedule.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.defaults.schedule.cron.clone())
    }

    pub fn effective_retention(&self, key: &str) -> RetentionPolicy {
        let ovr = self
            .apps
            .get(key)
            .map(|o| o.retention.clone())
            .unwrap_or_default();
        ovr.apply(&self.defaults.retention)
    }

    pub fn effective_enabled(&self, key: &str, default_enabled: bool) -> bool {
        self.apps
            .get(key)
            .and_then(|o| o.enabled)
            .unwrap_or(default_enabled)
    }
}

/// Set or clear a field in an app override, pruning the entry when it becomes empty.
pub fn update_app_override<F>(cfg: &mut Config, key: &str, f: F)
where
    F: FnOnce(&mut SourceOverride),
{
    let entry = cfg.apps.entry(key.to_string()).or_default();
    f(entry);
    if entry.is_empty() {
        cfg.apps.remove(key);
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_env_bool(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_bools() {
        for t in ["1", "true", "TRUE", "yes", " on "] {
            assert!(parse_env_bool(t), "{t}");
        }
        for f in ["0", "false", "no", "off", ""] {
            assert!(!parse_env_bool(f), "{f}");
        }
    }

    #[test]
    fn env_overrides_are_not_persisted() {
        let dir = std::env::temp_dir().join(format!(
            "dbk-config-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let mut cfg = Config::default();
        cfg.server.base_url = "https://from-file".into();
        cfg.storage.root = "/file/root".into();
        cfg.save(&path).unwrap();

        cfg.server.base_url = "https://from-env".into();
        cfg.server.api_key = "secret-from-env".into();
        cfg.env_overrides.base_url = true;
        cfg.env_overrides.api_key = true;
        cfg.storage.root = "/edited/root".into();
        cfg.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("secret-from-env"));
        assert!(text.contains("https://from-file"));
        assert!(text.contains("/edited/root"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn applies_env_overrides() {
        std::env::set_var(ENV_BASE_URL, "https://env.example.com");
        std::env::set_var(ENV_API_KEY, "env-key");
        std::env::set_var(ENV_INSECURE_TLS, "true");
        std::env::set_var(ENV_STORAGE_ROOT, "/env/root");
        let mut cfg = Config::default();
        cfg.apply_env();
        std::env::remove_var(ENV_BASE_URL);
        std::env::remove_var(ENV_API_KEY);
        std::env::remove_var(ENV_INSECURE_TLS);
        std::env::remove_var(ENV_STORAGE_ROOT);

        assert_eq!(cfg.server.base_url, "https://env.example.com");
        assert_eq!(cfg.server.api_key, "env-key");
        assert!(cfg.server.insecure_tls);
        assert_eq!(cfg.storage.root, "/env/root");
        assert!(cfg.env_overrides.base_url && cfg.env_overrides.api_key);
        assert!(cfg.env_overrides.insecure_tls && cfg.env_overrides.storage_root);
    }
}
