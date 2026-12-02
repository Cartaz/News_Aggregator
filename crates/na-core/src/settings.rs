//! Persisted user settings schema and strict validation.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::{FeedDefaults, UIConstraints};
use crate::error::ConfigError;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub refresh_interval_minutes: i64,
    pub max_items_per_feed: i64,
    pub mark_read_on_select: bool,
    pub show_unread_only: bool,
    pub font_scale_factor: f64,
    pub window_width: i32,
    pub window_height: i32,
    pub source_split_width: i32,
    pub notify_new_items: bool,
    pub close_to_tray: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            refresh_interval_minutes: 15,
            max_items_per_feed: FeedDefaults::MAX_ITEMS_PER_FEED as i64,
            mark_read_on_select: true,
            show_unread_only: false,
            font_scale_factor: 1.0,
            window_width: UIConstraints::WINDOW_DEFAULT_WIDTH,
            window_height: UIConstraints::WINDOW_DEFAULT_HEIGHT,
            source_split_width: UIConstraints::SOURCE_LIST_MIN_WIDTH,
            notify_new_items: false,
            close_to_tray: true,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.font_scale_factor.is_finite() {
            return Err(ConfigError::Validation(
                "font_scale_factor deve essere un numero finito".to_string(),
            ));
        }
        if !(UIConstraints::WINDOW_MIN_WIDTH..=UIConstraints::WINDOW_MAX_DIMENSION)
            .contains(&self.window_width)
        {
            return Err(ConfigError::Validation(
                "window_width fuori dai limiti della finestra".to_string(),
            ));
        }
        if !(UIConstraints::WINDOW_MIN_HEIGHT..=UIConstraints::WINDOW_MAX_DIMENSION)
            .contains(&self.window_height)
        {
            return Err(ConfigError::Validation(
                "window_height fuori dai limiti della finestra".to_string(),
            ));
        }
        if !(UIConstraints::SOURCE_LIST_MIN_WIDTH..=UIConstraints::SOURCE_LIST_MAX_WIDTH)
            .contains(&self.source_split_width)
        {
            return Err(ConfigError::Validation(
                "source_split_width fuori dai limiti della sidebar".to_string(),
            ));
        }
        if self.refresh_interval_minutes < 1 {
            return Err(ConfigError::Validation(
                "refresh_interval_minutes deve essere >= 1".to_string(),
            ));
        }
        if self.refresh_interval_minutes > FeedDefaults::MAX_REFRESH_INTERVAL_MINUTES {
            return Err(ConfigError::Validation(
                "refresh_interval_minutes supera il limite del timer".to_string(),
            ));
        }
        if self.max_items_per_feed < 1
            || self.max_items_per_feed > FeedDefaults::MAX_SUPPORTED_ITEMS_PER_FEED as i64
        {
            return Err(ConfigError::Validation(
                "max_items_per_feed deve essere tra 1 e 500".to_string(),
            ));
        }
        if !(UIConstraints::FONT_SCALE_MIN..=UIConstraints::FONT_SCALE_MAX)
            .contains(&self.font_scale_factor)
        {
            return Err(ConfigError::Validation(
                "font_scale_factor deve essere tra 0.5 e 2.0".to_string(),
            ));
        }
        Ok(())
    }

    /// Build a validated candidate from a raw JSON value while tolerating
    /// obsolete/unknown keys and enforcing strict JSON types (e.g. rejecting
    /// strings, booleans, floats for integer fields).
    pub fn from_raw_json(raw: &Value) -> Result<(Self, Vec<String>), ConfigError> {
        let Some(map) = raw.as_object() else {
            return Err(ConfigError::Validation(
                "Il file impostazioni deve contenere un oggetto JSON".to_string(),
            ));
        };

        let mut candidate = Self::default();
        let mut unknown: Vec<String> = Vec::new();
        for (key, val) in map {
            match key.as_str() {
                "refresh_interval_minutes" => {
                    candidate.refresh_interval_minutes = parse_strict_i64(key, val)?;
                }
                "max_items_per_feed" => {
                    candidate.max_items_per_feed = parse_strict_i64(key, val)?;
                }
                "window_width" => {
                    let v = parse_strict_i64(key, val)?;
                    candidate.window_width = i32::try_from(v).map_err(|_| {
                        ConfigError::Validation(
                            "window_width fuori dai limiti della finestra".to_string(),
                        )
                    })?;
                }
                "window_height" => {
                    let v = parse_strict_i64(key, val)?;
                    candidate.window_height = i32::try_from(v).map_err(|_| {
                        ConfigError::Validation(
                            "window_height fuori dai limiti della finestra".to_string(),
                        )
                    })?;
                }
                "source_split_width" => {
                    let v = parse_strict_i64(key, val)?;
                    candidate.source_split_width = i32::try_from(v).map_err(|_| {
                        ConfigError::Validation(
                            "source_split_width fuori dai limiti della sidebar".to_string(),
                        )
                    })?;
                }
                "mark_read_on_select" => {
                    candidate.mark_read_on_select = parse_strict_bool(key, val)?;
                }
                "show_unread_only" => {
                    candidate.show_unread_only = parse_strict_bool(key, val)?;
                }
                "notify_new_items" => {
                    candidate.notify_new_items = parse_strict_bool(key, val)?;
                }
                "close_to_tray" => {
                    candidate.close_to_tray = parse_strict_bool(key, val)?;
                }
                "font_scale_factor" => {
                    candidate.font_scale_factor = parse_strict_f64(key, val)?;
                }
                _ => unknown.push(key.clone()),
            }
        }
        unknown.sort();
        candidate.validate()?;
        Ok((candidate, unknown))
    }
}

fn parse_strict_i64(name: &str, val: &Value) -> Result<i64, ConfigError> {
    let Some(num) = val.as_number() else {
        return Err(ConfigError::Validation(format!(
            "{name} deve essere un intero"
        )));
    };
    if let Some(i) = num.as_i64() {
        return Ok(i);
    }
    if num.as_u64().is_some() {
        return Err(ConfigError::Validation(format!(
            "{name} fuori dai limiti consentiti"
        )));
    }
    // Floating-point JSON number (e.g. 3.5 or 1e30)
    Err(ConfigError::Validation(format!(
        "{name} deve essere un intero"
    )))
}

fn parse_strict_bool(name: &str, val: &Value) -> Result<bool, ConfigError> {
    val.as_bool()
        .ok_or_else(|| ConfigError::Validation(format!("{name} deve essere un booleano")))
}

fn parse_strict_f64(name: &str, val: &Value) -> Result<f64, ConfigError> {
    let Some(num) = val.as_number() else {
        return Err(ConfigError::Validation(format!(
            "{name} deve essere un numero finito"
        )));
    };
    let f = num
        .as_f64()
        .ok_or_else(|| ConfigError::Validation(format!("{name} deve essere un numero finito")))?;
    if !f.is_finite() {
        return Err(ConfigError::Validation(format!(
            "{name} deve essere un numero finito"
        )));
    }
    Ok(f)
}
