//! Infrastructure layer for News Aggregator:
//! - XDG paths & atomic JSON persistence (`paths`, `settings_store`, `feed_manager`)
//! - Pooled async HTTP client + lazy WAF fallback (`http`, `feed_fetcher`)
//! - Favicon discovery, bounded decoding & cache (`site_icon_service`, `icon_image`)
//! - Single-instance guard (`single_instance`)
//! - Rotating file logging & bounded log tail (`diagnostics`)
//! - Native Linux StatusNotifierItem tray, notifications & browser handoff (`desktop`)

pub mod desktop;
pub mod diagnostics;
pub mod feed_fetcher;
pub mod feed_manager;
pub mod http;
pub mod icon_image;
pub mod paths;
pub mod settings_store;
pub mod single_instance;
pub mod site_icon_service;
