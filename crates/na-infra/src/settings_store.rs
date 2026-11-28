//! Atomic, validated persistent settings store matching `config/settings.py`.

use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};

use na_core::error::ConfigError;
use na_core::settings::Settings;
use serde_json::{Map, Value};
use suite_platform::atomic_write_text;
use tracing::{info, warn};

pub struct SettingsManager {
    path: PathBuf,
    state: RwLock<Settings>,
    write_lock: Mutex<()>,
}

impl SettingsManager {
    pub fn new(path: PathBuf) -> Self {
        let manager = Self {
            path,
            state: RwLock::new(Settings::default()),
            write_lock: Mutex::new(()),
        };
        let _ = manager.load();
        manager
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Return a detached snapshot without blocking on disk writes.
    pub fn snapshot(&self) -> Settings {
        self.state
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Load and validate settings from disk; fall back to defaults on any corruption or I/O error.
    pub fn load(&self) -> Settings {
        let candidate = if !self.path.exists() {
            info!(
                "File impostazioni non trovato, uso default: {}",
                self.path.display()
            );
            Settings::default()
        } else {
            match fs::read_to_string(&self.path) {
                Ok(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(raw) => match Settings::from_raw_json(&raw) {
                        Ok((settings, unknown)) => {
                            if !unknown.is_empty() {
                                info!(
                                    "Ignoro chiavi impostazioni obsolete o sconosciute: {}",
                                    unknown.join(", ")
                                );
                            }
                            settings
                        }
                        Err(err) => {
                            warn!("Impostazioni non valide, reset ai default: {err}");
                            Settings::default()
                        }
                    },
                    Err(err) => {
                        warn!("Impostazioni corrotte, reset ai default: {err}");
                        Settings::default()
                    }
                },
                Err(err) => {
                    warn!("Impostazioni non leggibili, uso default: {err}");
                    Settings::default()
                }
            }
        };

        if let Ok(mut guard) = self.state.write() {
            *guard = candidate.clone();
        }
        candidate
    }

    fn persist_locked(&self, candidate: &Settings) -> Result<(), ConfigError> {
        candidate.validate()?;
        let json = serde_json::to_string_pretty(candidate).map_err(|e| {
            ConfigError::Storage(format!("Impossibile serializzare impostazioni: {e}"))
        })?;
        atomic_write_text(&self.path, &json)
            .map_err(|e| ConfigError::Storage(format!("Impossibile salvare le impostazioni: {e}")))
    }

    /// Validate and atomically persist JSON field changes before publishing in memory.
    pub fn update_json(&self, changes: &Map<String, Value>) -> Result<Settings, ConfigError> {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.snapshot();
        let candidate = current.with_json_changes(changes)?;
        self.persist_locked(&candidate)?;
        if let Ok(mut guard) = self.state.write() {
            *guard = candidate.clone();
        }
        Ok(candidate)
    }

    /// Validate and atomically persist a typed mutation closure before publishing in memory.
    pub fn update<F>(&self, mutate: F) -> Result<Settings, ConfigError>
    where
        F: FnOnce(&mut Settings),
    {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut candidate = self.snapshot();
        mutate(&mut candidate);
        candidate.validate()?;
        self.persist_locked(&candidate)?;
        if let Ok(mut guard) = self.state.write() {
            *guard = candidate.clone();
        }
        Ok(candidate)
    }

    pub fn reset(&self) -> Result<Settings, ConfigError> {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let candidate = Settings::default();
        self.persist_locked(&candidate)?;
        if let Ok(mut guard) = self.state.write() {
            *guard = candidate.clone();
        }
        Ok(candidate)
    }
}
