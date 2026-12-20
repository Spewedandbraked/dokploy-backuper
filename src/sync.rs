use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::config::Config;
use crate::dokploy::{array_field, bool_field, non_empty_field, str_field, u64_field, DokployClient};
use crate::model::*;
use crate::retention::{self, Candidate};
use crate::s3::{self, S3Client};
use crate::state::StateStore;
use crate::timestamp::parse_backup_timestamp;

#[derive(Clone, Debug)]
pub enum EngineEvent {
    Changed,
}

struct SyncOutcome {
    summary: String,
    warnings: Vec<String>,
}

struct DiscoveryOutcome {
    destinations_count: usize,
    defs: Vec<SourceDef>,
    warnings: Vec<String>,
}

struct ServiceRef {
    service_type: &'static str,
    route: &'static str,
    id_field: &'static str,
    id: String,
    name: String,
    project_name: String,
    environment_name: String,
}

pub struct Engine {
    pub config_path: PathBuf,
    pub shared: Arc<Mutex<Shared>>,
    events: mpsc::UnboundedSender<EngineEvent>,
    state: Mutex<StateStore>,
    busy: Mutex<HashSet<String>>,
    discovering: AtomicBool,
}

impl Engine {
    pub fn new(
        config_path: PathBuf,
        shared: Arc<Mutex<Shared>>,
        events: mpsc::UnboundedSender<EngineEvent>,
        state: StateStore,
    ) -> Arc<Self> {
        Arc::new(Self {
            config_path,
            shared,
            events,
            state: Mutex::new(state),
            busy: Mutex::new(HashSet::new()),
            discovering: AtomicBool::new(false),
        })
    }

    pub fn emit(&self) {
        let _ = self.events.send(EngineEvent::Changed);
    }

    pub fn log(&self, level: LogLevel, msg: impl Into<String>) {
        let msg = msg.into();
        if let Ok(mut s) = self.shared.lock() {
            s.push_log(level, msg);
        }
        self.emit();
    }

    pub fn def(&self, key: &str) -> Option<SourceDef> {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.source(key).map(|v| v.def.clone()))
    }

    fn pin_names(&self, key: &str) -> Vec<String> {
        self.state
            .lock()
            .map(|s| s.source(key).pinned)
            .unwrap_or_default()
    }

    fn try_mark_busy(&self, key: &str) -> bool {
        let mut busy = self.busy.lock().unwrap();
        if busy.contains(key) {
            false
        } else {
            busy.insert(key.to_string());
            true
        }
    }

    fn clear_busy(&self, key: &str) {
        self.busy.lock().unwrap().remove(key);
    }

    pub fn is_busy(&self, key: &str) -> bool {
        self.busy.lock().unwrap().contains(key)
    }

    fn set_progress(&self, key: &str, progress: Option<SyncProgress>) {
        if let Ok(mut shared) = self.shared.lock() {
            if let Some(v) = shared.source_mut(key) {
                v.progress = progress;
            }
        }
    }

    // ---------------------------------------------------------------- discovery

    pub async fn discover(self: &Arc<Self>) {
        if self.discovering.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut shared = self.shared.lock().unwrap();
            shared.discovery_in_progress = true;
            shared.discovery_error = None;
        }
        self.emit();

        let outcome = self.run_discovery().await;
        match outcome {
            Ok(out) => {
                let cfg = Config::load(&self.config_path).unwrap_or_default();
                let state_snapshot = self
                    .state
                    .lock()
                    .map(|s| s.data.sources.clone())
                    .unwrap_or_default();
                self.merge_discovered(&cfg, out, state_snapshot);
                self.log(
                    LogLevel::Info,
                    format!(
                        "discovery: {} source(s) from {} destination(s)",
                        self.shared.lock().map(|s| s.sources.len()).unwrap_or(0),
                        self.shared.lock().map(|s| s.destinations_count).unwrap_or(0)
                    ),
                );
            }
            Err(e) => {
                let msg = format!("{e:#}");
                {
                    let mut shared = self.shared.lock().unwrap();
                    shared.discovery_error = Some(msg.clone());
                }
                self.log(LogLevel::Error, format!("discovery failed: {msg}"));
            }
        }

        {
            let mut shared = self.shared.lock().unwrap();
            shared.discovery_in_progress = false;
            shared.configured = Config::load(&self.config_path)
                .map(|c| c.server.is_configured())
                .unwrap_or(false);
        }
        self.discovering.store(false, Ordering::SeqCst);
        self.emit();
    }

    fn merge_discovered(
        &self,
        cfg: &Config,
        out: DiscoveryOutcome,
        state_snapshot: std::collections::BTreeMap<String, SourceState>,
    ) {
        let now = Utc::now();
        let root = cfg.storage_root().ok();
        let mut shared = self.shared.lock().unwrap();
        let old: HashMap<String, SourceView> = shared
            .sources
            .drain(..)
            .map(|v| (v.def.key.clone(), v))
            .collect();
        let mut views = Vec::with_capacity(out.defs.len());
        for def in out.defs {
            let local_dir = root
                .as_ref()
                .map(|r| local_dir_for(r, &def))
                .unwrap_or_default();
            let pins = state_snapshot
                .get(&def.key)
                .map(|s| s.pinned.clone())
                .unwrap_or_default();
            let local_files = if root.is_some() {
                scan_local_files(&local_dir, &def.matcher, &pins)
            } else {
                Vec::new()
            };
            let prev = old.get(&def.key);
            let last_sync = prev
                .and_then(|p| p.last_sync)
                .or_else(|| state_snapshot.get(&def.key).and_then(|s| s.last_sync));
            views.push(SourceView {
                enabled: cfg.effective_enabled(&def.key, def.default_enabled),
                schedule: cfg.effective_schedule(&def.key),
                retention: cfg.effective_retention(&def.key),
                has_override: cfg.apps.contains_key(&def.key),
                local_dir,
                local_files,
                remote_files: prev.map(|p| p.remote_files.clone()).unwrap_or_default(),
                last_sync,
                last_result: prev.and_then(|p| p.last_result.clone()),
                error: None,
                syncing: prev.map(|p| p.syncing).unwrap_or(false),
                progress: None,
                next_due: None,
                def,
            });
        }
        shared.sources = views;
        shared.discovered_at = Some(now);
        shared.destinations_count = out.destinations_count;
        shared.discovery_error = None;
        drop(shared);
        self.apply_config_and_schedule(cfg, now);
        for w in out.warnings {
            self.log(LogLevel::Warn, format!("discovery: {w}"));
        }
        if self.shared.lock().map(|s| s.sources.is_empty()).unwrap_or(false) {
            self.log(
                LogLevel::Warn,
                "no backup sources discovered - check that Dokploy has S3 destinations and backup schedules",
            );
        }
    }

    async fn run_discovery(&self) -> Result<DiscoveryOutcome> {
        let cfg = Config::load(&self.config_path)?;
        if !cfg.server.is_configured() {
            bail!("Dokploy server is not configured (server.base_url / server.api_key)");
        }
        let client = DokployClient::new(&cfg.server)?;
        let destinations = client
            .destination_all()
            .await
            .context("listing S3 destinations")?;
        let dest_map: HashMap<String, DestinationInfo> = destinations
            .into_iter()
            .map(|d| (d.destination_id.clone(), d))
            .collect();
        let projects = client.project_all().await.context("listing projects")?;
        let refs = collect_services(&projects);
        let services_count = refs.len();
        let destinations_count = dest_map.len();
        let dest_map = Arc::new(dest_map);

        let results: Vec<(Vec<SourceDef>, Vec<String>)> =
            stream::iter(refs.into_iter().map(|svc| {
                let client = client.clone();
                let dest_map = dest_map.clone();
                async move { fetch_service_sources(&client, &svc, &dest_map).await }
            }))
            .buffer_unordered(6)
            .collect()
            .await;

        let mut defs = Vec::new();
        let mut warnings = Vec::new();
        if services_count == 0 {
            warnings.push(format!(
                "project.all returned no services (payload shape: {})",
                match &projects {
                    Value::Array(a) => format!("array of {}", a.len()),
                    Value::Object(o) => format!("object with keys {:?}", o.keys().collect::<Vec<_>>()),
                    other => other.to_string(),
                }
            ));
        }
        for (d, w) in results {
            defs.extend(d);
            warnings.extend(w);
        }
        defs.sort_by(|a, b| {
            kind_rank(a.kind)
                .cmp(&kind_rank(b.kind))
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
                .then_with(|| a.key.cmp(&b.key))
        });
        let mut seen = HashSet::new();
        defs.retain(|d| seen.insert(d.key.clone()));
        let mut seen_w = HashSet::new();
        warnings.retain(|w| seen_w.insert(w.clone()));

        Ok(DiscoveryOutcome {
            destinations_count,
            defs,
            warnings,
        })
    }

    // ---------------------------------------------------------------- config

    pub fn reload_config(&self) {
        match Config::load(&self.config_path) {
            Ok(cfg) => {
                self.apply_config_and_schedule(&cfg, Utc::now());
                self.refresh_all_local();
                self.emit();
            }
            Err(e) => self.log(LogLevel::Error, format!("config reload failed: {e:#}")),
        }
    }

    pub fn apply_config_and_schedule(&self, cfg: &Config, now: DateTime<Utc>) {
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        shared.configured = cfg.server.is_configured();
        for s in shared.sources.iter_mut() {
            s.enabled = cfg.effective_enabled(&s.def.key, s.def.default_enabled);
            s.schedule = cfg.effective_schedule(&s.def.key);
            s.retention = cfg.effective_retention(&s.def.key);
            s.has_override = cfg.apps.contains_key(&s.def.key);
            s.next_due = crate::scheduler::next_due(&s.schedule, s.last_sync, now);
        }
    }

    pub fn refresh_all_local(&self) {
        let root = Config::load(&self.config_path)
            .ok()
            .and_then(|c| c.storage_root().ok());
        let pins_map: HashMap<String, Vec<String>> = self
            .state
            .lock()
            .map(|st| {
                st.data
                    .sources
                    .iter()
                    .map(|(k, v)| (k.clone(), v.pinned.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let Ok(mut shared) = self.shared.lock() else {
            return;
        };
        for s in shared.sources.iter_mut() {
            if let Some(root) = &root {
                s.local_dir = local_dir_for(root, &s.def);
            }
            if s.local_dir.as_os_str().is_empty() {
                s.local_files.clear();
                continue;
            }
            let pins = pins_map.get(&s.def.key).cloned().unwrap_or_default();
            s.local_files = scan_local_files(&s.local_dir, &s.def.matcher, &pins);
        }
    }

    // ---------------------------------------------------------------- sync

    pub async fn sync_source(self: &Arc<Self>, key: &str, trigger: &str) {
        let Some(def) = self.def(key) else {
            self.log(
                LogLevel::Warn,
                format!("sync requested for unknown source {key}"),
            );
            return;
        };
        if !self.try_mark_busy(key) {
            if trigger == "manual" {
                self.log(
                    LogLevel::Warn,
                    format!("[{}] sync already in progress", def.label),
                );
            }
            return;
        }
        {
            let mut shared = self.shared.lock().unwrap();
            if let Some(v) = shared.source_mut(key) {
                v.syncing = true;
                v.error = None;
                v.progress = None;
            }
        }
        self.emit();
        self.log(
            LogLevel::Info,
            format!("[{}] sync started ({trigger})", def.label),
        );

        let outcome = self.run_sync(&def).await;
        self.finish_sync(&def, outcome);
        self.clear_busy(key);
        self.emit();
    }

    async fn run_sync(&self, def: &SourceDef) -> Result<SyncOutcome> {
        let started = std::time::Instant::now();
        let cfg = Config::load(&self.config_path)?;
        let root = cfg.storage_root()?;
        let local_dir = local_dir_for(&root, def);
        let policy = cfg.effective_retention(&def.key);
        let pins = self.pin_names(&def.key);

        let s3_client = match S3Client::from_destination(&def.dest) {
            Ok(c) => Some(c),
            Err(e) => {
                if def.backup_id.is_none() {
                    return Err(e.context(format!(
                        "destination '{}' ({}): no usable S3 credentials",
                        def.dest.name, def.dest.destination_id
                    )));
                }
                None
            }
        };

        let remote = match &s3_client {
            Some(c) => list_via_s3(c, &def.folders(), &def.matcher).await?,
            None => self.list_via_dokploy(&cfg, def).await?,
        };
        {
            let mut shared = self.shared.lock().unwrap();
            if let Some(v) = shared.source_mut(&def.key) {
                v.remote_files = remote.clone();
            }
        }
        self.emit();

        let now = Utc::now();
        let candidates: Vec<Candidate> = remote
            .iter()
            .map(|f| Candidate {
                name: f.name.clone(),
                ts: f.ts,
                pinned: pins.contains(&f.name),
            })
            .collect();
        let keep = retention::compute_keep(&candidates, &policy, now);
        let wanted: Vec<&RemoteFileInfo> = remote
            .iter()
            .filter(|f| keep.contains(&f.name))
            .collect();

        tokio::fs::create_dir_all(&local_dir).await.ok();

        let files_total = wanted.len();
        let mut downloaded = 0usize;
        let mut skipped = 0usize;
        let mut downloaded_bytes = 0u64;
        let mut warnings: Vec<String> = Vec::new();

        for (idx, f) in wanted.iter().enumerate() {
            let dest = local_dir.join(&f.name);
            if local_matches(&dest, f.size).await {
                skipped += 1;
                continue;
            }
            if let Err(e) = self
                .fetch_remote_file(&cfg, def, s3_client.as_ref(), f, &dest, idx, files_total)
                .await
            {
                warnings.push(format!("{}: {e:#}", f.name));
                self.log(
                    LogLevel::Error,
                    format!("[{}] download failed {}: {e:#}", def.label, f.name),
                );
            } else {
                downloaded += 1;
                downloaded_bytes += tokio::fs::metadata(&dest)
                    .await
                    .map(|m| m.len())
                    .unwrap_or(f.size);
            }
        }
        self.set_progress(&def.key, None);
        self.emit();

        // Local retention cleanup (never deletes pinned files or the last remaining backups).
        // Skipped when any download failed so we do not thin out local history on a bad sync.
        let mut removed = 0usize;
        let mut freed = 0u64;
        if warnings.is_empty() {
            let existing = scan_local_files(&local_dir, &def.matcher, &pins);
            let local_candidates: Vec<Candidate> = existing
                .iter()
                .map(|f| Candidate {
                    name: f.name.clone(),
                    ts: f.ts,
                    pinned: pins.contains(&f.name),
                })
                .collect();
            let to_delete = retention::compute_delete(&local_candidates, &policy, Utc::now());
            for name in to_delete {
                if pins.contains(&name) {
                    continue;
                }
                let path = local_dir.join(&name);
                let size = tokio::fs::metadata(&path)
                    .await
                    .map(|m| m.len())
                    .unwrap_or(0);
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => {
                        removed += 1;
                        freed += size;
                        self.log(
                            LogLevel::Info,
                            format!("[{}] removed old local backup {name}", def.label),
                        );
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => warnings.push(format!("remove {name}: {e}")),
                }
            }
        } else {
            self.log(
                LogLevel::Warn,
                format!(
                    "[{}] skipping local cleanup because {} download(s) failed",
                    def.label,
                    warnings.len()
                ),
            );
        }

        let elapsed = started.elapsed().as_secs_f32();
        let mut summary = format!(
            "kept {} of {} remote, downloaded {} ({}), up to date {}, removed {} ({}) in {:.1}s",
            wanted.len(),
            remote.len(),
            downloaded,
            format_size(downloaded_bytes),
            skipped,
            removed,
            format_size(freed),
            elapsed
        );
        if !warnings.is_empty() {
            summary.push_str(&format!(", {} file error(s)", warnings.len()));
        }
        Ok(SyncOutcome { summary, warnings })
    }

    async fn fetch_remote_file(
        &self,
        cfg: &Config,
        def: &SourceDef,
        s3: Option<&S3Client>,
        f: &RemoteFileInfo,
        dest: &Path,
        files_done: usize,
        files_total: usize,
    ) -> Result<()> {
        let shared = self.shared.clone();
        let events = self.events.clone();
        let key = def.key.clone();
        let fname = f.name.clone();
        let fsize = f.size;
        let mut on_progress = |done: u64, total: u64| {
            if let Ok(mut s) = shared.lock() {
                if let Some(v) = s.source_mut(&key) {
                    v.progress = Some(SyncProgress {
                        file: fname.clone(),
                        done,
                        total: if total > 0 { total } else { fsize },
                        files_done,
                        files_total,
                    });
                }
            }
            let _ = events.send(EngineEvent::Changed);
        };

        if let Some(c) = s3 {
            match c.download_to_file(&f.s3_key, dest, &mut on_progress).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    if def.backup_id.is_none() {
                        return Err(e);
                    }
                    self.log(
                        LogLevel::Warn,
                        format!(
                            "[{}] direct S3 download failed for {}, trying Dokploy presigned URL: {e:#}",
                            def.label, f.name
                        ),
                    );
                }
            }
        }
        let backup_id = def.backup_id.as_deref().ok_or_else(|| {
            anyhow!(
                "no usable S3 credentials for destination '{}' and no Dokploy backup id for fallback",
                def.dest.name
            )
        })?;
        let dc = DokployClient::new(&cfg.server)?;
        let url = dc.get_download_url(backup_id, &f.name).await?;
        let http = download_http_client()?;
        s3::download_url_to_file(&http, &url, dest, &mut on_progress).await
    }

    fn finish_sync(&self, def: &SourceDef, outcome: Result<SyncOutcome>) {
        let key = def.key.as_str();
        let now = Utc::now();
        let local_dir = Config::load(&self.config_path)
            .ok()
            .and_then(|c| c.storage_root().ok())
            .map(|r| local_dir_for(&r, def));

        let files: Option<Vec<LocalFileInfo>> = if let Some(dir) = &local_dir {
            let mut state = self.state.lock().unwrap();
            state.set_last_sync(key, now);
            let pins = state.source(key).pinned;
            let mut files = scan_local_files(dir, &def.matcher, &pins);
            let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
            state.unpin_missing(key, &names);
            let pins_after = state.source(key).pinned;
            for f in files.iter_mut() {
                f.pinned = pins_after.contains(&f.name);
            }
            if let Err(e) = state.save() {
                drop(state);
                self.log(LogLevel::Warn, format!("saving state failed: {e:#}"));
            }
            Some(files)
        } else {
            None
        };

        let (last_result, error) = match &outcome {
            Ok(o) if o.warnings.is_empty() => (Some(o.summary.clone()), None),
            Ok(o) => (
                Some(o.summary.clone()),
                Some(format!(
                    "{} file(s) failed: {}",
                    o.warnings.len(),
                    o.warnings.join("; ")
                )),
            ),
            Err(e) => (None, Some(format!("{e:#}"))),
        };

        {
            let mut shared = self.shared.lock().unwrap();
            if let Some(v) = shared.source_mut(key) {
                v.syncing = false;
                v.progress = None;
                v.last_sync = Some(now);
                v.last_result = last_result;
                v.error = error;
                if let Some(files) = files {
                    v.local_files = files;
                }
                if let Some(dir) = &local_dir {
                    v.local_dir = dir.clone();
                }
            }
        }

        match &outcome {
            Ok(o) => {
                self.log(LogLevel::Success, format!("[{}] {}", def.label, o.summary));
                for w in &o.warnings {
                    self.log(LogLevel::Warn, format!("[{}] {}", def.label, w));
                }
            }
            Err(e) => self.log(LogLevel::Error, format!("[{}] sync failed: {e:#}", def.label)),
        }
    }

    pub async fn sync_all(self: &Arc<Self>) {
        let keys: Vec<String> = {
            let shared = self.shared.lock().unwrap();
            shared
                .sources
                .iter()
                .filter(|s| s.enabled)
                .map(|s| s.def.key.clone())
                .collect()
        };
        if keys.is_empty() {
            self.log(LogLevel::Warn, "no enabled sources to sync");
            return;
        }
        self.log(LogLevel::Info, format!("syncing {} enabled source(s)", keys.len()));
        for key in keys {
            self.sync_source(&key, "manual").await;
        }
    }

    // ---------------------------------------------------------------- remote browser / manual ops

    async fn list_remote_for(&self, def: &SourceDef) -> Result<Vec<RemoteFileInfo>> {
        match S3Client::from_destination(&def.dest) {
            Ok(c) => list_via_s3(&c, &def.folders(), &def.matcher).await,
            Err(e) => {
                if def.backup_id.is_some() {
                    let cfg = Config::load(&self.config_path)?;
                    self.list_via_dokploy(&cfg, def).await
                } else {
                    Err(e)
                }
            }
        }
    }

    async fn list_via_dokploy(&self, cfg: &Config, def: &SourceDef) -> Result<Vec<RemoteFileInfo>> {
        let backup_id = def.backup_id.as_deref().ok_or_else(|| {
            anyhow!(
                "no usable S3 credentials for destination '{}' and no Dokploy backup id for listing",
                def.dest.name
            )
        })?;
        let dc = DokployClient::new(&cfg.server)?;
        let rows = dc.backup_list_files_by_backup_id(backup_id).await?;
        let mut files = Vec::new();
        for row in rows {
            let is_dir = bool_field(&row, "IsDir")
                .or_else(|| bool_field(&row, "isDir"))
                .unwrap_or(false);
            if is_dir {
                continue;
            }
            let name = non_empty_field(&row, "Name")
                .or_else(|| non_empty_field(&row, "name"))
                .unwrap_or_default();
            if name.is_empty() || !def.matcher.matches(&name) {
                continue;
            }
            let size = u64_field(&row, "Size")
                .or_else(|| u64_field(&row, "size"))
                .unwrap_or(0);
            let modified = non_empty_field(&row, "ModTime")
                .or_else(|| non_empty_field(&row, "modTime"))
                .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                .map(|d| d.with_timezone(&Utc));
            let ts = parse_backup_timestamp(&name)
                .or(modified)
                .unwrap_or_else(Utc::now);
            let path = non_empty_field(&row, "Path").or_else(|| non_empty_field(&row, "path"));
            files.push(RemoteFileInfo {
                name: name.clone(),
                s3_key: path.unwrap_or_else(|| format!("{}{}", def.folder, name)),
                size,
                ts,
                modified,
            });
        }
        files.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| a.name.cmp(&b.name)));
        Ok(files)
    }

    pub async fn browse_remote(self: &Arc<Self>, key: &str) {
        let Some(def) = self.def(key) else {
            return;
        };
        {
            let mut shared = self.shared.lock().unwrap();
            shared.remote_browser = Some(RemoteBrowserState {
                key: key.to_string(),
                loading: true,
                error: None,
                files: Vec::new(),
                fetched_at: None,
            });
        }
        self.emit();
        let res = self.list_remote_for(&def).await;
        {
            let mut shared = self.shared.lock().unwrap();
            shared.remote_browser = Some(match res {
                Ok(files) => RemoteBrowserState {
                    key: key.to_string(),
                    loading: false,
                    error: None,
                    files,
                    fetched_at: Some(Utc::now()),
                },
                Err(e) => RemoteBrowserState {
                    key: key.to_string(),
                    loading: false,
                    error: Some(format!("{e:#}")),
                    files: Vec::new(),
                    fetched_at: Some(Utc::now()),
                },
            });
        }
        self.emit();
    }

    pub fn close_remote_browser(&self) {
        self.shared.lock().unwrap().remote_browser = None;
        self.emit();
    }

    pub async fn download_remote_file(self: &Arc<Self>, key: &str, name: &str) {
        let Some(def) = self.def(key) else {
            return;
        };
        let remote = self
            .shared
            .lock()
            .unwrap()
            .source(key)
            .and_then(|v| v.remote_files.iter().find(|f| f.name == name).cloned());
        let Some(f) = remote else {
            self.log(
                LogLevel::Warn,
                format!("[{}] file {name} is not in the remote list", def.label),
            );
            return;
        };
        if !self.try_mark_busy(key) {
            self.log(
                LogLevel::Warn,
                format!("[{}] another operation is in progress", def.label),
            );
            return;
        }
        {
            let mut shared = self.shared.lock().unwrap();
            if let Some(v) = shared.source_mut(key) {
                v.syncing = true;
                v.error = None;
                v.progress = None;
            }
        }
        self.emit();
        self.log(
            LogLevel::Info,
            format!("[{}] manual download of {name}", def.label),
        );

        let res: Result<()> = async {
            let cfg = Config::load(&self.config_path)?;
            let root = cfg.storage_root()?;
            let local_dir = local_dir_for(&root, &def);
            tokio::fs::create_dir_all(&local_dir).await?;
            let dest = local_dir.join(&f.name);
            let s3_client = S3Client::from_destination(&def.dest).ok();
            self.fetch_remote_file(&cfg, &def, s3_client.as_ref(), &f, &dest, 0, 1)
                .await
        }
        .await;

        self.set_progress(key, None);
        {
            let mut shared = self.shared.lock().unwrap();
            if let Some(v) = shared.source_mut(key) {
                v.syncing = false;
            }
        }
        match res {
            Ok(()) => {
                self.log(
                    LogLevel::Success,
                    format!("[{}] downloaded {}", def.label, f.name),
                );
            }
            Err(e) => {
                let msg = format!("{e:#}");
                {
                    let mut shared = self.shared.lock().unwrap();
                    if let Some(v) = shared.source_mut(key) {
                        v.error = Some(msg.clone());
                    }
                }
                self.log(
                    LogLevel::Error,
                    format!("[{}] manual download of {} failed: {msg}", def.label, f.name),
                );
            }
        }
        self.rescan_local(key);
        self.clear_busy(key);
        self.emit();
    }

    fn rescan_local(&self, key: &str) -> Vec<LocalFileInfo> {
        let Some(def) = self.def(key) else {
            return Vec::new();
        };
        let root = match Config::load(&self.config_path).and_then(|c| c.storage_root()) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let dir = local_dir_for(&root, &def);
        let pins = self.pin_names(key);
        let files = scan_local_files(&dir, &def.matcher, &pins);
        {
            let mut shared = self.shared.lock().unwrap();
            if let Some(v) = shared.source_mut(key) {
                v.local_dir = dir;
                v.local_files = files.clone();
            }
        }
        files
    }

    pub fn delete_local(&self, key: &str, name: &str) {
        let Some(def) = self.def(key) else {
            return;
        };
        let root = match Config::load(&self.config_path).and_then(|c| c.storage_root()) {
            Ok(r) => r,
            Err(e) => {
                self.log(LogLevel::Error, format!("{e:#}"));
                return;
            }
        };
        let dir = local_dir_for(&root, &def);
        if self.pin_names(key).iter().any(|p| p == name) {
            self.log(
                LogLevel::Warn,
                format!("[{}] {name} is pinned - unpin it first", def.label),
            );
            return;
        }
        let others = self
            .shared
            .lock()
            .unwrap()
            .source(key)
            .map(|v| v.local_files.iter().filter(|f| f.name != name).count())
            .unwrap_or(0);
        if others == 0 {
            self.log(
                LogLevel::Warn,
                format!(
                    "[{}] refusing to delete {name}: it is the last local backup",
                    def.label
                ),
            );
            return;
        }
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => {
                self.log(
                    LogLevel::Info,
                    format!("[{}] deleted local backup {name}", def.label),
                );
                self.rescan_local(key);
                self.emit();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.rescan_local(key);
                self.emit();
            }
            Err(e) => self.log(
                LogLevel::Error,
                format!("[{}] deleting {name} failed: {e}", def.label),
            ),
        }
    }

    pub fn toggle_pin(&self, key: &str, name: &str) {
        let (pinned, save_err) = {
            let mut state = self.state.lock().unwrap();
            let pinned = state.toggle_pin(key, name);
            let err = state.save().err();
            (pinned, err)
        };
        let label = self
            .def(key)
            .map(|d| d.label)
            .unwrap_or_else(|| key.to_string());
        if let Some(e) = save_err {
            self.log(LogLevel::Warn, format!("saving state failed: {e:#}"));
        }
        {
            let mut shared = self.shared.lock().unwrap();
            if let Some(v) = shared.source_mut(key) {
                for f in v.local_files.iter_mut() {
                    if f.name == name {
                        f.pinned = pinned;
                    }
                }
            }
        }
        self.log(
            LogLevel::Info,
            format!(
                "[{label}] {} {name}",
                if pinned { "pinned" } else { "unpinned" }
            ),
        );
        self.emit();
    }
}

// -------------------------------------------------------------------- helpers

fn kind_rank(kind: SourceKind) -> u8 {
    match kind {
        SourceKind::Database => 0,
        SourceKind::Volume => 1,
    }
}

fn download_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("dokploy-backuper/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .context("building download HTTP client")
}

fn scan_local_files(dir: &Path, matcher: &FilenameMatcher, pins: &[String]) -> Vec<LocalFileInfo> {
    let mut files = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".part") || !matcher.matches(name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().ok().map(DateTime::<Utc>::from);
        let ts = parse_backup_timestamp(name)
            .or(modified)
            .unwrap_or_else(Utc::now);
        files.push(LocalFileInfo {
            name: name.to_string(),
            size: meta.len(),
            ts,
            pinned: pins.iter().any(|p| p == name),
        });
    }
    files.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| a.name.cmp(&b.name)));
    files
}

async fn local_matches(path: &Path, remote_size: u64) -> bool {
    match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() => {
            let size = m.len();
            size == remote_size || (remote_size == 0 && size > 0)
        }
        _ => false,
    }
}

async fn list_via_s3(
    client: &S3Client,
    folders: &[String],
    matcher: &FilenameMatcher,
) -> Result<Vec<RemoteFileInfo>> {
    let mut by_name: HashMap<String, RemoteFileInfo> = HashMap::new();
    let mut first_err: Option<anyhow::Error> = None;
    let mut listed_any = false;
    for folder in folders {
        let objects = match client.list_objects(folder).await {
            Ok(objects) => {
                listed_any = true;
                objects
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
                continue;
            }
        };
        for obj in objects {
            if obj.key.ends_with('/') {
                continue;
            }
            let Some(rel) = obj.key.strip_prefix(folder.as_str()) else {
                continue;
            };
            if rel.is_empty() || rel.contains('/') {
                continue;
            }
            if !matcher.matches(rel) {
                continue;
            }
            let ts = parse_backup_timestamp(rel)
                .or(obj.last_modified)
                .unwrap_or_else(Utc::now);
            let info = RemoteFileInfo {
                name: rel.to_string(),
                s3_key: obj.key.clone(),
                size: obj.size,
                ts,
                modified: obj.last_modified,
            };
            match by_name.get(&info.name) {
                Some(existing) if existing.ts >= info.ts => {}
                _ => {
                    by_name.insert(info.name.clone(), info);
                }
            }
        }
    }
    if !listed_any {
        if let Some(e) = first_err {
            return Err(e);
        }
    }
    let mut files: Vec<RemoteFileInfo> = by_name.into_values().collect();
    files.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| a.name.cmp(&b.name)));
    Ok(files)
}

fn collect_services(projects: &Value) -> Vec<ServiceRef> {
    const GROUPS: [(&str, &str, &str, &str); 8] = [
        ("applications", "application", "application", "applicationId"),
        ("compose", "compose", "compose", "composeId"),
        ("libsql", "libsql", "libsql", "libsqlId"),
        ("mariadb", "mariadb", "mariadb", "mariadbId"),
        ("mongo", "mongo", "mongo", "mongoId"),
        ("mysql", "mysql", "mysql", "mysqlId"),
        ("postgres", "postgres", "postgres", "postgresId"),
        ("redis", "redis", "redis", "redisId"),
    ];
    let mut out = Vec::new();
    // Deployed Dokploy returns a bare array from `project.all`; older builds may wrap it.
    let project_list: &[Value] = match projects.as_array() {
        Some(arr) => arr.as_slice(),
        None => array_field(projects, "projects"),
    };
    for project in project_list {
        let project_name = str_field(project, "name").unwrap_or_else(|| "?".to_string());
        for env in array_field(project, "environments") {
            let env_name = str_field(env, "name").unwrap_or_else(|| "?".to_string());
            for (array_key, service_type, route, id_field) in GROUPS {
                for svc in array_field(env, array_key) {
                    let Some(id) = non_empty_field(svc, id_field) else {
                        continue;
                    };
                    let name = non_empty_field(svc, "name").unwrap_or_else(|| id.clone());
                    out.push(ServiceRef {
                        service_type,
                        route,
                        id_field,
                        id,
                        name,
                        project_name: project_name.clone(),
                        environment_name: env_name.clone(),
                    });
                }
            }
        }
    }
    out
}

fn db_capable(service_type: &str) -> bool {
    matches!(
        service_type,
        "postgres" | "mysql" | "mariadb" | "mongo" | "libsql" | "compose"
    )
}

async fn fetch_service_sources(
    client: &DokployClient,
    svc: &ServiceRef,
    dests: &HashMap<String, DestinationInfo>,
) -> (Vec<SourceDef>, Vec<String>) {
    let mut defs = Vec::new();
    let mut warnings = Vec::new();

    match client.volume_backups_list(svc.service_type, &svc.id).await {
        Ok(rows) => {
            for row in rows {
                match volume_source_def(svc, &row, dests) {
                    Ok(def) => defs.push(def),
                    Err(msg) => warnings.push(msg),
                }
            }
        }
        Err(e) => {
            let text = format!("{e:#}");
            // A missing procedure is reported once (warnings are deduped by message).
            if !text.contains("volumeBackups") {
                warnings.push(format!("volumeBackups.list({}): {text}", svc.service_type));
            }
        }
    }

    if db_capable(svc.service_type) {
        match client
            .service_one(svc.route, svc.id_field, &svc.id)
            .await
        {
            Ok(json) => {
                for row in array_field(&json, "backups") {
                    match db_source_def(svc, &json, row, dests) {
                        Ok(def) => defs.push(def),
                        Err(msg) => warnings.push(msg),
                    }
                }
            }
            Err(e) => warnings.push(format!("{}.one({}): {e:#}", svc.route, svc.service_type)),
        }
    }

    (defs, warnings)
}

fn resolve_app_name(service_type: &str, row: &Value, svc_json: &Value, fallback: &str) -> String {
    let nested = row
        .get(service_type)
        .and_then(|v| non_empty_field(v, "appName"));
    let base = nested
        .or_else(|| non_empty_field(svc_json, "appName"))
        .or_else(|| non_empty_field(row, "appName"))
        .unwrap_or_else(|| fallback.to_string());
    if service_type == "compose" {
        if let Some(sn) = non_empty_field(row, "serviceName") {
            return format!("{base}_{sn}");
        }
    }
    base
}

/// Dokploy <= v0.30 stores files under `<appName>/<prefix>/`, v0.31+ switched to
/// `<prefix>/<appName>/`. Return the current layout as primary plus the other as fallback.
fn s3_folders(app: &str, prefix: &str) -> (String, Vec<String>) {
    let pre = normalize_prefix(prefix);
    let primary = format!("{app}/{pre}");
    let alt = format!("{pre}{app}/");
    let alts = if alt == primary { Vec::new() } else { vec![alt] };
    (primary, alts)
}

fn build_label(project: &str, env: &str, service: &str, suffix: Option<&str>) -> String {
    match suffix {
        Some(s) => format!("{project} / {env} / {service} · {s}"),
        None => format!("{project} / {env} / {service}"),
    }
}

fn db_source_def(
    svc: &ServiceRef,
    svc_json: &Value,
    row: &Value,
    dests: &HashMap<String, DestinationInfo>,
) -> std::result::Result<SourceDef, String> {
    let backup_id = non_empty_field(row, "backupId");
    let dest_id = non_empty_field(row, "destinationId").ok_or_else(|| {
        format!(
            "backup config on {} has no destinationId",
            svc.name
        )
    })?;
    let dest = dests.get(&dest_id).cloned().ok_or_else(|| {
        format!(
            "backup config on {} references unknown destination {dest_id}",
            svc.name
        )
    })?;
    let app = resolve_app_name(svc.service_type, row, svc_json, &svc.name);
    let prefix = str_field(row, "prefix").unwrap_or_default();
    let (folder, alt_folders) = s3_folders(&app, &prefix);
    let database_type = str_field(row, "databaseType")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let backup_type = str_field(row, "backupType")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let matcher = if matches!(
        database_type.as_str(),
        "postgres" | "mysql" | "mariadb" | "mongo" | "libsql"
    ) {
        FilenameMatcher::Database
    } else if backup_type == "compose" || database_type == "web-server" {
        FilenameMatcher::Zip
    } else {
        FilenameMatcher::Database
    };
    let custom_name = non_empty_field(row, "customName");
    let label = build_label(
        &svc.project_name,
        &svc.environment_name,
        &svc.name,
        custom_name.as_deref(),
    );
    let key = format!(
        "db|{}|{}|{}",
        dest_id,
        folder,
        backup_id
            .clone()
            .unwrap_or_else(|| svc.id.clone())
    );
    Ok(SourceDef {
        key,
        kind: SourceKind::Database,
        label,
        service_type: svc.service_type.to_string(),
        service_id: svc.id.clone(),
        service_name: svc.name.clone(),
        project_name: svc.project_name.clone(),
        environment_name: svc.environment_name.clone(),
        backup_id,
        volume_backup_id: None,
        destination_id: dest_id,
        dest,
        folder,
        alt_folders,
        matcher,
        default_enabled: bool_field(row, "enabled").unwrap_or(true),
        source_name: svc.name.clone(),
    })
}

fn volume_source_def(
    svc: &ServiceRef,
    row: &Value,
    dests: &HashMap<String, DestinationInfo>,
) -> std::result::Result<SourceDef, String> {
    let dest_id = non_empty_field(row, "destinationId").ok_or_else(|| {
        format!("volume backup on {} has no destinationId", svc.name)
    })?;
    let dest = dests.get(&dest_id).cloned().ok_or_else(|| {
        format!(
            "volume backup on {} references unknown destination {dest_id}",
            svc.name
        )
    })?;
    let volume_name = non_empty_field(row, "volumeName")
        .ok_or_else(|| format!("volume backup on {} has no volumeName", svc.name))?;
    let app = resolve_app_name(svc.service_type, row, &Value::Null, &svc.name);
    let prefix = str_field(row, "prefix").unwrap_or_default();
    let (folder, alt_folders) = s3_folders(&app, &prefix);
    let volume_backup_id = non_empty_field(row, "volumeBackupId");
    let key = format!(
        "vol|{}|{}|{}",
        dest_id,
        folder,
        volume_backup_id
            .clone()
            .unwrap_or_else(|| volume_name.clone())
    );
    let label = build_label(
        &svc.project_name,
        &svc.environment_name,
        &svc.name,
        Some(&volume_name),
    );
    Ok(SourceDef {
        key,
        kind: SourceKind::Volume,
        label,
        service_type: svc.service_type.to_string(),
        service_id: svc.id.clone(),
        service_name: svc.name.clone(),
        project_name: svc.project_name.clone(),
        environment_name: svc.environment_name.clone(),
        backup_id: None,
        volume_backup_id,
        destination_id: dest_id,
        dest,
        folder,
        alt_folders,
        matcher: FilenameMatcher::Volume {
            volume_name: volume_name.clone(),
        },
        default_enabled: bool_field(row, "enabled").unwrap_or(true),
        source_name: svc.name.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn collects_services_from_projects() {
        let projects = json!({
            "projects": [{
                "name": "shop",
                "environments": [{
                    "name": "prod",
                    "applications": [{"applicationId": "a1", "name": "web"}],
                    "compose": [{"composeId": "c1", "name": "stack"}],
                    "postgres": [{"postgresId": "p1", "name": "db"}]
                }]
            }]
        });
        let refs = collect_services(&projects);
        assert_eq!(refs.len(), 3);
        let pg = refs.iter().find(|r| r.service_type == "postgres").unwrap();
        assert_eq!(pg.id_field, "postgresId");
        assert_eq!(pg.project_name, "shop");
        assert_eq!(pg.environment_name, "prod");
    }

    #[test]
    fn collects_services_from_bare_project_array() {
        // Real `project.all` response (after superjson unwrapping) is a bare array.
        let projects = json!([{
            "projectId": "pr1",
            "name": "FOC",
            "environments": [{
                "name": "production",
                "compose": [{"composeId": "c1", "name": "Backend"}]
            }]
        }]);
        let refs = collect_services(&projects);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].service_type, "compose");
        assert_eq!(refs[0].id_field, "composeId");
        assert_eq!(refs[0].id, "c1");
        assert_eq!(refs[0].project_name, "FOC");
        assert_eq!(refs[0].environment_name, "production");
        assert_eq!(refs[0].route, "compose");
    }

    #[test]
    fn compose_app_name_includes_service_suffix() {
        let row = json!({"serviceName": "api", "compose": {"appName": "stack"}});
        assert_eq!(
            resolve_app_name("compose", &row, &json!({}), "fallback"),
            "stack_api"
        );
        let row = json!({"serviceName": null});
        assert_eq!(
            resolve_app_name("compose", &row, &json!({"appName": "stack"}), "fallback"),
            "stack"
        );
        let row = json!({});
        assert_eq!(
            resolve_app_name("postgres", &row, &json!({"appName": "db-pg"}), "fallback"),
            "db-pg"
        );
    }

    #[test]
    fn db_source_folder_and_matcher() {
        let svc = ServiceRef {
            service_type: "postgres",
            route: "postgres",
            id_field: "postgresId",
            id: "p1".into(),
            name: "db".into(),
            project_name: "shop".into(),
            environment_name: "prod".into(),
        };
        let mut dests = HashMap::new();
        dests.insert(
            "d1".to_string(),
            DestinationInfo {
                destination_id: "d1".into(),
                name: "s3".into(),
                ..Default::default()
            },
        );
        let row = json!({
            "backupId": "b1", "destinationId": "d1", "prefix": "/pre/",
            "databaseType": "postgres", "backupType": "database",
            "customName": "nightly", "enabled": true
        });
        let svc_json = json!({"appName": "db-pg"});
        let def = db_source_def(&svc, &svc_json, &row, &dests).unwrap();
        assert_eq!(def.folder, "db-pg/pre/");
        assert_eq!(def.folders(), vec!["db-pg/pre/", "pre/db-pg/"]);
        assert_eq!(def.matcher, FilenameMatcher::Database);
        assert!(def.default_enabled);
        assert!(def.key.starts_with("db|d1|db-pg/pre/|b1"));
    }

    #[test]
    fn folders_without_prefix_have_no_duplicate() {
        let (folder, alts) = s3_folders("app", "");
        assert_eq!(folder, "app/");
        assert!(alts.is_empty());
        let (folder, alts) = s3_folders("app", "/team/app/");
        assert_eq!(folder, "app/team/app/");
        assert_eq!(alts, vec!["team/app/app/"]);
    }
}
