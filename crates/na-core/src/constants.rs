//! Global application constants, defaults, and UI constraints.

/// Identifying metadata for the application.
pub struct AppMeta;

impl AppMeta {
    pub const NAME: &'static str = "news-aggregator";
    pub const DISPLAY_NAME: &'static str = "News Aggregator";
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
}

/// Defaults and hard bounds for feed fetching, parsing, and caching.
pub struct FeedDefaults;

impl FeedDefaults {
    pub const MAX_ITEMS_PER_FEED: usize = 50;
    pub const MAX_SUPPORTED_ITEMS_PER_FEED: usize = 500;
    pub const REQUEST_TIMEOUT_SECONDS: u64 = 15;
    pub const REFRESH_MAX_WORKERS: usize = 32;
    pub const MAX_CONCURRENT_PER_HOST: usize = 4;
    pub const USER_AGENT: &'static str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
        (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
    pub const MAX_SUMMARY_LENGTH: usize = 800;
    pub const MAX_ITEM_AGE_HOURS: i64 = 48;
    pub const MAX_FEED_BYTES: usize = 10 * 1024 * 1024;
    pub const HTML_DISCOVERY_LIMIT: usize = 512 * 1024;
    pub const ICON_MAX_BYTES: usize = 1024 * 1024;
    pub const ICON_MISS_TTL_SECONDS: u64 = 6 * 60 * 60;
    pub const MAX_FEED_CANDIDATES: usize = 5;
    pub const MAX_ICON_CANDIDATES: usize = 4;
    /// Upper bound accepted by earlier releases; kept so their settings still load.
    pub const MAX_REFRESH_INTERVAL_MINUTES: i64 = 153_722_867;
}

/// Window and layout dimension bounds.
pub struct UIConstraints;

impl UIConstraints {
    pub const WINDOW_MIN_WIDTH: i32 = 900;
    pub const WINDOW_MIN_HEIGHT: i32 = 600;
    pub const WINDOW_DEFAULT_WIDTH: i32 = 1280;
    pub const WINDOW_DEFAULT_HEIGHT: i32 = 800;
    pub const WINDOW_MAX_DIMENSION: i32 = 32_768;

    pub const SOURCE_LIST_MIN_WIDTH: i32 = 240;
    pub const SOURCE_LIST_MAX_WIDTH: i32 = 480;

    pub const MAX_VIEWPORT_TEXT_SCALE: f32 = 1.16;
}
