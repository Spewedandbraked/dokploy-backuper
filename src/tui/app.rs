use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;

use crate::config::{update_app_override, Config};
use crate::model::*;
use crate::sync::Engine;
use crate::tui::ui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Dashboard,
    Detail,
    Override,
    Settings,
    Logs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailTab {
    Local,
    Remote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditAction {
    ServerBaseUrl,
    ServerApiKey,
    StorageRoot,
    DefaultSchedule,
    DefaultKeepLatest,
    DefaultKeepDaily,
    DefaultKeepWeekly,
    DefaultKeepMonthly,
    DefaultMinKeep,
    TickSeconds,
    RediscoverMinutes,
    AppSchedule,
    AppKeepLatest,
    AppKeepDaily,
    AppKeepWeekly,
    AppKeepMonthly,
    AppMinKeep,
}

impl EditAction {
    pub fn is_secret(self) -> bool {
        matches!(self, EditAction::ServerApiKey)
    }
}

pub struct InputModal {
    pub title: String,
    pub hint: String,
    pub value: String,
    pub action: EditAction,
}

pub struct ConfirmModal {
    pub title: String,
    pub message: String,
    pub delete_key: Option<(String, String)>,
}

pub enum Modal {
    Input(InputModal),
    Confirm(ConfirmModal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingField {
    BaseUrl,
    ApiKey,
    InsecureTls,
    StorageRoot,
    DefaultSchedule,
    KeepLatest,
    KeepDaily,
    KeepWeekly,
    KeepMonthly,
    MinKeep,
    TickSeconds,
    RediscoverMinutes,
}

impl SettingField {
    pub const ALL: [SettingField; 12] = [
        SettingField::BaseUrl,
        SettingField::ApiKey,
        SettingField::InsecureTls,
        SettingField::StorageRoot,
        SettingField::DefaultSchedule,
        SettingField::KeepLatest,
        SettingField::KeepDaily,
        SettingField::KeepWeekly,
        SettingField::KeepMonthly,
        SettingField::MinKeep,
        SettingField::TickSeconds,
        SettingField::RediscoverMinutes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingField::BaseUrl => "Dokploy URL",
            SettingField::ApiKey => "Dokploy API key",
            SettingField::InsecureTls => "Accept invalid TLS certs",
            SettingField::StorageRoot => "Local storage root",
            SettingField::DefaultSchedule => "Default schedule (cron)",
            SettingField::KeepLatest => "Keep latest",
            SettingField::KeepDaily => "Keep daily",
            SettingField::KeepWeekly => "Keep weekly",
            SettingField::KeepMonthly => "Keep monthly",
            SettingField::MinKeep => "Min keep (floor)",
            SettingField::TickSeconds => "Scheduler tick (seconds)",
            SettingField::RediscoverMinutes => "Rediscovery interval (minutes)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverrideField {
    Enabled,
    Schedule,
    KeepLatest,
    KeepDaily,
    KeepWeekly,
    KeepMonthly,
    MinKeep,
    Reset,
}

impl OverrideField {
    pub const ALL: [OverrideField; 8] = [
        OverrideField::Enabled,
        OverrideField::Schedule,
        OverrideField::KeepLatest,
        OverrideField::KeepDaily,
        OverrideField::KeepWeekly,
        OverrideField::KeepMonthly,
        OverrideField::MinKeep,
        OverrideField::Reset,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OverrideField::Enabled => "Enabled",
            OverrideField::Schedule => "Schedule (cron)",
            OverrideField::KeepLatest => "Keep latest",
            OverrideField::KeepDaily => "Keep daily",
            OverrideField::KeepWeekly => "Keep weekly",
            OverrideField::KeepMonthly => "Keep monthly",
            OverrideField::MinKeep => "Min keep (floor)",
            OverrideField::Reset => "Reset to defaults",
        }
    }
}

pub struct App {
    pub engine: Arc<Engine>,
    pub shared: Arc<Mutex<Shared>>,
    pub config_path: PathBuf,
    pub config: Config,
    pub handle: tokio::runtime::Handle,
    pub screen: Screen,
    pub prev_screen: Screen,
    pub dash_sel: usize,
    pub detail_key: Option<String>,
    pub detail_tab: DetailTab,
    pub local_sel: usize,
    pub remote_sel: usize,
    pub settings_sel: usize,
    pub override_sel: usize,
    pub log_scroll: usize,
    pub modal: Option<Modal>,
    pub should_quit: bool,
}

impl App {
    pub fn new(
        engine: Arc<Engine>,
        shared: Arc<Mutex<Shared>>,
        config_path: PathBuf,
        config: Config,
        handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            engine,
            shared,
            config_path,
            config,
            handle,
            screen: Screen::Dashboard,
            prev_screen: Screen::Dashboard,
            dash_sel: 0,
            detail_key: None,
            detail_tab: DetailTab::Local,
            local_sel: 0,
            remote_sel: 0,
            settings_sel: 0,
            override_sel: 0,
            log_scroll: 0,
            modal: None,
            should_quit: false,
        }
    }

    // ------------------------------------------------------------ data access

    pub fn sources(&self) -> Vec<SourceView> {
        self.shared.lock().unwrap().sources.clone()
    }

    pub fn selected_source(&self) -> Option<SourceView> {
        let srcs = self.sources();
        srcs.get(self.dash_sel).cloned()
    }

    pub fn detail_source(&self) -> Option<SourceView> {
        let key = self.detail_key.as_deref()?;
        self.shared.lock().unwrap().source(key).cloned()
    }

    pub fn remote_browser(&self) -> Option<RemoteBrowserState> {
        self.shared.lock().unwrap().remote_browser.clone()
    }

    fn clamp_selection(&mut self) {
        let n = self.shared.lock().unwrap().sources.len();
        if n == 0 {
            self.dash_sel = 0;
        } else if self.dash_sel >= n {
            self.dash_sel = n - 1;
        }
    }

    // ------------------------------------------------------------ async actions

    fn spawn_sync(&self, key: String) {
        let engine = self.engine.clone();
        self.handle.spawn(async move {
            engine.sync_source(&key, "manual").await;
        });
    }

    fn spawn_sync_all(&self) {
        let engine = self.engine.clone();
        self.handle.spawn(async move {
            engine.sync_all().await;
        });
    }

    fn spawn_discover(&self) {
        if !self.config.server.is_configured() {
            self.engine.log(
                LogLevel::Warn,
                "configure Dokploy URL and API key first (Settings)",
            );
            return;
        }
        let engine = self.engine.clone();
        self.handle.spawn(async move {
            engine.discover().await;
        });
    }

    fn spawn_browse_remote(&self, key: String) {
        let engine = self.engine.clone();
        self.handle.spawn(async move {
            engine.browse_remote(&key).await;
        });
    }

    fn spawn_download_remote(&self, key: String, name: String) {
        let engine = self.engine.clone();
        self.handle.spawn(async move {
            engine.download_remote_file(&key, &name).await;
        });
    }

    // ------------------------------------------------------------ key handling

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        if self.modal.is_some() {
            self.on_modal_key(key);
            return;
        }
        match self.screen {
            Screen::Dashboard => self.on_dashboard_key(key),
            Screen::Detail => self.on_detail_key(key),
            Screen::Override => self.on_override_key(key),
            Screen::Settings => self.on_settings_key(key),
            Screen::Logs => self.on_logs_key(key),
        }
    }

    fn on_dashboard_key(&mut self, key: KeyEvent) {
        let count = self.shared.lock().unwrap().sources.len();
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Down | KeyCode::Char('j') => {
                if count > 0 {
                    self.dash_sel = (self.dash_sel + 1) % count;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if count > 0 {
                    self.dash_sel = (self.dash_sel + count - 1) % count;
                }
            }
            KeyCode::Home | KeyCode::Char('g') => self.dash_sel = 0,
            KeyCode::End | KeyCode::Char('G') => self.dash_sel = count.saturating_sub(1),
            KeyCode::Enter => {
                if let Some(s) = self.selected_source() {
                    self.open_detail(&s.def.key);
                }
            }
            KeyCode::Char('s') => {
                if let Some(s) = self.selected_source() {
                    self.spawn_sync(s.def.key);
                }
            }
            KeyCode::Char('A') => self.spawn_sync_all(),
            KeyCode::Char('r') => self.spawn_discover(),
            KeyCode::Char('e') => {
                if let Some(s) = self.selected_source() {
                    self.detail_key = Some(s.def.key.clone());
                    self.override_sel = 0;
                    self.prev_screen = Screen::Dashboard;
                    self.screen = Screen::Override;
                }
            }
            KeyCode::Char('c') | KeyCode::Char('S') => self.screen = Screen::Settings,
            KeyCode::Char('l') | KeyCode::Char('L') => self.screen = Screen::Logs,
            _ => {}
        }
    }

    fn open_detail(&mut self, key: &str) {
        self.detail_key = Some(key.to_string());
        self.detail_tab = DetailTab::Local;
        self.local_sel = 0;
        self.remote_sel = 0;
        self.screen = Screen::Detail;
    }

    fn on_detail_key(&mut self, key: KeyEvent) {
        let Some(src) = self.detail_source() else {
            self.screen = Screen::Dashboard;
            return;
        };
        let local_len = src.local_files.len();
        let remote_len = self
            .remote_browser()
            .filter(|b| b.key == src.def.key)
            .map(|b| b.files.len())
            .unwrap_or(src.remote_files.len());
        match key.code {
            KeyCode::Esc | KeyCode::Backspace => {
                self.engine.close_remote_browser();
                self.screen = Screen::Dashboard;
            }
            KeyCode::Tab | KeyCode::Char('h') | KeyCode::Char('l') | KeyCode::Left
            | KeyCode::Right => {
                self.detail_tab = match self.detail_tab {
                    DetailTab::Local => DetailTab::Remote,
                    DetailTab::Remote => DetailTab::Local,
                };
            }
            KeyCode::Down | KeyCode::Char('j') => match self.detail_tab {
                DetailTab::Local => {
                    if local_len > 0 {
                        self.local_sel = (self.local_sel + 1).min(local_len - 1);
                    }
                }
                DetailTab::Remote => {
                    if remote_len > 0 {
                        self.remote_sel = (self.remote_sel + 1).min(remote_len - 1);
                    }
                }
            },
            KeyCode::Up | KeyCode::Char('k') => match self.detail_tab {
                DetailTab::Local => self.local_sel = self.local_sel.saturating_sub(1),
                DetailTab::Remote => self.remote_sel = self.remote_sel.saturating_sub(1),
            },
            KeyCode::Char('s') => self.spawn_sync(src.def.key.clone()),
            KeyCode::Char('e') => {
                self.override_sel = 0;
                self.prev_screen = Screen::Detail;
                self.screen = Screen::Override;
            }
            KeyCode::Char('r') => {
                if self.detail_tab == DetailTab::Remote {
                    self.remote_sel = 0;
                    self.spawn_browse_remote(src.def.key.clone());
                } else {
                    self.engine.refresh_all_local();
                }
            }
            KeyCode::Char('p') => {
                if self.detail_tab == DetailTab::Local {
                    if let Some(f) = src.local_files.get(self.local_sel) {
                        self.engine.toggle_pin(&src.def.key, &f.name);
                    }
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                if self.detail_tab == DetailTab::Local {
                    if let Some(f) = src.local_files.get(self.local_sel) {
                        self.modal = Some(Modal::Confirm(ConfirmModal {
                            title: "Delete local backup".into(),
                            message: format!(
                                "Delete {} from '{}'? This cannot be undone.",
                                f.name, src.def.label
                            ),
                            delete_key: Some((src.def.key.clone(), f.name.clone())),
                        }));
                    }
                }
            }
            KeyCode::Char('D') => {
                if self.detail_tab == DetailTab::Remote {
                    let name = self
                        .remote_browser()
                        .filter(|b| b.key == src.def.key)
                        .and_then(|b| b.files.get(self.remote_sel).map(|f| f.name.clone()));
                    if let Some(name) = name {
                        self.spawn_download_remote(src.def.key.clone(), name);
                    }
                }
            }
            KeyCode::Enter => {
                if self.detail_tab == DetailTab::Remote {
                    let name = self
                        .remote_browser()
                        .filter(|b| b.key == src.def.key)
                        .and_then(|b| b.files.get(self.remote_sel).map(|f| f.name.clone()));
                    if let Some(name) = name {
                        self.spawn_download_remote(src.def.key.clone(), name);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_override_key(&mut self, key: KeyEvent) {
        let Some(src) = self.detail_source() else {
            self.screen = Screen::Dashboard;
            return;
        };
        let count = OverrideField::ALL.len();
        match key.code {
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('q') => {
                self.screen = self.prev_screen;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.override_sel = (self.override_sel + 1) % count;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.override_sel = (self.override_sel + count - 1) % count;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let field = OverrideField::ALL[self.override_sel];
                let key_ = src.def.key.clone();
                match field {
                    OverrideField::Enabled => {
                        let current = self.config.effective_enabled(&key_, src.def.default_enabled);
                        update_app_override(&mut self.config, &key_, |o| {
                            o.enabled = Some(!current)
                        });
                        self.persist_config();
                    }
                    OverrideField::Reset => {
                        self.config.apps.remove(&key_);
                        self.persist_config();
                    }
                    OverrideField::Schedule => {
                        self.modal = Some(Modal::Input(InputModal {
                            title: format!("Schedule for {}", src.def.label),
                            hint: "5-field cron, e.g. '0 3 * * *'. Empty = use default.".into(),
                            value: self
                                .config
                                .apps
                                .get(&src.def.key)
                                .and_then(|o| o.schedule.clone())
                                .unwrap_or_default(),
                            action: EditAction::AppSchedule,
                        }));
                    }
                    OverrideField::KeepLatest => self.open_app_number_modal(&src, EditAction::AppKeepLatest),
                    OverrideField::KeepDaily => self.open_app_number_modal(&src, EditAction::AppKeepDaily),
                    OverrideField::KeepWeekly => self.open_app_number_modal(&src, EditAction::AppKeepWeekly),
                    OverrideField::KeepMonthly => self.open_app_number_modal(&src, EditAction::AppKeepMonthly),
                    OverrideField::MinKeep => self.open_app_number_modal(&src, EditAction::AppMinKeep),
                }
            }
            _ => {}
        }
    }

    fn open_app_number_modal(&mut self, src: &SourceView, action: EditAction) {
        let current = match action {
            EditAction::AppKeepLatest => src.retention.keep_latest,
            EditAction::AppKeepDaily => src.retention.keep_daily,
            EditAction::AppKeepWeekly => src.retention.keep_weekly,
            EditAction::AppKeepMonthly => src.retention.keep_monthly,
            EditAction::AppMinKeep => src.retention.min_keep,
            _ => return,
        };
        let ov = self.config.effective_override(&src.def.key);
        let value = match action {
            EditAction::AppKeepLatest => ov.retention.keep_latest,
            EditAction::AppKeepDaily => ov.retention.keep_daily,
            EditAction::AppKeepWeekly => ov.retention.keep_weekly,
            EditAction::AppKeepMonthly => ov.retention.keep_monthly,
            EditAction::AppMinKeep => ov.retention.min_keep,
            _ => None,
        };
        self.modal = Some(Modal::Input(InputModal {
            title: match action {
                EditAction::AppKeepLatest => "Keep latest (override)".into(),
                EditAction::AppKeepDaily => "Keep daily (override)".into(),
                EditAction::AppKeepWeekly => "Keep weekly (override)".into(),
                EditAction::AppKeepMonthly => "Keep monthly (override)".into(),
                _ => "Min keep (override)".into(),
            },
            hint: format!(
                "Integer >= 0. Empty = use default ({}). 0 disables this tier.",
                current
            ),
            value: value.map(|v| v.to_string()).unwrap_or_default(),
            action,
        }));
    }

    fn on_settings_key(&mut self, key: KeyEvent) {
        let count = SettingField::ALL.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace => {
                self.screen = Screen::Dashboard;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings_sel = (self.settings_sel + 1) % count;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.settings_sel = (self.settings_sel + count - 1) % count;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let field = SettingField::ALL[self.settings_sel];
                self.edit_setting(field);
            }
            KeyCode::Char('r') => self.spawn_discover(),
            _ => {}
        }
    }

    fn edit_setting(&mut self, field: SettingField) {
        let env_var = match field {
            SettingField::BaseUrl if self.config.env_overrides.base_url => {
                Some(crate::config::ENV_BASE_URL)
            }
            SettingField::ApiKey if self.config.env_overrides.api_key => {
                Some(crate::config::ENV_API_KEY)
            }
            SettingField::InsecureTls if self.config.env_overrides.insecure_tls => {
                Some(crate::config::ENV_INSECURE_TLS)
            }
            SettingField::StorageRoot if self.config.env_overrides.storage_root => {
                Some(crate::config::ENV_STORAGE_ROOT)
            }
            _ => None,
        };
        if let Some(var) = env_var {
            self.engine.log(
                LogLevel::Warn,
                format!("{} is set by env {var}; unset it to edit here", field.label()),
            );
            return;
        }
        let (title, hint, value, action) = match field {
            SettingField::BaseUrl => (
                "Dokploy URL",
                "e.g. http://dokploy.local:3000",
                self.config.server.base_url.clone(),
                EditAction::ServerBaseUrl,
            ),
            SettingField::ApiKey => (
                "Dokploy API key",
                "x-api-key from Dokploy settings",
                self.config.server.api_key.clone(),
                EditAction::ServerApiKey,
            ),
            SettingField::InsecureTls => {
                self.config.server.insecure_tls = !self.config.server.insecure_tls;
                self.persist_config();
                return;
            }
            SettingField::StorageRoot => (
                "Local storage root",
                "Directory for local backups",
                self.config.storage.root.clone(),
                EditAction::StorageRoot,
            ),
            SettingField::DefaultSchedule => (
                "Default schedule (cron)",
                "5-field cron, e.g. '0 3 * * *'",
                self.config.defaults.schedule.cron.clone(),
                EditAction::DefaultSchedule,
            ),
            SettingField::KeepLatest => (
                "Default: keep latest",
                "Integer >= 0",
                self.config.defaults.retention.keep_latest.to_string(),
                EditAction::DefaultKeepLatest,
            ),
            SettingField::KeepDaily => (
                "Default: keep daily",
                "Integer >= 0",
                self.config.defaults.retention.keep_daily.to_string(),
                EditAction::DefaultKeepDaily,
            ),
            SettingField::KeepWeekly => (
                "Default: keep weekly",
                "Integer >= 0",
                self.config.defaults.retention.keep_weekly.to_string(),
                EditAction::DefaultKeepWeekly,
            ),
            SettingField::KeepMonthly => (
                "Default: keep monthly",
                "Integer >= 0",
                self.config.defaults.retention.keep_monthly.to_string(),
                EditAction::DefaultKeepMonthly,
            ),
            SettingField::MinKeep => (
                "Default: min keep",
                "Integer >= 0 (always at least 1 is kept)",
                self.config.defaults.retention.min_keep.to_string(),
                EditAction::DefaultMinKeep,
            ),
            SettingField::TickSeconds => (
                "Scheduler tick (seconds)",
                "5..3600",
                self.config.scheduler.tick_seconds.to_string(),
                EditAction::TickSeconds,
            ),
            SettingField::RediscoverMinutes => (
                "Rediscovery interval (minutes)",
                ">= 1",
                self.config.scheduler.rediscover_minutes.to_string(),
                EditAction::RediscoverMinutes,
            ),
        };
        self.modal = Some(Modal::Input(InputModal {
            title: title.into(),
            hint: hint.into(),
            value,
            action,
        }));
    }

    fn on_logs_key(&mut self, key: KeyEvent) {
        let total = self.shared.lock().unwrap().logs.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace => {
                self.screen = Screen::Dashboard;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.log_scroll > 0 {
                    self.log_scroll -= 1;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.log_scroll + 1 < total {
                    self.log_scroll += 1;
                }
            }
            KeyCode::PageDown => self.log_scroll = self.log_scroll.saturating_sub(20),
            KeyCode::PageUp => self.log_scroll = (self.log_scroll + 20).min(total.saturating_sub(1)),
            KeyCode::Home | KeyCode::Char('g') => self.log_scroll = total.saturating_sub(1),
            KeyCode::End | KeyCode::Char('G') => self.log_scroll = 0,
            _ => {}
        }
    }

    // ------------------------------------------------------------ modal handling

    fn on_modal_key(&mut self, key: KeyEvent) {
        let is_confirm = matches!(self.modal, Some(Modal::Confirm(_)));
        if is_confirm {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Char('д') | KeyCode::Enter => {
                    if let Some(Modal::Confirm(c)) = self.modal.take() {
                        if let Some((key_, name)) = c.delete_key {
                            self.engine.delete_local(&key_, &name);
                        }
                    }
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => self.modal = None,
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc => self.modal = None,
            KeyCode::Enter => {
                if let Some(Modal::Input(m)) = self.modal.take() {
                    self.apply_input(m.action, m.value);
                }
            }
            KeyCode::Backspace => {
                if let Some(Modal::Input(m)) = self.modal.as_mut() {
                    m.value.pop();
                }
            }
            KeyCode::Char(c) => {
                if let Some(Modal::Input(m)) = self.modal.as_mut() {
                    m.value.push(c);
                }
            }
            _ => {}
        }
    }

    fn apply_input(&mut self, action: EditAction, value: String) {
        let v = value.trim().to_string();
        let result: Result<(), String> = match action {
            EditAction::ServerBaseUrl => {
                self.config.server.base_url = v;
                Ok(())
            }
            EditAction::ServerApiKey => {
                self.config.server.api_key = v;
                Ok(())
            }
            EditAction::StorageRoot => {
                self.config.storage.root = v;
                Ok(())
            }
            EditAction::DefaultSchedule => {
                if let Err(e) = validate_cron(&v) {
                    Err(e)
                } else {
                    self.config.defaults.schedule.cron = v;
                    Ok(())
                }
            }
            EditAction::DefaultKeepLatest => parse_num(&v).map(|n| {
                self.config.defaults.retention.keep_latest = n;
            }),
            EditAction::DefaultKeepDaily => parse_num(&v).map(|n| {
                self.config.defaults.retention.keep_daily = n;
            }),
            EditAction::DefaultKeepWeekly => parse_num(&v).map(|n| {
                self.config.defaults.retention.keep_weekly = n;
            }),
            EditAction::DefaultKeepMonthly => parse_num(&v).map(|n| {
                self.config.defaults.retention.keep_monthly = n;
            }),
            EditAction::DefaultMinKeep => parse_num(&v).map(|n| {
                self.config.defaults.retention.min_keep = n;
            }),
            EditAction::TickSeconds => parse_num(&v)
                .and_then(|n| {
                    if (5..=3600).contains(&n) {
                        Ok(n)
                    } else {
                        Err("tick must be between 5 and 3600 seconds".to_string())
                    }
                })
                .map(|n| self.config.scheduler.tick_seconds = n as u64),
            EditAction::RediscoverMinutes => parse_num(&v).map(|n| {
                self.config.scheduler.rediscover_minutes = n.max(1) as u64;
            }),
            EditAction::AppSchedule => {
                if let Err(e) = validate_cron(&v) {
                    Err(e)
                } else if let Some(key) = self.detail_key.clone() {
                    update_app_override(&mut self.config, &key, |o| {
                        o.schedule = if v.is_empty() { None } else { Some(v.clone()) };
                    });
                    Ok(())
                } else {
                    Err("no source selected".into())
                }
            }
            EditAction::AppKeepLatest => self.apply_app_num(&v, |o, n| o.keep_latest = n),
            EditAction::AppKeepDaily => self.apply_app_num(&v, |o, n| o.keep_daily = n),
            EditAction::AppKeepWeekly => self.apply_app_num(&v, |o, n| o.keep_weekly = n),
            EditAction::AppKeepMonthly => self.apply_app_num(&v, |o, n| o.keep_monthly = n),
            EditAction::AppMinKeep => self.apply_app_num(&v, |o, n| o.min_keep = n),
        };
        match result {
            Ok(()) => self.persist_config(),
            Err(e) => self
                .engine
                .log(LogLevel::Error, format!("invalid value: {e}")),
        }
    }

    fn apply_app_num(
        &mut self,
        v: &str,
        set: impl FnOnce(&mut RetentionOverride, Option<u32>) + Copy,
    ) -> Result<(), String> {
        let Some(key) = self.detail_key.clone() else {
            return Err("no source selected".into());
        };
        if v.is_empty() {
            update_app_override(&mut self.config, &key, |o| set(&mut o.retention, None));
            return Ok(());
        }
        let n: u32 = v.parse().map_err(|_| "expected a non-negative integer".to_string())?;
        update_app_override(&mut self.config, &key, |o| set(&mut o.retention, Some(n)));
        Ok(())
    }

    fn persist_config(&mut self) {
        match self.config.save(&self.config_path) {
            Ok(()) => {
                self.engine.log(LogLevel::Success, "config saved");
                if self.config.env_overrides.any() {
                    // Re-apply env values so the UI reflects what will actually be used.
                    match Config::load(&self.config_path) {
                        Ok(cfg) => self.config = cfg,
                        Err(e) => self.engine.log(
                            LogLevel::Error,
                            format!("reloading config failed: {e:#}"),
                        ),
                    }
                    self.engine.log(
                        LogLevel::Info,
                        "fields set by DOKPLOY_BACKUPER_* env vars keep the env value",
                    );
                }
                self.engine.reload_config();
            }
            Err(e) => self
                .engine
                .log(LogLevel::Error, format!("saving config failed: {e:#}")),
        }
        self.clamp_selection();
    }

    // ------------------------------------------------------------ draw

    pub fn draw(&mut self, frame: &mut Frame) {
        self.clamp_selection();
        ui::draw(self, frame);
    }

}

fn parse_num(v: &str) -> Result<u32, String> {
    v.parse::<u32>()
        .map_err(|_| "expected a non-negative integer".to_string())
}

fn validate_cron(v: &str) -> Result<(), String> {
    if v.is_empty() {
        return Ok(());
    }
    croner::Cron::from_str(v)
        .map(|_| ())
        .map_err(|e| format!("invalid cron expression: {e}"))
}
