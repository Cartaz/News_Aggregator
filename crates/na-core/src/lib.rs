//! Pure domain crate for News Aggregator.
//!
//! Contains zero UI, OS, D-Bus, filesystem, or network I/O dependencies.
//! All time-dependent operations accept an explicit `jiff::Timestamp` (with
//! convenience helpers using `Timestamp::now()`) so every invariant is 100%
//! deterministic and testable headless.

pub mod constants;
pub mod error;
pub mod feed_date;
pub mod feed_discovery;
pub mod feed_link_extractor;
pub mod feed_parser;
pub mod feed_serializer;
pub mod item_identity;
pub mod models;
pub mod refresh_state;
pub mod settings;
pub mod view_models;
