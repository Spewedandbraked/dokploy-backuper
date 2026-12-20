use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::model::{SourceState, StateStoreData};

pub struct StateStore {
    path: PathBuf,
    pub data: StateStoreData,
}

impl StateStore {
    pub fn load(path: PathBuf) -> Result<Self> {
        let data = if path.exists() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading state {}", path.display()))?;
            serde_json::from_str(&text).unwrap_or_default()
        } else {
            StateStoreData::default()
        };
        Ok(Self { path, data })
    }

    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(&self.data)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn source(&self, key: &str) -> SourceState {
        self.data.sources.get(key).cloned().unwrap_or_default()
    }

    pub fn source_mut(&mut self, key: &str) -> &mut SourceState {
        self.data.sources.entry(key.to_string()).or_default()
    }

    pub fn toggle_pin(&mut self, key: &str, file: &str) -> bool {
        let entry = self.source_mut(key);
        if let Some(pos) = entry.pinned.iter().position(|p| p == file) {
            entry.pinned.remove(pos);
            false
        } else {
            entry.pinned.push(file.to_string());
            true
        }
    }

    pub fn unpin_missing(&mut self, key: &str, existing: &[String]) {
        if let Some(entry) = self.data.sources.get_mut(key) {
            entry.pinned.retain(|p| existing.contains(p));
        }
    }

    pub fn set_last_sync(&mut self, key: &str, at: chrono::DateTime<chrono::Utc>) {
        self.source_mut(key).last_sync = Some(at);
    }
}
