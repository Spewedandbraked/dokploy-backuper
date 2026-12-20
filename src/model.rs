use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RetentionPolicy {
    /// Always keep this many newest backups.
    pub keep_latest: u32,
    /// Keep the newest backup of each of the last N days.
    pub keep_daily: u32,
    /// Keep the newest backup of each of the last N weeks (Mon-Sun).
    pub keep_weekly: u32,
    /// Keep the newest backup of each of the last N months.
    pub keep_monthly: u32,
    /// Hard safety floor: never keep fewer than this many backups (minimum 1).
    pub min_keep: u32,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            keep_latest: 3,
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 6,
            min_keep: 1,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RetentionOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_latest: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_daily: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_weekly: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_monthly: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_keep: Option<u32>,
}

impl RetentionOverride {
    pub fn is_empty(&self) -> bool {
        self.keep_latest.is_none()
            && self.keep_daily.is_none()
            && self.keep_weekly.is_none()
            && self.keep_monthly.is_none()
            && self.min_keep.is_none()
    }

    pub fn apply(&self, base: &RetentionPolicy) -> RetentionPolicy {
        let mut policy = base.clone();
        if let Some(v) = self.keep_latest {
            policy.keep_latest = v;
        }
        if let Some(v) = self.keep_daily {
            policy.keep_daily = v;
        }
        if let Some(v) = self.keep_weekly {
            policy.keep_weekly = v;
        }
        if let Some(v) = self.keep_monthly {
            policy.keep_monthly = v;
        }
        if let Some(v) = self.min_keep {
            policy.min_keep = v;
        }
        policy
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SourceOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    #[serde(skip_serializing_if = "RetentionOverride::is_empty")]
    pub retention: RetentionOverride,
}

impl SourceOverride {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.schedule.is_none()
            && self.retention.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Database,
    Volume,
}

impl SourceKind {
    pub fn tag(&self) -> &'static str {
        match self {
            SourceKind::Database => "DB",
            SourceKind::Volume => "VOL",
        }
    }

    pub fn folder_root(&self) -> &'static str {
        match self {
            SourceKind::Database => "databases",
            SourceKind::Volume => "volumes",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilenameMatcher {
    /// Dokploy database backups: *.sql.gz, *.bson.gz and encrypted *.bin variants.
    Database,
    /// Dokploy web-server (compose) backups: *.zip and *.zip.bin.
    Zip,
    /// Dokploy volume backups: <volumeName>-*.tar and <volumeName>-*.tar.bin.
    Volume { volume_name: String },
}

impl FilenameMatcher {
    pub fn matches(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        match self {
            FilenameMatcher::Database => [
                ".sql.gz",
                ".bson.gz",
                ".sql.gz.bin",
                ".bson.gz.bin",
            ]
            .iter()
            .any(|ext| lower.ends_with(ext)),
            FilenameMatcher::Zip => lower.ends_with(".zip") || lower.ends_with(".zip.bin"),
            FilenameMatcher::Volume { volume_name } => {
                let prefix = format!("{}-", volume_name.to_ascii_lowercase());
                lower.starts_with(&prefix)
                    && (lower.ends_with(".tar") || lower.ends_with(".tar.bin"))
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct DestinationInfo {
    pub destination_id: String,
    pub name: String,
    pub provider: String,
    pub access_key: String,
    pub secret_access_key: String,
    pub bucket: String,
    pub region: String,
    pub endpoint: String,
    pub additional_flags: Vec<String>,
    pub encryption_enabled: bool,
    pub encryption_key: String,
    pub server_id: Option<String>,
}

impl DestinationInfo {
    pub fn has_credentials(&self) -> bool {
        !self.access_key.trim().is_empty() && !self.secret_access_key.trim().is_empty()
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct SourceDef {
    /// Stable unique key: `db|<destination>|<folder>|<profile>` or `vol|<destination>|<folder>|<volume>`.
    pub key: String,
    pub kind: SourceKind,
    pub label: String,
    pub service_type: String,
    pub service_id: String,
    pub service_name: String,
    pub project_name: String,
    pub environment_name: String,
    /// Dokploy backupId (database/compose backup configs only, used for API fallbacks).
    pub backup_id: Option<String>,
    pub volume_backup_id: Option<String>,
    pub destination_id: String,
    pub dest: DestinationInfo,
    /// Primary S3 folder prefix, e.g. `appName/prefix/` (always ends with `/`).
    /// Used for display, local layout and config override keys.
    pub folder: String,
    /// Same source under other Dokploy key layouts (e.g. `prefix/appName/`),
    /// so buckets written by both old and new Dokploy versions are still found.
    pub alt_folders: Vec<String>,
    pub matcher: FilenameMatcher,
    /// Enabled state configured in Dokploy itself.
    pub default_enabled: bool,
    pub source_name: String,
}

impl SourceDef {
    /// All S3 folder prefixes that may hold this source's files (primary first, deduped).
    pub fn folders(&self) -> Vec<String> {
        let mut out = vec![self.folder.clone()];
        for f in &self.alt_folders {
            if !out.contains(f) {
                out.push(f.clone());
            }
        }
        out
    }
}

pub fn normalize_prefix(prefix: &str) -> String {
    let trimmed = prefix.trim().trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}/")
    }
}

pub fn sanitize_segment(segment: &str) -> String {
    let mut out = String::new();
    for ch in segment.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let out = out.trim_matches('.').to_string();
    if out.is_empty() {
        "_".to_string()
    } else {
        out
    }
}

pub fn local_dir_for(root: &Path, def: &SourceDef) -> PathBuf {
    let mut path = root.join(def.kind.folder_root());
    for segment in def.folder.split('/').filter(|s| !s.is_empty()) {
        path.push(sanitize_segment(segment));
    }
    if let FilenameMatcher::Volume { volume_name } = &def.matcher {
        path.push(sanitize_segment(volume_name));
    }
    path
}

#[derive(Clone, Debug)]
pub struct LocalFileInfo {
    pub name: String,
    pub size: u64,
    pub ts: DateTime<Utc>,
    pub pinned: bool,
}

#[derive(Clone, Debug)]
pub struct RemoteFileInfo {
    pub name: String,
    pub s3_key: String,
    pub size: u64,
    pub ts: DateTime<Utc>,
    pub modified: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default)]
pub struct SyncProgress {
    pub file: String,
    pub done: u64,
    pub total: u64,
    pub files_done: usize,
    pub files_total: usize,
}

impl SyncProgress {
    pub fn percent(&self) -> u64 {
        if self.total == 0 {
            0
        } else {
            (self.done.saturating_mul(100) / self.total).min(100)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warn,
    Error,
}

impl LogLevel {
    pub fn tag(&self) -> &'static str {
        match self {
            LogLevel::Info => "INFO",
            LogLevel::Success => "OK",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERR",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub at: DateTime<Utc>,
    pub level: LogLevel,
    pub msg: String,
}

#[derive(Clone, Debug)]
pub struct SourceView {
    pub def: SourceDef,
    pub local_dir: PathBuf,
    pub enabled: bool,
    pub schedule: String,
    pub retention: RetentionPolicy,
    pub has_override: bool,
    pub local_files: Vec<LocalFileInfo>,
    pub remote_files: Vec<RemoteFileInfo>,
    pub last_sync: Option<DateTime<Utc>>,
    pub last_result: Option<String>,
    pub error: Option<String>,
    pub syncing: bool,
    pub progress: Option<SyncProgress>,
    pub next_due: Option<DateTime<Utc>>,
}

impl SourceView {
    pub fn local_bytes(&self) -> u64 {
        self.local_files.iter().map(|f| f.size).sum()
    }
}

#[derive(Clone, Debug)]
pub struct RemoteBrowserState {
    pub key: String,
    pub loading: bool,
    pub error: Option<String>,
    pub files: Vec<RemoteFileInfo>,
    pub fetched_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
pub struct Shared {
    pub configured: bool,
    pub discovered_at: Option<DateTime<Utc>>,
    pub discovery_in_progress: bool,
    pub discovery_error: Option<String>,
    pub destinations_count: usize,
    pub sources: Vec<SourceView>,
    pub logs: Vec<LogEntry>,
    pub remote_browser: Option<RemoteBrowserState>,
}

impl Shared {
    pub fn source(&self, key: &str) -> Option<&SourceView> {
        self.sources.iter().find(|s| s.def.key == key)
    }

    pub fn source_mut(&mut self, key: &str) -> Option<&mut SourceView> {
        self.sources.iter_mut().find(|s| s.def.key == key)
    }

    pub fn push_log(&mut self, level: LogLevel, msg: String) {
        self.logs.push(LogEntry {
            at: Utc::now(),
            level,
            msg,
        });
        const MAX_LOGS: usize = 2000;
        if self.logs.len() > MAX_LOGS {
            let overflow = self.logs.len() - MAX_LOGS;
            self.logs.drain(0..overflow);
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SourceState {
    pub last_sync: Option<DateTime<Utc>>,
    #[serde(default)]
    pub pinned: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StateStoreData {
    #[serde(default)]
    pub sources: BTreeMap<String, SourceState>,
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
