//! Atomic, validated persistent settings store.

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};

use na_core::error::ConfigError;
use na_core::settings::Settings;
use serde_json::Value;
use suite_platform::atomic_write_text;
use tracing::{info, warn};

use crate::paths::back_up_damaged_file;

pub struct SettingsManager {
    path: PathBuf,
    state: RwLock<Settings>,
    write_lock: Mutex<()>,
    /// Set when a damaged file could not be copied: it must not be overwritten.
    read_only: bool,
}

impl SettingsManager {
    pub fn new(path: PathBuf) -> Self {
        let mut manager = Self {
            path,
            state: RwLock::new(Settings::default()),
            write_lock: Mutex::new(()),
            read_only: false,
        };
        manager.load();
        manager
    }

    /// Return a detached snapshot without blocking on disk writes.
    pub fn snapshot(&self) -> Settings {
        self.state
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Load and validate settings from disk; fall back to defaults on any corruption
    /// or I/O error, keeping a copy of the damaged file.
    fn load(&mut self) {
        match self.read_file() {
            Ok(Some(settings)) => {
                *self.state.get_mut().unwrap_or_else(|e| e.into_inner()) = settings
            }
            Ok(None) => info!(
                "File impostazioni non trovato, uso default: {}",
                self.path.display()
            ),
            Err(err) => {
                warn!("Impostazioni non valide, reset ai default: {err}");
                match back_up_damaged_file(&self.path) {
                    Ok(backup) => warn!("Copia conservata in {}", backup.display()),
                    Err(err) => {
                        warn!("Copia non riuscita, impostazioni in sola lettura: {err}");
                        self.read_only = true;
                    }
                }
            }
        }
    }

    fn read_file(&self) -> Result<Option<Settings>, String> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.to_string()),
        };
        let raw: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let (settings, unknown) = Settings::from_raw_json(&raw).map_err(|e| e.to_string())?;
        if !unknown.is_empty() {
            info!(
                "Ignoro chiavi impostazioni obsolete o sconosciute: {}",
                unknown.join(", ")
            );
        }
        Ok(Some(settings))
    }

    fn persist_locked(&self, candidate: &Settings) -> Result<(), ConfigError> {
        if self.read_only {
            return Err(ConfigError::Storage(format!(
                "Il file {} non è leggibile e non viene sovrascritto",
                self.path.display()
            )));
        }
        candidate.validate()?;
        let json = serde_json::to_string_pretty(candidate).map_err(|e| {
            ConfigError::Storage(format!("Impossibile serializzare impostazioni: {e}"))
        })?;
        atomic_write_text(&self.path, &json)
            .map_err(|e| ConfigError::Storage(format!("Impossibile salvare le impostazioni: {e}")))
    }

    /// Validate and atomically persist a typed mutation closure before publishing in memory.
    pub fn update<F>(&self, mutate: F) -> Result<Settings, ConfigError>
    where
        F: FnOnce(&mut Settings),
    {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut candidate = self.snapshot();
        mutate(&mut candidate);
        self.persist_locked(&candidate)?;
        if let Ok(mut guard) = self.state.write() {
            *guard = candidate.clone();
        }
        Ok(candidate)
    }
}
