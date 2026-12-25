//! Elm MVU `iced::daemon` application shell for News Aggregator.
//!
//! - Close-to-tray destroys the Wayland window (`window::close`) so idle tray PSS
//!   drops below 14 MiB while keeping auto-refresh, tray badge, and D-Bus alerts alive.
//! - Zero busy-polling timers: tray commands, feed events, and POSIX `SIGINT`/`SIGTERM`
//!   all suspend on async channels/signals (0.0% idle CPU).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::{self, Key, Modifiers};
use iced::widget::{
    self, Space, column, container, image as iced_image, mouse_area, operation, row, scrollable,
    text, text_input,
};
use iced::{
    Alignment, Background, Border, Color, Element, Length, Size, Subscription, Task, event, window,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use na_core::constants::{AppMeta, UIConstraints};
use na_core::feed_link_extractor::origin_for_urls;
use na_core::models::{CatalogSummary, FeedItem, FeedSource, FeedSourceSummary, MarkReadOutcome};
use na_core::refresh_state::{RefreshScope, RefreshState};
use na_core::settings::Settings;
use na_core::view_models::{
    ArticleRowData, ScopeKind, SourceRowData, filter_article_indices_into, format_relative_time,
    normalize_user_url, previous_article_to_mark_read, viewport_text_scale,
};
use na_infra::desktop::{
    TrayCommand, TrayService, create_notifier, notify_new_items, open_external_url,
};
use na_infra::diagnostics::read_log_tail;
use na_infra::feed_manager::{FeedEvent, FeedManager, RefreshAllReport};
use na_infra::http::ReqwestHttpClient;
use na_infra::paths::AppPaths;
use na_infra::settings_store::SettingsManager;
use na_infra::single_instance::{InstanceGuard, next_show_request};
use na_infra::site_icon_service::SiteIconService;
use suite_dbus::DesktopNotifier;
use suite_ui::{ThemeTokens, neu_inset, neu_raised_soft, styles, window_root};
use tokio::sync::mpsc as tokio_mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};
use unicode_width::UnicodeWidthChar;

use crate::icons::{APP_ICON_SVG, AccentIconCache, build_window_icon};
use crate::widgets::{
    ACCENT_BORDER, ACCENT_LINE, TEXT_MUTED, divider_line, elide_right, fit_text, font_bold,
    font_mono, font_regular, font_semibold, live_panel, modal_host, modal_panel_size,
    modal_surface, neu_btn, neu_icon_btn, neu_text_field, neu_toggle, scaled_px, toast_overlay,
};

/// Article row height at the default text size, without its divider.
const ROW_HEIGHT: f32 = 72.0;

#[derive(Debug, Clone)]
pub struct AppFlags {
    pub autostart: bool,
    pub enable_tray: bool,
    pub start_hidden: bool,
}

#[derive(Debug, Clone)]
pub enum ModalState {
    AddFeed {
        url: String,
        title: String,
    },
    EditFeed {
        source_id: String,
        title: String,
        category: String,
        url: String,
        enabled: bool,
    },
    RemoveFeed {
        source_id: String,
        title: String,
    },
    Settings {
        interval: i64,
        auto_read: bool,
        notify: bool,
        close_to_tray: bool,
        scale: f64,
    },
    LogViewer {
        path: String,
        raw_lines: Vec<String>,
        wrapped_lines: Vec<String>,
        /// Columns `wrapped_lines` were wrapped at.
        columns: usize,
        scroll_y: f32,
        viewport_h: f32,
    },
}

#[derive(Debug, Clone)]
struct ToastState {
    title: String,
    message: String,
    is_error: bool,
    generation: u64,
}

#[derive(Debug, Clone)]
pub enum Message {
    WindowOpened(window::Id),
    WindowResized(window::Id, Size),
    CloseRequested(window::Id),
    GeometrySettled(u64),

    // Keyboard & mouse
    KeyPressed(Key, Modifiers),
    SidebarDragStart,
    SidebarMouseMoved(f32),
    SidebarDragEnd,
    SidebarStepResize(i32),

    // Navigation & selection
    SelectSource(usize),
    SelectArticle(usize),
    ArticleListScrolled(scrollable::Viewport),
    SearchChanged(String),
    ToggleUnreadOnly,
    OpenSelectedArticle,
    MarkSelectedRead,

    // Refresh
    RefreshAll,
    RefreshSelectedFeed,
    AutoRefreshTick,
    RelativeTimeTick,
    RefreshAllCompleted(RefreshAllReport),
    RefreshFeedCompleted(Result<usize, String>),

    // Modals
    OpenAddFeed,
    OpenEditFeed,
    OpenRemoveFeed,
    OpenSettings,
    OpenLog,
    /// Log path, its lines, and those lines wrapped at the given number of columns.
    LogLoaded(String, Vec<String>, Vec<String>, usize),
    LogScrolled(scrollable::Viewport),
    CloseModal,

    // Modal inputs & submits
    AddUrlChanged(String),
    AddTitleChanged(String),
    SubmitAddFeed,
    AddFeedCompleted(Result<FeedSource, String>),

    EditTitleChanged(String),
    EditCategoryChanged(String),
    EditToggleEnabled,
    SubmitEditFeed,
    EditFeedCompleted(Result<FeedSource, String>),

    SubmitRemoveFeed,
    RemoveFeedCompleted(Result<(), String>),

    SettingsIntervalChanged(i64),
    SettingsToggleAutoRead,
    SettingsToggleNotify,
    SettingsToggleCloseToTray,
    SettingsScaleDelta(f64),
    SubmitSettings,
    SettingsSaved(Result<Settings, String>),
    PrefsSaved(Result<(), String>),

    CopyLog,

    // Background events
    FeedEventReceived(FeedEvent),
    SiteIconResolved(String, PathBuf),
    SiteIconMissed(String),
    TrayCommandReceived(TrayCommand),
    ToastExpired(u64),
    HideToTray,
    ForceQuit,
    PosixSignal,
}

pub struct NewsApp {
    paths: AppPaths,
    settings_mgr: Arc<SettingsManager>,
    settings: Settings,
    feed_mgr: Arc<FeedManager>,
    icon_svc: Arc<SiteIconService>,
    notifier: DesktopNotifier,
    tray: Option<TrayService>,
    tray_rx: Arc<Mutex<Option<tokio_mpsc::UnboundedReceiver<TrayCommand>>>>,
    /// Keeps the data directory locked until the process ends.
    _instance: InstanceGuard,
    instance_socket: Arc<Mutex<Option<UnixDatagram>>>,

    main_window: Option<window::Id>,
    /// False while `main_window` is still being created.
    window_ready: bool,
    window_size: Size,
    geometry_gen: u64,
    /// The window size changed less than 250 ms ago.
    window_resizing: bool,

    sidebar_width: f32,
    sidebar_dragging: bool,
    /// Latest unread filter, sidebar width and window size to save. Each save reads them
    /// while holding the settings write lock, so the last one to run writes the newest.
    wanted_prefs: Arc<Mutex<Settings>>,
    sidebar_drag_anchor_x: Option<f32>,
    sidebar_drag_start_width: f32,

    scope_kind: ScopeKind,
    scope_id: String,
    scope_title: String,
    source_rows: Vec<SourceRowData>,
    source_row_index: HashMap<String, usize>,
    category_row_index: HashMap<String, usize>,
    source_category: HashMap<String, String>,
    total_unread: usize,
    selected_source_row: usize,

    all_articles: Vec<ArticleRowData>,
    visible_article_indices: Vec<usize>,
    article_scroll_id: widget::Id,
    log_scroll_id: widget::Id,
    detail_scroll_id: widget::Id,
    article_scroll_y: f32,
    article_viewport_h: f32,
    /// Row at the top of the list while the window is being resized.
    resize_anchor_row: Option<f32>,
    selected_article_id: Option<String>,
    selected_article: Option<FeedItem>,
    selected_article_source: String,
    search_query: String,
    unread_only: bool,
    search_input_id: widget::Id,

    refresh_state: RefreshState,
    refresh_cancel: Option<CancellationToken>,
    /// Automatic refreshes must not interrupt the user with a toast.
    refresh_requested_by_user: bool,
    pending_icons: HashSet<String>,
    /// Problem found at startup, shown as soon as a window is open.
    startup_problem: Option<String>,

    modal: Option<ModalState>,
    modal_busy: bool,
    toast: Option<ToastState>,
    toast_gen: u64,

    icons: AccentIconCache,
    shutting_down: bool,
    now_cache: Timestamp,
}

impl NewsApp {
    pub fn new(
        flags: AppFlags,
        paths: AppPaths,
        mut instance: InstanceGuard,
    ) -> (Self, Task<Message>) {
        info!("Avvio {} v{}", AppMeta::NAME, AppMeta::VERSION);

        let settings_mgr = Arc::new(SettingsManager::new(paths.settings_file.clone()));
        let settings = settings_mgr.snapshot();

        let http: Arc<dyn na_infra::http::HttpClient> =
            Arc::new(ReqwestHttpClient::new().unwrap_or_else(|e| {
                error!("Errore inizializzazione client HTTP: {e}");
                eprintln!("Errore inizializzazione client HTTP: {e}");
                std::process::exit(1);
            }));
        let feed_mgr = FeedManager::new(paths.feeds_file.clone(), Arc::clone(&http));
        let _ = feed_mgr.set_max_items_per_feed(settings.max_items_per_feed as usize);
        let startup_problem = feed_mgr.load_problem().map(str::to_string);
        let icon_svc = SiteIconService::new(paths.site_icon_cache_dir.clone(), http);
        let notifier = create_notifier();

        let (tray, tray_rx) = if flags.enable_tray {
            let (t, rx) = TrayService::start(APP_ICON_SVG);
            (Some(t), Some(rx))
        } else {
            (None, None)
        };

        let window_size = Size::new(settings.window_width as f32, settings.window_height as f32);
        let sidebar_width = (settings.source_split_width as f32).clamp(
            UIConstraints::SOURCE_LIST_MIN_WIDTH as f32,
            UIConstraints::SOURCE_LIST_MAX_WIDTH as f32,
        );

        let mut app = Self {
            paths,
            settings_mgr,
            unread_only: settings.show_unread_only,
            settings,
            feed_mgr,
            icon_svc,
            notifier,
            tray,
            tray_rx: Arc::new(Mutex::new(tray_rx)),
            instance_socket: Arc::new(Mutex::new(instance.take_socket())),
            _instance: instance,
            main_window: None,
            window_ready: false,
            window_size,
            geometry_gen: 0,
            window_resizing: false,
            sidebar_width,
            sidebar_dragging: false,
            wanted_prefs: Arc::new(Mutex::new(Settings::default())),
            sidebar_drag_anchor_x: None,
            sidebar_drag_start_width: sidebar_width,
            scope_kind: ScopeKind::All,
            scope_id: String::new(),
            scope_title: "Tutti gli articoli".to_string(),
            source_rows: Vec::new(),
            source_row_index: HashMap::new(),
            category_row_index: HashMap::new(),
            source_category: HashMap::new(),
            total_unread: 0,
            selected_source_row: 0,
            all_articles: Vec::new(),
            visible_article_indices: Vec::new(),
            article_scroll_id: widget::Id::unique(),
            log_scroll_id: widget::Id::unique(),
            detail_scroll_id: widget::Id::unique(),
            article_scroll_y: 0.0,
            article_viewport_h: 650.0,
            resize_anchor_row: None,
            selected_article_id: None,
            selected_article: None,
            selected_article_source: String::new(),
            search_query: String::new(),
            search_input_id: widget::Id::unique(),
            refresh_state: RefreshState::default(),
            refresh_cancel: None,
            refresh_requested_by_user: false,
            pending_icons: HashSet::new(),
            startup_problem,
            modal: None,
            modal_busy: false,
            toast: None,
            toast_gen: 0,
            icons: AccentIconCache::new(),
            shutting_down: false,
            now_cache: Timestamp::now(),
        };

        let mut tasks = Vec::new();
        let icon_tasks = app.sync_all();
        tasks.push(icon_tasks);

        // Without a tray a hidden application could never be shown again.
        if !flags.start_hidden || !app.tray_available() {
            tasks.push(app.open_window());
        }

        if flags.autostart {
            tasks.push(app.start_refresh_all(false));
        }

        (app, Task::batch(tasks))
    }

    fn window_settings(settings: &Settings) -> window::Settings {
        window::Settings {
            size: Size::new(settings.window_width as f32, settings.window_height as f32),
            min_size: Some(Size::new(
                UIConstraints::WINDOW_MIN_WIDTH as f32,
                UIConstraints::WINDOW_MIN_HEIGHT as f32,
            )),
            icon: build_window_icon(),
            exit_on_close_request: false,
            platform_specific: window::settings::PlatformSpecific {
                application_id: AppMeta::NAME.to_string(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn tray_available(&self) -> bool {
        self.tray.as_ref().is_some_and(TrayService::is_available)
    }

    /// The id is stored right away so a second request cannot open another window.
    fn open_window(&mut self) -> Task<Message> {
        let (id, open_task) = window::open(Self::window_settings(&self.settings));
        self.main_window = Some(id);
        self.window_ready = false;
        // A drag begun in the previous window never receives its release.
        self.sidebar_dragging = false;
        self.sidebar_drag_anchor_x = None;
        // The new window's list starts from the top.
        self.article_scroll_y = 0.0;
        self.resize_anchor_row = None;
        self.window_resizing = false;
        open_task.map(Message::WindowOpened)
    }

    fn close_window(&mut self, id: window::Id) -> Task<Message> {
        if self.main_window == Some(id) {
            self.main_window = None;
        }
        window::close(id)
    }

    pub fn title(&self, _window: window::Id) -> String {
        AppMeta::DISPLAY_NAME.to_string()
    }

    pub fn theme(&self, _window: window::Id) -> iced::Theme {
        suite_ui::theme::app_theme()
    }

    fn font_scale(&self) -> f32 {
        (self.settings.font_scale_factor as f32) * viewport_text_scale(self.window_size.width)
    }

    fn compact_layout(&self) -> bool {
        self.window_size.width < 1180.0
    }

    fn dense_layout(&self) -> bool {
        self.window_size.width < 1020.0
    }

    /// True while outer shell panels should use a lightweight vector bevel instead of
    /// full Gaussian SDF shadow bitmaps: during active sidebar drag or live window resize
    /// (settled 250ms after the last resize event) so intermediate dimensions never thrash
    /// `SHADOW_CACHE` or upload throwaway GPU shadow textures.
    fn live_resizing(&self) -> bool {
        self.sidebar_dragging || self.window_resizing
    }

    fn effective_sidebar_width(&self) -> f32 {
        let fs = self.font_scale();
        if self.dense_layout() {
            fit_text(210.0, fs).max(Self::inspector_min_width(fs))
        } else if self.compact_layout() {
            fit_text(220.0, fs).max(Self::inspector_min_width(fs))
        } else {
            self.sidebar_width.max(self.sidebar_min_width())
        }
    }

    /// The three inspector buttons must keep their labels on one line.
    fn inspector_min_width(fs: f32) -> f32 {
        13.5 * scaled_px(10.0, fs) + 80.0
    }

    fn sidebar_min_width(&self) -> f32 {
        let fs = self.font_scale();
        fit_text(UIConstraints::SOURCE_LIST_MIN_WIDTH as f32, fs).max(Self::inspector_min_width(fs))
    }

    /// Chosen width after moving the edge seen on screen by `delta`. Large text
    /// can show the sidebar wider than chosen: that alone never changes the choice.
    fn resized_sidebar(&self, chosen: f32, delta: f32) -> f32 {
        let min = self.sidebar_min_width();
        let shown = chosen.max(min) + delta;
        let narrowest = UIConstraints::SOURCE_LIST_MIN_WIDTH as f32;
        let width = if shown > min { shown } else { chosen + delta };
        width.clamp(narrowest, UIConstraints::SOURCE_LIST_MAX_WIDTH as f32)
    }

    /// Article row height plus its divider.
    fn row_pitch(&self) -> f32 {
        fit_text(ROW_HEIGHT, self.font_scale()) + 1.0
    }

    fn sync_all(&mut self) -> Task<Message> {
        self.now_cache = Timestamp::now();
        let summary = self.feed_mgr.get_source_summaries(self.now_cache);
        let icon_task = self.rebuild_sources(&summary);
        self.reload_articles(&summary.sources);
        self.restore_selected_article();
        self.update_tray_badge();
        icon_task
    }

    fn sync_navigation(&mut self) -> Task<Message> {
        self.now_cache = Timestamp::now();
        let summary = self.feed_mgr.get_source_summaries(self.now_cache);
        let icon_task = self.rebuild_sources(&summary);
        self.update_tray_badge();
        icon_task
    }

    fn update_tray_badge(&mut self) {
        if let Some(tray) = self.tray.as_mut() {
            tray.set_unread_count(self.total_unread);
        }
    }

    fn decrement_unread_in_place(&mut self, source_id: &str) -> Task<Message> {
        let Some(&feed_idx) = self.source_row_index.get(source_id) else {
            return self.sync_navigation();
        };
        let Some(feed_row) = self.source_rows.get_mut(feed_idx) else {
            return self.sync_navigation();
        };
        feed_row.unread_count = feed_row.unread_count.saturating_sub(1);
        self.total_unread = self.total_unread.saturating_sub(1);
        if let Some(all_row) = self.source_rows.first_mut()
            && all_row.kind == ScopeKind::All
        {
            all_row.unread_count = all_row.unread_count.saturating_sub(1);
        }
        if let Some(cat) = self.source_category.get(source_id)
            && !cat.is_empty()
            && let Some(&cat_idx) = self.category_row_index.get(cat)
            && let Some(cat_row) = self.source_rows.get_mut(cat_idx)
        {
            cat_row.unread_count = cat_row.unread_count.saturating_sub(1);
        }
        self.update_tray_badge();
        Task::none()
    }

    fn sync_single_source(&mut self, source_id: &str) -> Task<Message> {
        let Some(&feed_idx) = self.source_row_index.get(source_id) else {
            return self.sync_navigation();
        };
        let Ok(summary) = self.feed_mgr.get_source_summary(source_id, self.now_cache) else {
            return self.sync_navigation();
        };
        let cached_cat = self
            .source_category
            .get(source_id)
            .map(String::as_str)
            .unwrap_or("");
        if cached_cat != summary.category {
            return self.sync_navigation();
        }

        let local_tz = TimeZone::system();
        let status = format_source_status(summary.enabled, summary.last_updated, &local_tz);
        let title_str = summary.display_title();
        let (old_unread, need_icon_check) = {
            let Some(row) = self.source_rows.get_mut(feed_idx) else {
                return self.sync_navigation();
            };
            let old = row.unread_count;
            row.unread_count = summary.unread_count;
            if row.title != title_str {
                row.title.clear();
                row.title.push_str(title_str);
            }
            if row.status != status {
                row.status = status;
            }
            if row.error != summary.last_error {
                row.error.clear();
                row.error.push_str(&summary.last_error);
            }
            (
                old,
                row.icon_path.is_none() && !self.pending_icons.contains(source_id),
            )
        };

        if self.scope_kind == ScopeKind::Feed
            && self.scope_id == source_id
            && self.scope_title != title_str
        {
            self.scope_title.clear();
            self.scope_title.push_str(title_str);
        }

        let new_unread = summary.unread_count;
        if new_unread != old_unread {
            let apply_delta = |v: &mut usize| {
                if new_unread >= old_unread {
                    *v = v.saturating_add(new_unread - old_unread);
                } else {
                    *v = v.saturating_sub(old_unread - new_unread);
                }
            };
            apply_delta(&mut self.total_unread);
            if let Some(all_row) = self.source_rows.first_mut()
                && all_row.kind == ScopeKind::All
            {
                apply_delta(&mut all_row.unread_count);
            }
            if !summary.category.is_empty()
                && let Some(&cat_idx) = self.category_row_index.get(&summary.category)
                && let Some(cat_row) = self.source_rows.get_mut(cat_idx)
            {
                apply_delta(&mut cat_row.unread_count);
            }
            self.update_tray_badge();
        }

        if need_icon_check
            && let Some(origin) = origin_for_urls(&summary.url, &summary.resolved_feed_url)
        {
            if let Some(p) = self.icon_svc.cached_icon_for_origin(&origin) {
                let s = p.display().to_string();
                self.icons.ensure_favicon(&s);
                if let Some(row) = self.source_rows.get_mut(feed_idx) {
                    row.icon_path = Some(s);
                }
            } else if !self.icon_svc.is_recently_missed_origin(&origin)
                && self.pending_icons.insert(summary.id.clone())
            {
                let svc = Arc::clone(&self.icon_svc);
                let sid = summary.id;
                return Task::perform(
                    async move { (sid, svc.resolve_for_origin(&origin).await) },
                    |(id, opt)| match opt {
                        Some(path) => Message::SiteIconResolved(id, path),
                        None => Message::SiteIconMissed(id),
                    },
                );
            }
        }

        Task::none()
    }

    fn rebuild_sources(&mut self, summary: &CatalogSummary) -> Task<Message> {
        let feeds = &summary.sources;
        let categories = &summary.categories;
        self.total_unread = summary.total_unread;

        match self.scope_kind {
            ScopeKind::Feed => {
                if let Some(f) = feeds.iter().find(|f| f.id == self.scope_id) {
                    self.scope_title = f.display_title().to_string();
                } else {
                    self.scope_kind = ScopeKind::All;
                    self.scope_id.clear();
                }
            }
            ScopeKind::Category => {
                if !categories.contains(&self.scope_id) {
                    self.scope_kind = ScopeKind::All;
                    self.scope_id.clear();
                }
            }
            ScopeKind::All => {}
        }
        if self.scope_kind == ScopeKind::All {
            self.scope_title = "Tutti gli articoli".to_string();
        }

        let mut unread_by_cat: HashMap<&str, usize> = HashMap::with_capacity(categories.len());
        for f in feeds {
            if !f.category.is_empty() {
                *unread_by_cat.entry(f.category.as_str()).or_insert(0) += f.unread_count;
            }
        }

        self.source_row_index.clear();
        self.source_row_index.reserve(feeds.len());
        self.category_row_index.clear();
        self.category_row_index.reserve(categories.len());
        self.source_category.clear();
        self.source_category.reserve(feeds.len());

        let mut rows = Vec::with_capacity(1 + categories.len() + feeds.len());
        rows.push(SourceRowData {
            kind: ScopeKind::All,
            identifier: String::new(),
            title: "Tutti gli articoli".to_string(),
            unread_count: summary.total_unread,
            selected: self.scope_kind == ScopeKind::All,
            status: String::new(),
            error: String::new(),
            first_feed: false,
            icon_path: None,
        });

        for cat in categories {
            let row_idx = rows.len();
            self.category_row_index.insert(cat.clone(), row_idx);
            rows.push(SourceRowData {
                kind: ScopeKind::Category,
                identifier: cat.clone(),
                title: cat.clone(),
                unread_count: unread_by_cat.get(cat.as_str()).copied().unwrap_or(0),
                selected: self.scope_kind == ScopeKind::Category && self.scope_id == *cat,
                status: String::new(),
                error: String::new(),
                first_feed: false,
                icon_path: None,
            });
        }

        let mut missing_icons: Vec<(String, String)> = Vec::new();
        let local_tz = TimeZone::system();
        for (idx, feed) in feeds.iter().enumerate() {
            let status = format_source_status(feed.enabled, feed.last_updated, &local_tz);
            let icon_path = match origin_for_urls(&feed.url, &feed.resolved_feed_url) {
                Some(origin) => match self.icon_svc.cached_icon_for_origin(&origin) {
                    Some(p) => {
                        let s = p.display().to_string();
                        self.icons.ensure_favicon(&s);
                        Some(s)
                    }
                    None => {
                        if !self.icon_svc.is_recently_missed_origin(&origin)
                            && self.pending_icons.insert(feed.id.clone())
                        {
                            missing_icons.push((feed.id.clone(), origin));
                        }
                        None
                    }
                },
                None => None,
            };
            let row_idx = rows.len();
            self.source_row_index.insert(feed.id.clone(), row_idx);
            self.source_category
                .insert(feed.id.clone(), feed.category.clone());
            rows.push(SourceRowData {
                kind: ScopeKind::Feed,
                identifier: feed.id.clone(),
                title: feed.display_title().to_string(),
                unread_count: feed.unread_count,
                selected: self.scope_kind == ScopeKind::Feed && self.scope_id == feed.id,
                status,
                error: feed.last_error.clone(),
                first_feed: idx == 0,
                icon_path,
            });
        }

        let selected = rows
            .iter()
            .position(|r| r.kind == self.scope_kind && r.identifier == self.scope_id)
            .unwrap_or(0);
        self.source_rows = rows;
        self.selected_source_row = selected;

        if missing_icons.is_empty() {
            return Task::none();
        }

        let svc = Arc::clone(&self.icon_svc);
        Task::batch(missing_icons.into_iter().map(move |(sid, origin)| {
            let s = Arc::clone(&svc);
            Task::perform(
                async move { (sid, s.resolve_for_origin(&origin).await) },
                |(id, opt)| match opt {
                    Some(path) => Message::SiteIconResolved(id, path),
                    None => Message::SiteIconMissed(id),
                },
            )
        }))
    }

    fn reload_articles(&mut self, feeds: &[FeedSourceSummary]) {
        let titles: HashMap<&str, &str> = feeds
            .iter()
            .map(|f| (f.id.as_str(), f.display_title()))
            .collect();
        let items = match self.scope_kind {
            ScopeKind::All => self.feed_mgr.get_all_items(500, self.now_cache),
            ScopeKind::Category => {
                self.feed_mgr
                    .get_items_by_category(&self.scope_id, 500, self.now_cache)
            }
            ScopeKind::Feed => self
                .feed_mgr
                .get_items_for_feed(&self.scope_id, 500, self.now_cache)
                .unwrap_or_default(),
        };

        self.all_articles = items
            .into_iter()
            .map(|item| {
                let source_title = titles
                    .get(item.source_id.as_str())
                    .map(|t| (*t).to_string())
                    .unwrap_or_else(|| item.source_id.clone());
                ArticleRowData { item, source_title }
            })
            .collect();

        self.apply_article_filter();
    }

    fn apply_article_filter(&mut self) {
        filter_article_indices_into(
            &self.all_articles,
            &self.search_query,
            self.unread_only,
            &mut self.visible_article_indices,
        );
    }

    fn restore_selected_article(&mut self) {
        let Some(ref sel_id) = self.selected_article_id else {
            self.selected_article = None;
            self.selected_article_source.clear();
            return;
        };
        if let Some(row) = self
            .visible_article_indices
            .iter()
            .map(|&idx| &self.all_articles[idx])
            .find(|r| r.item.id == *sel_id)
        {
            self.selected_article = Some(row.item.clone());
            self.selected_article_source = row.source_title.clone();
        } else {
            self.selected_article = None;
            self.selected_article_source.clear();
        }
    }

    fn selected_article_row(&self) -> Option<usize> {
        let sel_id = self.selected_article_id.as_deref()?;
        self.visible_article_indices
            .iter()
            .position(|&idx| self.all_articles[idx].item.id == sel_id)
    }

    fn selected_source_row_data(&self) -> Option<&SourceRowData> {
        self.source_rows.get(self.selected_source_row)
    }

    fn show_toast(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        is_error: bool,
    ) -> Task<Message> {
        self.show_toast_for(Duration::from_millis(3600), title, message, is_error)
    }

    fn show_toast_for(
        &mut self,
        duration: Duration,
        title: impl Into<String>,
        message: impl Into<String>,
        is_error: bool,
    ) -> Task<Message> {
        self.toast_gen += 1;
        let gen_id = self.toast_gen;
        self.toast = Some(ToastState {
            title: title.into(),
            message: message.into(),
            is_error,
            generation: gen_id,
        });
        Task::perform(
            async move {
                tokio::time::sleep(duration).await;
                gen_id
            },
            Message::ToastExpired,
        )
    }

    fn start_refresh_all(&mut self, requested_by_user: bool) -> Task<Message> {
        if self.shutting_down || self.refresh_state.active {
            return Task::none();
        }
        self.now_cache = Timestamp::now();
        let total = self.feed_mgr.enabled_source_count();
        self.refresh_state.begin(RefreshScope::All, total, "");
        self.refresh_requested_by_user = requested_by_user;
        let cancel = CancellationToken::new();
        self.refresh_cancel = Some(cancel.clone());
        let mgr = Arc::clone(&self.feed_mgr);
        Task::perform(
            async move { mgr.refresh_all(|_, _, _| {}, cancel).await },
            Message::RefreshAllCompleted,
        )
    }

    fn start_refresh_feed(&mut self, source_id: String) -> Task<Message> {
        if self.shutting_down || self.refresh_state.active {
            return Task::none();
        }
        self.refresh_state
            .begin(RefreshScope::Feed, 1, source_id.clone());
        let cancel = CancellationToken::new();
        self.refresh_cancel = Some(cancel.clone());
        let mgr = Arc::clone(&self.feed_mgr);
        mgr.retry_main_feed(&source_id);
        Task::perform(
            async move {
                mgr.refresh(&source_id, cancel)
                    .await
                    .map_err(|e| e.to_string())
            },
            Message::RefreshFeedCompleted,
        )
    }

    /// Wrap the open log for the current window width, keeping the same line at the top.
    /// `old_line_h` is the row height before the resize: the text scale follows the width.
    fn rewrap_log(&mut self, old_line_h: f32) -> Task<Message> {
        let to = self.log_columns();
        let line_h = log_line_height(self.font_scale());
        let Some(ModalState::LogViewer {
            raw_lines,
            wrapped_lines,
            columns,
            scroll_y,
            ..
        }) = &mut self.modal
        else {
            return Task::none();
        };
        if raw_lines.is_empty() || (*columns == to && old_line_h == line_h) {
            return Task::none();
        }
        let top = (*scroll_y / old_line_h).floor() as usize;
        let (mut old_rows, mut new_rows) = (0, 0);
        for line in raw_lines.iter().map(std::slice::from_ref) {
            old_rows += wrap_log_lines(line, *columns).len();
            if old_rows > top {
                break;
            }
            new_rows += wrap_log_lines(line, to).len();
        }
        *wrapped_lines = wrap_log_lines(raw_lines, to);
        *columns = to;
        *scroll_y = new_rows as f32 * line_h;
        operation::scroll_to(
            self.log_scroll_id.clone(),
            scrollable::AbsoluteOffset {
                x: 0.0,
                y: *scroll_y,
            },
        )
    }

    /// Characters that fit on one line of the log viewer.
    fn log_columns(&self) -> usize {
        let panel_w = modal_panel_size(self.window_size).width;
        let inner_w = (panel_w - 56.0 - 36.0).max(180.0);
        let char_w = scaled_px(10.0, self.font_scale()) * 0.62;
        ((inner_w / char_w).floor() as usize).max(24)
    }

    /// Window size to remember, within the supported range.
    fn window_geometry(&self) -> (i32, i32) {
        (
            (self.window_size.width.round() as i32).clamp(
                UIConstraints::WINDOW_MIN_WIDTH,
                UIConstraints::WINDOW_MAX_DIMENSION,
            ),
            (self.window_size.height.round() as i32).clamp(
                UIConstraints::WINDOW_MIN_HEIGHT,
                UIConstraints::WINDOW_MAX_DIMENSION,
            ),
        )
    }

    /// Save the unread filter, sidebar width and window size from `self.settings` off the
    /// UI thread.
    fn save_prefs(&mut self) -> Task<Message> {
        *lock(&self.wanted_prefs) = self.settings.clone();
        let mgr = Arc::clone(&self.settings_mgr);
        let wanted = Arc::clone(&self.wanted_prefs);
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || write_wanted_prefs(&mgr, &wanted))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
            },
            Message::PrefsSaved,
        )
    }

    /// Save the window size and any preference not saved yet, on the UI thread, before
    /// the window closes or the app quits.
    fn save_prefs_now(&mut self) {
        (self.settings.window_width, self.settings.window_height) = self.window_geometry();
        *lock(&self.wanted_prefs) = self.settings.clone();
        let saved = self.settings_mgr.snapshot();
        let mut wanted = saved.clone();
        copy_prefs(&self.settings, &mut wanted);
        if wanted != saved
            && let Err(err) = write_wanted_prefs(&self.settings_mgr, &self.wanted_prefs)
        {
            error!("Preferenze non salvate: {err}");
        }
    }

    fn begin_shutdown(&mut self) -> Task<Message> {
        if self.shutting_down {
            return iced::exit();
        }
        self.shutting_down = true;
        self.stop_services();
        info!("Shutdown pulito completato");
        iced::exit()
    }

    /// Save everything and stop background work, before the app quits.
    fn stop_services(&mut self) {
        self.save_prefs_now();
        if let Some(cancel) = self.refresh_cancel.take() {
            cancel.cancel();
        }
        self.icon_svc.shutdown();
        self.feed_mgr.close();
        if let Some(tray) = self.tray.as_mut() {
            tray.shutdown();
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowOpened(id) => {
                if self.main_window == Some(id) {
                    self.window_ready = true;
                    if let Some(problem) = self.startup_problem.take() {
                        return self.show_toast_for(
                            Duration::from_secs(15),
                            "Problema con i dati dei feed",
                            problem,
                            true,
                        );
                    }
                }
                Task::none()
            }
            Message::WindowResized(id, size) => {
                // Showing the window reports its size again: not a resize.
                if self.main_window == Some(id)
                    && size != self.window_size
                    && size.width >= 200.0
                    && size.height >= 200.0
                {
                    let old_log_line_h = log_line_height(self.font_scale());
                    let old_pitch = self.row_pitch();
                    let row = *self
                        .resize_anchor_row
                        .get_or_insert(self.article_scroll_y / old_pitch);
                    self.window_size = size;
                    self.window_resizing = true;
                    let log_task = self.rewrap_log(old_log_line_h);
                    self.geometry_gen += 1;
                    let gen_id = self.geometry_gen;
                    let settle_task = Task::perform(
                        async move {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            gen_id
                        },
                        Message::GeometrySettled,
                    );
                    return Task::batch([
                        settle_task,
                        self.keep_article_scroll(row, old_pitch),
                        log_task,
                    ]);
                }
                Task::none()
            }
            Message::GeometrySettled(gen_id) => {
                if gen_id == self.geometry_gen {
                    self.resize_anchor_row = None;
                    self.window_resizing = false;
                }
                if gen_id == self.geometry_gen && !self.shutting_down {
                    let geometry = self.window_geometry();
                    if geometry != (self.settings.window_width, self.settings.window_height) {
                        (self.settings.window_width, self.settings.window_height) = geometry;
                        return self.save_prefs();
                    }
                }
                Task::none()
            }
            Message::CloseRequested(id) => {
                self.save_prefs_now();
                if self.settings.close_to_tray && self.tray_available() && !self.shutting_down {
                    return self.close_window(id);
                }
                self.begin_shutdown()
            }
            Message::HideToTray => {
                if !self.tray_available() {
                    return self.show_toast(
                        "Tray non disponibile",
                        "La finestra resta aperta su questo desktop.",
                        true,
                    );
                }
                self.save_prefs_now();
                match self.main_window {
                    Some(id) => self.close_window(id),
                    None => Task::none(),
                }
            }
            Message::ForceQuit | Message::PosixSignal => self.begin_shutdown(),

            Message::TrayCommandReceived(cmd) => match cmd {
                TrayCommand::ShowWindow => {
                    let sync_task = self.sync_all();
                    let window_task = match self.main_window {
                        Some(_) if !self.window_ready => Task::none(),
                        // Wayland cannot raise or unminimize an existing window.
                        Some(id) => {
                            self.save_prefs_now();
                            Task::batch([self.close_window(id), self.open_window()])
                        }
                        None => self.open_window(),
                    };
                    Task::batch([sync_task, window_task])
                }
                TrayCommand::RefreshAll => {
                    if self.refresh_state.active {
                        self.show_toast(
                            "Aggiornamento non avviato",
                            "Un aggiornamento è già in corso.",
                            true,
                        )
                    } else {
                        self.start_refresh_all(true)
                    }
                }
                TrayCommand::Quit => self.begin_shutdown(),
            },

            Message::KeyPressed(key, modifiers) => self.handle_key_pressed(key, modifiers),

            Message::SidebarDragStart => {
                self.sidebar_dragging = true;
                self.sidebar_drag_anchor_x = None;
                self.sidebar_drag_start_width = self.sidebar_width;
                Task::none()
            }
            Message::SidebarMouseMoved(x) => {
                if self.sidebar_dragging {
                    let anchor = *self.sidebar_drag_anchor_x.get_or_insert(x);
                    let delta = x - anchor;
                    self.sidebar_width = self.resized_sidebar(self.sidebar_drag_start_width, delta);
                }
                Task::none()
            }
            Message::SidebarDragEnd => {
                if self.sidebar_dragging {
                    self.sidebar_dragging = false;
                    self.sidebar_drag_anchor_x = None;
                    let w = (self.sidebar_width.round() as i32).clamp(
                        UIConstraints::SOURCE_LIST_MIN_WIDTH,
                        UIConstraints::SOURCE_LIST_MAX_WIDTH,
                    );
                    if w == self.settings.source_split_width {
                        return Task::none();
                    }
                    self.settings.source_split_width = w;
                    return self.save_prefs();
                }
                Task::none()
            }
            Message::SidebarStepResize(_) if self.compact_layout() => Task::none(),
            Message::SidebarStepResize(delta) => {
                let w = self
                    .resized_sidebar(self.sidebar_width, delta as f32)
                    .round() as i32;
                self.sidebar_width = w as f32;
                if w == self.settings.source_split_width {
                    return Task::none();
                }
                self.settings.source_split_width = w;
                self.save_prefs()
            }

            Message::SelectSource(idx) => {
                if let Some(row) = self.source_rows.get(idx).cloned() {
                    self.scope_kind = row.kind;
                    self.scope_id = row.identifier;
                    self.scope_title = row.title;
                    self.selected_source_row = idx;
                    self.selected_article_id = None;
                    self.selected_article = None;
                    self.selected_article_source.clear();
                    let sync_task = self.sync_all();
                    let scroll_task = self.reset_article_scroll();
                    return Task::batch([sync_task, scroll_task]);
                }
                Task::none()
            }

            Message::ArticleListScrolled(vp) => {
                self.article_scroll_y = vp.absolute_offset().y.max(0.0);
                let h = vp.bounds().height;
                if h > 50.0 {
                    self.article_viewport_h = h;
                }
                Task::none()
            }

            Message::SelectArticle(idx) => {
                let Some(&all_idx) = self.visible_article_indices.get(idx) else {
                    return Task::none();
                };
                let Some(row) = self.all_articles.get(all_idx) else {
                    return Task::none();
                };
                if self.selected_article_id.as_deref() == Some(row.item.id.as_str()) {
                    return Task::none();
                }
                let next_item = row.item.clone();
                let next_source = row.source_title.clone();
                // Invariant #3: mark PREVIOUSLY open unread article read only on deliberate switch.
                let prev_to_mark = previous_article_to_mark_read(
                    self.selected_article.as_ref(),
                    &next_item.id,
                    self.settings.mark_read_on_select,
                )
                .map(|(s, i)| (s.to_string(), i.to_string()));

                self.selected_article_id = Some(next_item.id.clone());
                self.selected_article = Some(next_item);
                self.selected_article_source = next_source;
                let scroll_task = operation::scroll_to(
                    self.detail_scroll_id.clone(),
                    scrollable::AbsoluteOffset { x: 0.0, y: 0.0 },
                );

                if let Some((src_id, item_id)) = prev_to_mark {
                    match self
                        .feed_mgr
                        .mark_read_if_unread(&src_id, &item_id, self.now_cache)
                    {
                        Ok(MarkReadOutcome::MarkedVisibleUnread) => {
                            self.apply_read_in_place(&item_id);
                            return Task::batch([
                                scroll_task,
                                self.decrement_unread_in_place(&src_id),
                            ]);
                        }
                        Ok(MarkReadOutcome::MarkedExpired) => {
                            self.apply_read_in_place(&item_id);
                            return Task::batch([scroll_task, self.sync_navigation()]);
                        }
                        Ok(MarkReadOutcome::AlreadyRead) => {
                            self.apply_read_in_place(&item_id);
                        }
                        Err(err) => {
                            let toast_task =
                                self.show_toast("Stato non aggiornato", err.to_string(), true);
                            return Task::batch([scroll_task, toast_task]);
                        }
                    }
                }
                scroll_task
            }

            Message::SearchChanged(q) => {
                self.search_query = q;
                self.apply_article_filter();
                self.restore_selected_article();
                self.reset_article_scroll()
            }

            Message::ToggleUnreadOnly => {
                self.unread_only = !self.unread_only;
                self.settings.show_unread_only = self.unread_only;
                self.apply_article_filter();
                self.restore_selected_article();
                Task::batch([self.reset_article_scroll(), self.save_prefs()])
            }

            Message::OpenSelectedArticle => {
                if let Some(item) = &self.selected_article
                    && !item.link.is_empty()
                    && let Err(err) = open_external_url(&item.link)
                {
                    return self.show_toast("Link non aperto", err, true);
                }
                Task::none()
            }

            Message::MarkSelectedRead => {
                let Some(item) = self.selected_article.clone() else {
                    return Task::none();
                };
                if item.read {
                    return Task::none();
                }
                match self
                    .feed_mgr
                    .mark_read_if_unread(&item.source_id, &item.id, self.now_cache)
                {
                    Ok(MarkReadOutcome::MarkedVisibleUnread) => {
                        self.apply_read_in_place(&item.id);
                        self.decrement_unread_in_place(&item.source_id)
                    }
                    Ok(MarkReadOutcome::MarkedExpired) => {
                        self.apply_read_in_place(&item.id);
                        self.sync_navigation()
                    }
                    Ok(MarkReadOutcome::AlreadyRead) => {
                        self.apply_read_in_place(&item.id);
                        Task::none()
                    }
                    Err(err) => self.show_toast("Stato non aggiornato", err.to_string(), true),
                }
            }

            Message::RefreshAll => {
                if self.refresh_state.active {
                    return self.show_toast(
                        "Aggiornamento non avviato",
                        "Un aggiornamento è già in corso.",
                        true,
                    );
                }
                self.start_refresh_all(true)
            }

            Message::RefreshSelectedFeed => {
                let Some(row) = self.selected_source_row_data() else {
                    return Task::none();
                };
                if row.kind != ScopeKind::Feed {
                    return Task::none();
                }
                if self.refresh_state.active {
                    return self.show_toast(
                        "Aggiornamento non avviato",
                        "Un aggiornamento è già in corso.",
                        true,
                    );
                }
                let sid = row.identifier.clone();
                self.start_refresh_feed(sid)
            }

            Message::AutoRefreshTick => {
                if self.shutting_down || self.refresh_state.active {
                    return Task::none();
                }
                info!("Aggiornamento automatico avviato");
                self.start_refresh_all(false)
            }

            Message::RelativeTimeTick => {
                self.now_cache = Timestamp::now();
                Task::none()
            }

            Message::RefreshAllCompleted(report) => {
                self.refresh_state.finish();
                self.refresh_cancel = None;
                let sync_task = self.sync_all();
                if !self.refresh_requested_by_user {
                    return sync_task;
                }
                let title = if report.failed > 0 {
                    "Aggiornamento completato con errori"
                } else {
                    "Aggiornamento completato"
                };
                let body = if report.failed > 0 {
                    format!("{} riusciti, {} falliti", report.success, report.failed)
                } else {
                    format!("{} feed aggiornati", report.success)
                };
                let toast_task = self.show_toast(title, body, report.failed > 0);
                Task::batch([sync_task, toast_task])
            }

            Message::RefreshFeedCompleted(res) => {
                self.refresh_state.progress(1, Some(1));
                self.refresh_state.finish();
                self.refresh_cancel = None;
                let sync_task = self.sync_all();
                if let Err(err) = res {
                    let toast_task = self.show_toast("Aggiornamento feed fallito", err, true);
                    return Task::batch([sync_task, toast_task]);
                }
                sync_task
            }

            // Modals
            Message::OpenAddFeed => {
                self.modal_busy = false;
                self.modal = Some(ModalState::AddFeed {
                    url: String::new(),
                    title: String::new(),
                });
                Task::none()
            }
            Message::OpenEditFeed => {
                let Some(row) = self.selected_source_row_data() else {
                    return Task::none();
                };
                if row.kind != ScopeKind::Feed {
                    return Task::none();
                }
                let Ok(feed) = self
                    .feed_mgr
                    .get_source_summary(&row.identifier, self.now_cache)
                else {
                    return Task::none();
                };
                self.modal_busy = false;
                self.modal = Some(ModalState::EditFeed {
                    source_id: feed.id,
                    title: feed.title,
                    category: feed.category,
                    url: feed.url,
                    enabled: feed.enabled,
                });
                Task::none()
            }
            Message::OpenRemoveFeed => {
                let Some((source_id, title)) = self
                    .selected_source_row_data()
                    .filter(|r| r.kind == ScopeKind::Feed)
                    .map(|r| (r.identifier.clone(), r.title.clone()))
                else {
                    return Task::none();
                };
                self.modal_busy = false;
                self.modal = Some(ModalState::RemoveFeed { source_id, title });
                Task::none()
            }
            Message::OpenSettings => {
                self.modal_busy = false;
                self.modal = Some(ModalState::Settings {
                    interval: self.settings.refresh_interval_minutes,
                    auto_read: self.settings.mark_read_on_select,
                    notify: self.settings.notify_new_items,
                    close_to_tray: self.settings.close_to_tray,
                    scale: self.settings.font_scale_factor,
                });
                Task::none()
            }
            Message::OpenLog => {
                let log_path = self.paths.log_file.clone();
                let max_cols = self.log_columns();
                self.modal_busy = false;
                self.modal = Some(ModalState::LogViewer {
                    path: log_path.display().to_string(),
                    raw_lines: Vec::new(),
                    wrapped_lines: vec!["Caricamento log…".to_string()],
                    columns: max_cols,
                    scroll_y: 0.0,
                    viewport_h: 420.0,
                });
                Task::perform(
                    async move {
                        let tail = read_log_tail(&log_path, 300);
                        let wrapped = wrap_log_lines(&tail.lines, max_cols);
                        (tail.path, tail.lines, wrapped)
                    },
                    move |(p, raw, wrapped)| Message::LogLoaded(p, raw, wrapped, max_cols),
                )
            }
            Message::LogLoaded(path, raw_lines, mut wrapped_lines, max_cols) => {
                // The window may have been resized while the log was read.
                let now_cols = self.log_columns();
                if now_cols != max_cols {
                    wrapped_lines = wrap_log_lines(&raw_lines, now_cols);
                }
                if let Some(ModalState::LogViewer { viewport_h, .. }) = self.modal {
                    self.modal = Some(ModalState::LogViewer {
                        path,
                        raw_lines,
                        wrapped_lines,
                        columns: now_cols,
                        scroll_y: 0.0,
                        viewport_h,
                    });
                }
                Task::none()
            }
            Message::LogScrolled(vp) => {
                if let Some(ModalState::LogViewer {
                    scroll_y,
                    viewport_h,
                    ..
                }) = &mut self.modal
                {
                    *scroll_y = vp.absolute_offset().y.max(0.0);
                    let h = vp.bounds().height;
                    if h > 50.0 {
                        *viewport_h = h;
                    }
                }
                Task::none()
            }
            Message::CloseModal => {
                if !self.modal_busy {
                    self.modal = None;
                }
                Task::none()
            }

            // Add Feed
            Message::AddUrlChanged(v) => {
                if let Some(ModalState::AddFeed { url, .. }) = &mut self.modal {
                    *url = v;
                }
                Task::none()
            }
            Message::AddTitleChanged(v) => {
                if let Some(ModalState::AddFeed { title, .. }) = &mut self.modal {
                    *title = v;
                }
                Task::none()
            }
            Message::SubmitAddFeed => {
                let Some(ModalState::AddFeed { url, title }) = self.modal.clone() else {
                    return Task::none();
                };
                if self.modal_busy {
                    return Task::none();
                }
                let normalized = match normalize_user_url(&url) {
                    Ok(u) => u,
                    Err(err) => return self.show_toast("Feed non aggiunto", err, true),
                };
                self.modal_busy = true;
                let mgr = Arc::clone(&self.feed_mgr);
                let title_trim = title.trim().to_string();
                Task::perform(
                    async move { mgr.add(&normalized, &title_trim).map_err(|e| e.to_string()) },
                    Message::AddFeedCompleted,
                )
            }
            Message::AddFeedCompleted(res) => {
                self.modal_busy = false;
                match res {
                    Ok(source) => {
                        self.modal = None;
                        self.scope_kind = ScopeKind::Feed;
                        self.scope_id = source.id();
                        self.scope_title = if source.title.is_empty() {
                            source.url.clone()
                        } else {
                            source.title.clone()
                        };
                        self.selected_article_id = None;
                        let sync_task = self.sync_all();
                        let (refresh_task, msg) = if !self.refresh_state.active {
                            (
                                self.start_refresh_feed(source.id()),
                                "Il primo aggiornamento è stato avviato.",
                            )
                        } else {
                            (
                                Task::none(),
                                "Feed salvato; un altro aggiornamento è già in corso.",
                            )
                        };
                        let toast_task = self.show_toast("Feed aggiunto", msg, false);
                        Task::batch([sync_task, refresh_task, toast_task])
                    }
                    Err(err) => self.show_toast("Feed non aggiunto", err, true),
                }
            }

            // Edit Feed
            Message::EditTitleChanged(v) => {
                if let Some(ModalState::EditFeed { title, .. }) = &mut self.modal {
                    *title = v;
                }
                Task::none()
            }
            Message::EditCategoryChanged(v) => {
                if let Some(ModalState::EditFeed { category, .. }) = &mut self.modal {
                    *category = v;
                }
                Task::none()
            }
            Message::EditToggleEnabled => {
                if let Some(ModalState::EditFeed { enabled, .. }) = &mut self.modal {
                    *enabled = !*enabled;
                }
                Task::none()
            }
            Message::SubmitEditFeed => {
                let Some(ModalState::EditFeed {
                    source_id,
                    title,
                    category,
                    enabled,
                    ..
                }) = self.modal.clone()
                else {
                    return Task::none();
                };
                if self.modal_busy {
                    return Task::none();
                }
                self.modal_busy = true;
                let mgr = Arc::clone(&self.feed_mgr);
                Task::perform(
                    async move {
                        mgr.update_feed(&source_id, &title, &category, enabled)
                            .map_err(|e| e.to_string())
                    },
                    Message::EditFeedCompleted,
                )
            }
            Message::EditFeedCompleted(res) => {
                self.modal_busy = false;
                match res {
                    Ok(_) => {
                        self.modal = None;
                        let sync_task = self.sync_all();
                        let toast_task = self.show_toast("Feed aggiornato", "", false);
                        Task::batch([sync_task, toast_task])
                    }
                    Err(err) => self.show_toast("Modifica non salvata", err, true),
                }
            }

            // Remove Feed
            Message::SubmitRemoveFeed => {
                let Some(ModalState::RemoveFeed { source_id, .. }) = self.modal.clone() else {
                    return Task::none();
                };
                if self.modal_busy {
                    return Task::none();
                }
                self.modal_busy = true;
                let mgr = Arc::clone(&self.feed_mgr);
                Task::perform(
                    async move { mgr.remove(&source_id).map_err(|e| e.to_string()) },
                    Message::RemoveFeedCompleted,
                )
            }
            Message::RemoveFeedCompleted(res) => {
                self.modal_busy = false;
                match res {
                    Ok(()) => {
                        self.modal = None;
                        let sync_task = self.sync_all();
                        let toast_task = self.show_toast("Feed rimosso", "", false);
                        Task::batch([sync_task, toast_task])
                    }
                    Err(err) => self.show_toast("Feed non rimosso", err, true),
                }
            }

            // Settings modal
            Message::SettingsIntervalChanged(val) => {
                if let Some(ModalState::Settings { interval, .. }) = &mut self.modal {
                    *interval = val;
                }
                Task::none()
            }
            Message::SettingsToggleAutoRead => {
                if let Some(ModalState::Settings { auto_read, .. }) = &mut self.modal {
                    *auto_read = !*auto_read;
                }
                Task::none()
            }
            Message::SettingsToggleNotify => {
                if let Some(ModalState::Settings { notify, .. }) = &mut self.modal {
                    *notify = !*notify;
                }
                Task::none()
            }
            Message::SettingsToggleCloseToTray => {
                if let Some(ModalState::Settings { close_to_tray, .. }) = &mut self.modal {
                    *close_to_tray = !*close_to_tray;
                }
                Task::none()
            }
            Message::SettingsScaleDelta(delta) => {
                if let Some(ModalState::Settings { scale, .. }) = &mut self.modal {
                    *scale = ((*scale + delta) * 100.0).round() / 100.0;
                    // Narrower than what the file accepts: beyond this little fits on screen.
                    *scale = scale.clamp(0.75, 1.5);
                }
                Task::none()
            }
            Message::SubmitSettings => {
                let Some(ModalState::Settings {
                    interval,
                    auto_read,
                    notify,
                    close_to_tray,
                    scale,
                }) = self.modal.clone()
                else {
                    return Task::none();
                };
                if self.modal_busy {
                    return Task::none();
                }
                self.modal_busy = true;
                let mgr = Arc::clone(&self.settings_mgr);
                Task::perform(
                    async move {
                        mgr.update(|s| {
                            s.refresh_interval_minutes = interval;
                            s.mark_read_on_select = auto_read;
                            s.notify_new_items = notify;
                            s.close_to_tray = close_to_tray;
                            s.font_scale_factor = scale;
                        })
                        .map_err(|e| e.to_string())
                    },
                    Message::SettingsSaved,
                )
            }
            Message::SettingsSaved(res) => {
                self.modal_busy = false;
                match res {
                    Ok(mut updated) => {
                        // A preference save may still be running: keep what is on screen.
                        copy_prefs(&self.settings, &mut updated);
                        let _ = self
                            .feed_mgr
                            .set_max_items_per_feed(updated.max_items_per_feed as usize);
                        let old_pitch = self.row_pitch();
                        let row = self.article_scroll_y / old_pitch;
                        self.settings = updated;
                        self.modal = None;
                        let scroll_task = self.keep_article_scroll(row, old_pitch);
                        let toast_task = self.show_toast("Impostazioni salvate", "", false);
                        Task::batch([scroll_task, toast_task])
                    }
                    Err(err) => self.show_toast("Impostazioni non salvate", err, true),
                }
            }
            Message::PrefsSaved(res) => match res {
                Ok(()) => Task::none(),
                Err(err) => self.show_toast("Preferenze non salvate", err, true),
            },

            Message::CopyLog => {
                let text = match &self.modal {
                    // Nothing loaded yet: keep what is on the clipboard.
                    Some(ModalState::LogViewer { raw_lines, .. }) if !raw_lines.is_empty() => {
                        raw_lines.join("\n")
                    }
                    _ => return Task::none(),
                };
                let ok = arboard::Clipboard::new()
                    .and_then(|mut cb| cb.set_text(text))
                    .is_ok();
                if ok {
                    self.show_toast("Log copiato", "", false)
                } else {
                    self.show_toast("Copia non riuscita", "Appunti non disponibili", true)
                }
            }

            Message::FeedEventReceived(ev) => match ev {
                FeedEvent::FeedRefreshStarted { source_id, .. } => {
                    self.refresh_state.feed_started(&source_id);
                    Task::none()
                }
                FeedEvent::FeedRefreshCompleted { source_id, .. }
                | FeedEvent::FeedRefreshFailed { source_id, .. }
                | FeedEvent::FeedRefreshCancelled { source_id, .. } => {
                    self.refresh_state.feed_finished(&source_id);
                    if self.refresh_state.scope == RefreshScope::All {
                        let next = self.refresh_state.current + 1;
                        self.refresh_state.progress(next, None);
                    }
                    self.sync_single_source(&source_id)
                }
                FeedEvent::NewItemsAvailable {
                    source_title,
                    count,
                    ..
                } => {
                    // Navigation was already refreshed by `FeedRefreshCompleted`.
                    if !self.settings.notify_new_items || count == 0 {
                        return Task::none();
                    }
                    let notifier = self.notifier.clone();
                    Task::future(async move {
                        notify_new_items(&notifier, count, &source_title).await;
                    })
                    .discard()
                }
            },

            Message::SiteIconMissed(source_id) => {
                self.pending_icons.remove(&source_id);
                Task::none()
            }
            Message::SiteIconResolved(source_id, path) => {
                self.pending_icons.remove(&source_id);
                let path_str = path.display().to_string();
                self.icons.ensure_favicon(&path_str);
                if let Some(&idx) = self.source_row_index.get(&source_id)
                    && let Some(row) = self.source_rows.get_mut(idx)
                    && row.kind == ScopeKind::Feed
                    && row.identifier == source_id
                {
                    row.icon_path = Some(path_str);
                }
                Task::none()
            }

            Message::ToastExpired(gen_id) => {
                if self.toast.as_ref().is_some_and(|t| t.generation == gen_id) {
                    self.toast = None;
                }
                Task::none()
            }
        }
    }

    fn apply_read_in_place(&mut self, item_id: &str) {
        if let Some(row) = self.all_articles.iter_mut().find(|r| r.item.id == item_id) {
            row.item.read = true;
        }
        if let Some(sel) = &mut self.selected_article
            && sel.id == item_id
        {
            sel.read = true;
        }
    }

    fn reset_article_scroll(&mut self) -> Task<Message> {
        self.article_scroll_y = 0.0;
        self.resize_anchor_row = None;
        operation::scroll_to(
            self.article_scroll_id.clone(),
            scrollable::AbsoluteOffset { x: 0.0, y: 0.0 },
        )
    }

    /// Bring `row` back to the top of the list after the row height changed.
    fn keep_article_scroll(&mut self, row: f32, old_pitch: f32) -> Task<Message> {
        let row_pitch = self.row_pitch();
        if row_pitch == old_pitch {
            return Task::none();
        }
        self.article_scroll_y = row * row_pitch;
        operation::scroll_to(
            self.article_scroll_id.clone(),
            scrollable::AbsoluteOffset {
                x: 0.0,
                y: self.article_scroll_y,
            },
        )
    }

    fn ensure_article_row_visible(&mut self, row_idx: usize) -> Task<Message> {
        let row_pitch = self.row_pitch();
        let row_top = row_idx as f32 * row_pitch;
        let row_bottom = row_top + row_pitch;
        let view_top = self.article_scroll_y;
        let view_bottom = view_top + self.article_viewport_h;

        let target_y = if row_top < view_top {
            Some(row_top)
        } else if row_bottom > view_bottom {
            Some((row_bottom - self.article_viewport_h).max(0.0))
        } else {
            None
        };

        if let Some(y) = target_y {
            self.article_scroll_y = y;
            self.resize_anchor_row = None;
            operation::scroll_to(
                self.article_scroll_id.clone(),
                scrollable::AbsoluteOffset { x: 0.0, y },
            )
        } else {
            Task::none()
        }
    }

    fn handle_key_pressed(&mut self, key: Key, modifiers: Modifiers) -> Task<Message> {
        let ctrl = modifiers.control();
        let shift = modifiers.shift();

        // Ctrl+Q always quits (even when a modal is open)
        if ctrl
            && let Key::Character(ref c) = key
            && c.eq_ignore_ascii_case("q")
        {
            return self.update(Message::ForceQuit);
        }

        if self.modal.is_some() {
            if matches!(key, Key::Named(keyboard::key::Named::Escape)) {
                return self.update(Message::CloseModal);
            }
            return Task::none();
        }

        if ctrl && let Key::Character(ref c) = key {
            match c.to_ascii_lowercase().as_str() {
                "f" => return operation::focus(self.search_input_id.clone()),
                "n" => return self.update(Message::OpenAddFeed),
                "r" if shift => return self.update(Message::RefreshSelectedFeed),
                "r" => return self.update(Message::RefreshAll),
                "d" => return self.update(Message::OpenRemoveFeed),
                "o" => return self.update(Message::OpenSelectedArticle),
                "m" => return self.update(Message::MarkSelectedRead),
                "h" => return self.update(Message::HideToTray),
                _ => {}
            }
        }

        match key {
            Key::Named(keyboard::key::Named::ArrowUp) => {
                if !self.visible_article_indices.is_empty() {
                    let next = self
                        .selected_article_row()
                        .map(|r| r.saturating_sub(1))
                        .unwrap_or(0);
                    let select_task = self.update(Message::SelectArticle(next));
                    let scroll_task = self.ensure_article_row_visible(next);
                    return Task::batch([select_task, scroll_task]);
                }
            }
            Key::Named(keyboard::key::Named::ArrowDown) => {
                if !self.visible_article_indices.is_empty() {
                    let last = self.visible_article_indices.len() - 1;
                    let next = self
                        .selected_article_row()
                        .map(|r| (r + 1).min(last))
                        .unwrap_or(0);
                    let select_task = self.update(Message::SelectArticle(next));
                    let scroll_task = self.ensure_article_row_visible(next);
                    return Task::batch([select_task, scroll_task]);
                }
            }
            Key::Named(keyboard::key::Named::ArrowLeft) if modifiers.alt() => {
                return self.update(Message::SidebarStepResize(-16));
            }
            Key::Named(keyboard::key::Named::ArrowRight) if modifiers.alt() => {
                return self.update(Message::SidebarStepResize(16));
            }
            _ => {}
        }

        Task::none()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            window::close_requests().map(Message::CloseRequested),
            event::listen_with(|ev, _status, id| match ev {
                iced::Event::Window(window::Event::Resized(size)) => {
                    Some(Message::WindowResized(id, size))
                }
                iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                    Some(Message::KeyPressed(key, modifiers))
                }
                // Always on: a quick click delivers press and release together.
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                    iced::mouse::Button::Left,
                )) => Some(Message::SidebarDragEnd),
                _ => None,
            }),
            Subscription::run(posix_signal_stream),
            Subscription::run_with(Source(Arc::clone(&self.tray_rx)), tray_command_stream),
            Subscription::run_with(Source(Arc::clone(&self.feed_mgr)), feed_event_stream),
            Subscription::run_with(
                Source(Arc::clone(&self.instance_socket)),
                show_request_stream,
            ),
        ];

        // Mouse motion wakes the application only while the separator is dragged.
        if self.sidebar_dragging {
            subs.push(event::listen_with(|ev, _status, _id| match ev {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    Some(Message::SidebarMouseMoved(position.x))
                }
                _ => None,
            }));
        }

        let interval_secs = (self.settings.refresh_interval_minutes.max(1) as u64) * 60;
        subs.push(
            iced::time::every(Duration::from_secs(interval_secs)).map(|_| Message::AutoRefreshTick),
        );

        // Only refresh relative timestamps while a window is open (0% CPU when hidden in tray).
        if self.main_window.is_some() {
            subs.push(
                iced::time::every(Duration::from_secs(60)).map(|_| Message::RelativeTimeTick),
            );
        }

        Subscription::batch(subs)
    }

    pub fn view(&self, _window: window::Id) -> Element<'_, Message> {
        let compact = self.compact_layout();
        let dense = self.dense_layout();
        let fs = self.font_scale();
        let shell_margin = if compact { 14.0 } else { 20.0 };
        let workspace_gap = if compact { 12.0 } else { 14.0 };
        let article_gap = if compact { 12.0 } else { 16.0 };

        let header = self.view_header(compact, dense, fs);
        let sidebar = self.view_sidebar(compact, fs);
        let content_area = self.view_content_area(compact, dense, article_gap, fs);

        let mut workspace_row = row![sidebar].spacing(workspace_gap).height(Length::Fill);
        if !compact {
            workspace_row = workspace_row.push(self.view_sidebar_separator());
        }
        workspace_row = workspace_row.push(content_area);

        let shell = container(
            column![header, workspace_row]
                .spacing(if compact { 14.0 } else { 18.0 })
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(shell_margin);

        let modal = self.modal.as_ref().map(|m| self.view_modal(m, fs));
        let toast = self
            .toast
            .as_ref()
            .map(|t| toast_overlay(&t.title, &t.message, t.is_error, fs));

        window_root(modal_host(shell, modal, toast, fs)).into()
    }

    fn view_header(&self, compact: bool, dense: bool, fs: f32) -> Element<'_, Message> {
        let brand_w = if dense {
            174.0
        } else if compact {
            194.0
        } else {
            245.0
        };
        let brand_w = fit_text(brand_w, fs).max((133.0 * fs + 58.0).round());

        let logo_content: Element<'_, Message> = match self.icons.app_header() {
            Some(h) => iced_image(h).width(22).height(22).into(),
            None => text("▧").size(18).color(ThemeTokens::ACCENT).into(),
        };

        let logo_box = container(
            neu_inset(
                container(logo_content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
            )
            .width(Length::Fixed(42.0))
            .height(Length::Fixed(42.0))
            .radius(ThemeTokens::CONTROL_RADIUS),
        )
        .style(|_| container::Style {
            border: Border {
                color: ACCENT_LINE,
                width: 1.0,
                radius: ThemeTokens::CONTROL_RADIUS.into(),
            },
            ..Default::default()
        });

        let brand = row![
            logo_box,
            column![
                text(elide_right(AppMeta::DISPLAY_NAME, brand_w - 58.0, 9.6 * fs))
                    .size(scaled_px(16.0, fs))
                    .wrapping(text::Wrapping::None)
                    .font(font_semibold())
                    .color(ThemeTokens::TEXT),
                text(elide_right(&self.scope_title, brand_w - 58.0, 6.2 * fs))
                    .size(scaled_px(11.0, fs))
                    .wrapping(text::Wrapping::None)
                    .font(font_regular())
                    .color(ThemeTokens::MUTED),
            ]
            .spacing(1)
            .width(Length::Fill),
        ]
        .spacing(13)
        .align_y(Alignment::Center)
        .width(Length::Fixed(brand_w));

        let search_input = text_input("Cerca titolo, fonte o testo…", &self.search_query)
            .id(self.search_input_id.clone())
            .on_input(Message::SearchChanged)
            .size(scaled_px(13.0, fs))
            .font(font_regular())
            .padding([0, 6])
            .width(Length::Fill)
            .style(styles::neu_text_input);

        let search_icon: Element<'_, Message> = match self.icons.search() {
            Some(h) => iced_image(h).width(15).height(15).into(),
            None => text("?")
                .size(scaled_px(14.0, fs))
                .color(ThemeTokens::MUTED)
                .into(),
        };

        let mut search_row = row![search_icon, search_input]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill);

        if !dense {
            let kbd_pill = neu_raised_soft(
                container(
                    text("Ctrl F")
                        .size(scaled_px(9.0, fs))
                        .font(font_semibold())
                        .color(TEXT_MUTED),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .width(Length::Fixed(fit_text(48.0, fs)))
            .height(Length::Fixed(fit_text(25.0, fs)))
            .radius(12.0);
            search_row = search_row.push(kbd_pill);
        }

        let search_bar = neu_inset(search_row)
            .width(Length::Fill)
            .height(Length::Fixed(42.0))
            .padding([0, 12])
            .radius(ThemeTokens::CONTROL_RADIUS);

        let refresh_btn: Element<'_, Message> = if self.refresh_state.active {
            neu_btn(
                "…",
                Length::Fixed(42.0),
                42.0,
                ThemeTokens::CONTROL_RADIUS,
                scaled_px(15.0, fs),
                false,
                false,
                None,
            )
        } else if let Some(h) = self.icons.refresh() {
            neu_icon_btn(
                iced_image(h).width(16).height(16).into(),
                Length::Fixed(42.0),
                42.0,
                ThemeTokens::CONTROL_RADIUS,
                false,
                true,
                Some(Message::RefreshAll),
            )
        } else {
            neu_btn(
                "R",
                Length::Fixed(42.0),
                42.0,
                ThemeTokens::CONTROL_RADIUS,
                scaled_px(14.0, fs),
                false,
                true,
                Some(Message::RefreshAll),
            )
        };

        let settings_btn: Element<'_, Message> = if let Some(h) = self.icons.settings() {
            neu_icon_btn(
                iced_image(h).width(17).height(17).into(),
                Length::Fixed(42.0),
                42.0,
                ThemeTokens::CONTROL_RADIUS,
                true,
                true,
                Some(Message::OpenSettings),
            )
        } else {
            neu_btn(
                "*",
                Length::Fixed(42.0),
                42.0,
                ThemeTokens::CONTROL_RADIUS,
                scaled_px(15.0, fs),
                true,
                true,
                Some(Message::OpenSettings),
            )
        };

        let main_row = row![brand, search_bar, refresh_btn, settings_btn]
            .spacing(if compact { 12.0 } else { 18.0 })
            .align_y(Alignment::Center)
            .width(Length::Fill);

        let mut header_col = column![main_row]
            .spacing(4)
            .width(Length::Fill)
            .height(Length::Fill);

        // Segmented refresh progress track (visible during RefreshScope::All)
        if self.refresh_state.active
            && self.refresh_state.scope == RefreshScope::All
            && self.refresh_state.total > 0
        {
            let total = self.refresh_state.total;
            let current = self.refresh_state.current;
            let mut segs = row![]
                .spacing(if total > 1 { 3.0 } else { 0.0 })
                .width(Length::Fill);
            for i in 0..total {
                let color = if i < current {
                    ThemeTokens::ACCENT
                } else {
                    Color::from_rgba(0.0, 0.0, 0.0, 0.45)
                };
                segs = segs.push(
                    container(Space::new().width(Length::Fill).height(Length::Fixed(4.0)))
                        .width(Length::Fill)
                        .height(Length::Fixed(4.0))
                        .style(move |_| container::Style {
                            background: Some(Background::Color(color)),
                            border: Border {
                                color: Color::TRANSPARENT,
                                width: 0.0,
                                radius: 2.0.into(),
                            },
                            ..Default::default()
                        }),
                );
            }
            header_col = header_col.push(segs);
        }

        let height = fit_text(76.0, fs);
        live_panel(
            header_col,
            true,
            self.live_resizing(),
            Length::Fill,
            Length::Fixed(height),
            iced::Padding {
                top: 12.0 + (height - 76.0) / 2.0,
                right: if compact { 14.0 } else { 18.0 },
                bottom: 6.0,
                left: if compact { 16.0 } else { 20.0 },
            },
            ThemeTokens::CARD_RADIUS,
        )
    }

    fn view_sidebar(&self, compact: bool, fs: f32) -> Element<'_, Message> {
        let sidebar_w = self.effective_sidebar_width();
        let pad = if compact { 15.0 } else { 17.0 };

        let top_row = row![
            column![
                text("RACCOLTA")
                    .size(scaled_px(10.0, fs))
                    .font(font_bold())
                    .color(TEXT_MUTED),
                text("Sorgenti")
                    .size(scaled_px(19.0, fs))
                    .font(font_semibold())
                    .color(ThemeTokens::TEXT),
            ]
            .width(Length::Fill),
            neu_btn(
                "+",
                Length::Fixed(42.0),
                42.0,
                ThemeTokens::CONTROL_RADIUS,
                scaled_px(15.0, fs),
                true,
                true,
                Some(Message::OpenAddFeed),
            ),
        ]
        .align_y(Alignment::Center)
        .height(Length::Fixed(fit_text(48.0, fs)));

        let mut list_col = column![].spacing(2).width(Length::Fill);
        let row_title_w = (sidebar_w - pad * 2.0 - 58.0 - fit_text(30.0, fs)).max(60.0);

        for (idx, row_data) in self.source_rows.iter().enumerate() {
            if row_data.first_feed {
                list_col = list_col.push(
                    container(divider_line(true))
                        .padding([2, 9])
                        .width(Length::Fill),
                );
            }

            let icon_el: Element<'_, Message> = match row_data.kind {
                ScopeKind::All => match self.icons.app_row(row_data.selected) {
                    Some(h) => iced_image(h).width(16).height(16).into(),
                    None => text("•")
                        .size(scaled_px(14.0, fs))
                        .color(ThemeTokens::ACCENT)
                        .into(),
                },
                ScopeKind::Category => match self.icons.diamond(row_data.selected) {
                    Some(h) => iced_image(h).width(12).height(12).into(),
                    None => text("*")
                        .size(scaled_px(12.0, fs))
                        .color(ThemeTokens::MUTED)
                        .into(),
                },
                ScopeKind::Feed => {
                    if let Some(ref icon_path) = row_data.icon_path
                        && let Some(h) = self.icons.favicon(icon_path, row_data.selected)
                    {
                        iced_image(h).width(16).height(16).into()
                    } else if let Some(h) = self.icons.app_row(row_data.selected) {
                        iced_image(h).width(15).height(15).into()
                    } else {
                        let alpha = if row_data.selected { 1.0 } else { 0.65 };
                        text("•")
                            .size(scaled_px(14.0, fs))
                            .color(Color::from_rgba(1.0, 0.4, 0.0, alpha))
                            .into()
                    }
                }
            };

            let badge_label = if row_data.unread_count > 99 {
                "99+".to_string()
            } else {
                row_data.unread_count.to_string()
            };

            let badge = neu_inset(
                container(
                    text(badge_label)
                        .size(scaled_px(10.0, fs))
                        .font(font_bold())
                        .color(if row_data.selected {
                            ThemeTokens::ACCENT
                        } else {
                            ThemeTokens::MUTED
                        }),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .width(Length::Fixed(fit_text(30.0, fs)))
            .height(Length::Fixed(fit_text(23.0, fs)))
            .radius(11.0);

            let row_inner = row![
                container(icon_el)
                    .width(Length::Fixed(18.0))
                    .align_x(Horizontal::Center),
                text(elide_right(&row_data.title, row_title_w, 7.6 * fs))
                    .size(scaled_px(13.0, fs))
                    .wrapping(text::Wrapping::None)
                    .font(if row_data.selected {
                        font_semibold()
                    } else {
                        font_regular()
                    })
                    .color(if row_data.selected {
                        ThemeTokens::ACCENT
                    } else {
                        ThemeTokens::MUTED
                    })
                    .width(Length::Fill),
                badge,
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill);

            let styled_row: Element<'_, Message> = if row_data.selected {
                container(
                    neu_inset(row_inner)
                        .width(Length::Fill)
                        .height(Length::Fixed(fit_text(43.0, fs)))
                        .padding([0, 10])
                        .radius(ThemeTokens::SMALL_RADIUS),
                )
                .style(|_| container::Style {
                    border: Border {
                        color: ACCENT_BORDER,
                        width: 1.0,
                        radius: ThemeTokens::SMALL_RADIUS.into(),
                    },
                    ..Default::default()
                })
                .into()
            } else {
                container(row_inner)
                    .width(Length::Fill)
                    .height(Length::Fixed(fit_text(43.0, fs)))
                    .padding([0, 10])
                    .into()
            };

            list_col = list_col.push(
                mouse_area(styled_row)
                    .on_press(Message::SelectSource(idx))
                    .interaction(iced::mouse::Interaction::Pointer),
            );
        }

        let source_scroll = scrollable(list_col)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(styles::neu_scrollbar);

        let mut panel_col = column![top_row, source_scroll]
            .spacing(9)
            .width(Length::Fill)
            .height(Length::Fill);

        // Selected feed inspector card (height 92, visible only for feeds)
        if let Some(row_data) = self.selected_source_row_data()
            && row_data.kind == ScopeKind::Feed
        {
            let status_text = if !row_data.error.is_empty() {
                format!("Errore: {}", row_data.error)
            } else {
                row_data.status.clone()
            };
            let card_inner_w = (sidebar_w - pad * 2.0 - 24.0).max(120.0);
            let inspector = neu_inset(
                column![
                    text(elide_right(&row_data.title, card_inner_w, 7.0 * fs))
                        .size(scaled_px(12.0, fs))
                        .font(font_bold())
                        .color(ThemeTokens::TEXT),
                    text(elide_right(&status_text, card_inner_w, 5.8 * fs))
                        .size(scaled_px(10.0, fs))
                        .font(font_regular())
                        .color(TEXT_MUTED),
                    row![
                        neu_btn(
                            "Aggiorna",
                            Length::Fill,
                            fit_text(30.0, fs),
                            ThemeTokens::SMALL_RADIUS,
                            scaled_px(10.0, fs),
                            false,
                            !self.refresh_state.active,
                            Some(Message::RefreshSelectedFeed),
                        ),
                        neu_btn(
                            "Modifica",
                            Length::Fill,
                            fit_text(30.0, fs),
                            ThemeTokens::SMALL_RADIUS,
                            scaled_px(10.0, fs),
                            false,
                            true,
                            Some(Message::OpenEditFeed),
                        ),
                        neu_btn(
                            "Rimuovi",
                            Length::Fill,
                            fit_text(30.0, fs),
                            ThemeTokens::SMALL_RADIUS,
                            scaled_px(10.0, fs),
                            false,
                            true,
                            Some(Message::OpenRemoveFeed),
                        ),
                    ]
                    .spacing(6)
                    .width(Length::Fill),
                ]
                .spacing(6)
                .width(Length::Fill),
            )
            .width(Length::Fill)
            .height(Length::Fixed((94.0 * fs.max(1.0)).round()))
            .padding(11)
            .radius(ThemeTokens::CONTROL_RADIUS);

            panel_col = panel_col.push(inspector);
        }

        live_panel(
            panel_col,
            true,
            self.live_resizing(),
            Length::Fixed(sidebar_w),
            Length::Fill,
            pad,
            ThemeTokens::PANEL_RADIUS,
        )
    }

    fn view_sidebar_separator(&self) -> Element<'_, Message> {
        let grip = container(Space::new().width(1.0).height(42.0)).style(|_| container::Style {
            background: Some(Background::Color(TEXT_MUTED)),
            ..Default::default()
        });
        let bar = neu_inset(
            container(grip)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center),
        )
        .width(Length::Fixed(6.0))
        .height(Length::Fill)
        .radius(3.0);

        mouse_area(bar)
            .on_press(Message::SidebarDragStart)
            .interaction(iced::mouse::Interaction::ResizingHorizontally)
            .into()
    }

    fn view_content_area(
        &self,
        compact: bool,
        dense: bool,
        article_gap: f32,
        fs: f32,
    ) -> Element<'_, Message> {
        let visible_n = self.visible_article_indices.len();
        let total_n = self.all_articles.len();
        let count_label = if visible_n == total_n {
            if total_n == 1 {
                "1 articolo".to_string()
            } else {
                format!("{total_n} articoli")
            }
        } else {
            format!("{visible_n} di {total_n} articoli")
        };

        let mut sub_row = row![
            column![
                text("VISTA CORRENTE")
                    .size(scaled_px(10.0, fs))
                    .font(font_bold())
                    .color(TEXT_MUTED),
                text(elide_right(
                    &self.scope_title,
                    if compact { 220.0 } else { 320.0 },
                    9.8 * fs,
                ))
                .size(scaled_px(18.0, fs))
                .font(font_semibold())
                .color(ThemeTokens::TEXT),
                text(count_label)
                    .size(scaled_px(11.0, fs))
                    .font(font_regular())
                    .color(ThemeTokens::MUTED),
            ]
            .spacing(1)
            .width(Length::Fill),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .height(Length::Fill);

        if !dense {
            sub_row = sub_row.push(
                text("Solo non letti")
                    .size(scaled_px(12.0, fs))
                    .font(font_regular())
                    .color(ThemeTokens::MUTED),
            );
        }
        sub_row = sub_row.push(neu_toggle(self.unread_only, Message::ToggleUnreadOnly));

        let sub_header = live_panel(
            sub_row,
            false,
            self.live_resizing(),
            Length::Fill,
            Length::Fixed((70.0 * fs.max(1.0)).round()),
            [8, 18],
            ThemeTokens::CARD_RADIUS,
        );

        // Compute responsive article list panel width
        let shell_margin = if compact { 14.0 } else { 20.0 };
        let workspace_gap = if compact { 12.0 } else { 14.0 };
        let sep_w = if compact { 0.0 } else { 6.0 + workspace_gap };
        let free_w = self.window_size.width
            - shell_margin * 2.0
            - self.effective_sidebar_width()
            - workspace_gap
            - sep_w;
        let content_w = free_w.max(500.0);
        let min_list_w = if dense {
            270.0
        } else if compact {
            290.0
        } else {
            330.0
        };
        let max_list_w = if compact { 330.0 } else { 430.0 };
        let list_w = (content_w * if compact { 0.46 } else { 0.44 }).clamp(min_list_w, max_list_w);

        let article_list = self.view_article_list(compact, list_w, fs);
        let detail_panel = self.view_detail_panel(compact, free_w - list_w - article_gap, fs);

        column![
            sub_header,
            row![article_list, detail_panel]
                .spacing(article_gap)
                .width(Length::Fill)
                .height(Length::Fill),
        ]
        .spacing(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_article_list(&self, compact: bool, list_w: f32, fs: f32) -> Element<'_, Message> {
        let pad = if compact { 10.0 } else { 12.0 };
        let inner_w = (list_w - pad * 2.0).max(180.0);

        let body: Element<'_, Message> = if self.visible_article_indices.is_empty() {
            let empty_glyph: Element<'_, Message> = match self.icons.empty_article() {
                Some(h) => iced_image(h).width(28).height(28).into(),
                None => Space::new().width(28.0).height(28.0).into(),
            };
            container(
                column![
                    empty_glyph,
                    text("Nessun articolo da mostrare")
                        .size(scaled_px(13.0, fs))
                        .font(font_bold())
                        .color(ThemeTokens::TEXT),
                    text("Aggiorna i feed o modifica i filtri.")
                        .size(scaled_px(11.0, fs))
                        .font(font_regular())
                        .color(TEXT_MUTED),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
        } else {
            // Windowed virtualization: only build & shape `[first - 2 .. last + 2]` visible rows
            // so 200-500 articles never bloat cosmic-text caches or layout time.
            let row_pitch = self.row_pitch();
            let total_rows = self.visible_article_indices.len();
            let max_scroll_y = (total_rows as f32 * row_pitch - self.article_viewport_h).max(0.0);
            let clamped_scroll_y = self.article_scroll_y.clamp(0.0, max_scroll_y);
            let first = ((clamped_scroll_y / row_pitch).floor() as usize).saturating_sub(2);
            let visible_slots = ((self.article_viewport_h / row_pitch).ceil() as usize) + 5;
            let end = (first + visible_slots).min(total_rows);
            let start = first.min(end);

            let mut col = column![].spacing(0).width(Length::Fill);
            if start > 0 {
                col = col.push(Space::new().height(Length::Fixed(start as f32 * row_pitch)));
            }

            for (idx, row_data) in self.visible_article_indices[start..end]
                .iter()
                .enumerate()
                .map(|(offset, &all_idx)| (start + offset, &self.all_articles[all_idx]))
            {
                let selected =
                    self.selected_article_id.as_deref() == Some(row_data.item.id.as_str());
                // Rows draw the same shapes whether read or not: the renderer compares frames
                // by position and would redraw all the rows below.
                let top_div = container(divider_line(idx > 0 && !selected))
                    .padding([0, 8])
                    .width(Length::Fill);
                col = col.push(top_div);

                let title_color = if selected {
                    ThemeTokens::ACCENT
                } else if row_data.item.read {
                    ThemeTokens::MUTED
                } else {
                    ThemeTokens::TEXT
                };

                let dot_color = if row_data.item.read {
                    Color::TRANSPARENT
                } else {
                    ThemeTokens::ACCENT
                };
                let unread_dot = container(Space::new().width(7.0).height(7.0)).style(move |_| {
                    container::Style {
                        background: Some(Background::Color(dot_color)),
                        border: Border {
                            color: Color::TRANSPARENT,
                            width: 0.0,
                            radius: 4.0.into(),
                        },
                        ..Default::default()
                    }
                });

                let title_text = if row_data.item.title.is_empty() {
                    "Senza titolo"
                } else {
                    row_data.item.title.as_str()
                };

                let rel = format_relative_time(row_data.item.published, self.now_cache);

                let item_content = column![
                    row![
                        text(elide_right(title_text, inner_w - 44.0, 7.8 * fs))
                            .size(scaled_px(13.0, fs))
                            .wrapping(text::Wrapping::None)
                            .font(if row_data.item.read {
                                font_regular()
                            } else {
                                font_semibold()
                            })
                            .color(title_color)
                            .width(Length::Fill),
                        unread_dot,
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                    row![
                        text(elide_right(
                            &row_data.source_title,
                            inner_w - fit_text(90.0, fs),
                            6.4 * fs
                        ))
                        .size(scaled_px(10.0, fs))
                        .wrapping(text::Wrapping::None)
                        .font(font_regular())
                        .color(ThemeTokens::MUTED)
                        .width(Length::Fill),
                        text(rel)
                            .size(scaled_px(10.0, fs))
                            .font(font_regular())
                            .color(TEXT_MUTED),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
                ]
                .spacing(10)
                .width(Length::Fill);

                let styled_item: Element<'_, Message> = if selected {
                    container(
                        neu_inset(item_content)
                            .width(Length::Fill)
                            .height(Length::Fixed(fit_text(ROW_HEIGHT, fs) - 4.0))
                            .padding([10, 12])
                            .radius(ThemeTokens::SMALL_RADIUS),
                    )
                    .padding(2)
                    .style(|_| container::Style {
                        border: Border {
                            color: ACCENT_BORDER,
                            width: 1.0,
                            radius: ThemeTokens::SMALL_RADIUS.into(),
                        },
                        ..Default::default()
                    })
                    .into()
                } else {
                    container(item_content)
                        .width(Length::Fill)
                        .height(Length::Fixed(fit_text(ROW_HEIGHT, fs)))
                        .padding([12, 12])
                        .into()
                };

                col = col.push(
                    mouse_area(styled_item)
                        .on_press(Message::SelectArticle(idx))
                        .interaction(iced::mouse::Interaction::Pointer),
                );
            }

            let trailing = total_rows.saturating_sub(end);
            if trailing > 0 {
                col = col.push(Space::new().height(Length::Fixed(trailing as f32 * row_pitch)));
            }

            scrollable(col)
                .id(self.article_scroll_id.clone())
                .width(Length::Fill)
                .height(Length::Fill)
                .on_scroll(Message::ArticleListScrolled)
                .style(styles::neu_scrollbar)
                .into()
        };

        live_panel(
            body,
            true,
            self.live_resizing(),
            Length::Fixed(list_w),
            Length::Fill,
            pad,
            ThemeTokens::PANEL_RADIUS,
        )
    }

    fn view_detail_panel(&self, compact: bool, panel_w: f32, fs: f32) -> Element<'_, Message> {
        let pad = if compact { 22.0 } else { 32.0 };
        let body: Element<'_, Message> = if let Some(article) = &self.selected_article {
            let local_dt = article
                .published
                .to_zoned(TimeZone::system())
                .strftime("%d/%m/%Y %H:%M")
                .to_string();

            let gap = if compact { 12.0 } else { 14.0 };
            let mut content = column![
                row![
                    text(self.selected_article_source.clone())
                        .size(scaled_px(11.0, fs))
                        .font(font_bold())
                        .color(ThemeTokens::ACCENT)
                        .width(Length::Fill),
                    text(local_dt)
                        .size(scaled_px(11.0, fs))
                        .font(font_regular())
                        .color(TEXT_MUTED),
                ]
                .align_y(Alignment::Center)
                .width(Length::Fill),
                text(article.title.clone())
                    .size(scaled_px(24.0, fs))
                    .line_height(1.18)
                    .font(font_semibold())
                    .color(ThemeTokens::TEXT)
                    .width(Length::Fill),
            ]
            .spacing(gap)
            .width(Length::Fill);

            if !article.author.is_empty() {
                content = content.push(
                    text(format!("Di {}", article.author))
                        .size(scaled_px(12.0, fs))
                        .font(font_regular())
                        .color(ThemeTokens::MUTED),
                );
            }

            let summary_str = if article.summary.is_empty() {
                "Nessun sommario disponibile per questo articolo."
            } else {
                article.summary.as_str()
            };

            content = content.push(divider_line(true)).push(
                text(summary_str)
                    .size(scaled_px(14.0, fs))
                    .line_height(1.6)
                    .font(font_regular())
                    .color(ThemeTokens::TEXT)
                    .width(Length::Fill),
            );

            // The title scrolls too: a long one must not push the buttons away.
            let content_scroll = scrollable(content)
                .id(self.detail_scroll_id.clone())
                .spacing(6)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(styles::neu_scrollbar);

            // Share the row when the default buttons do not fit, then stack them
            // when even half a row is too narrow for a label.
            let inner_w = panel_w - pad * 2.0;
            let larger = fit_text(164.0, fs) > 164.0;
            let shared = larger || inner_w < 164.0 + 148.0 + 10.0;
            let stacked = inner_w < 2.0 * (116.0 * fs + 6.0) + 10.0;
            let action_w = |base: f32| {
                if shared {
                    Length::Fill
                } else {
                    Length::Fixed(base)
                }
            };
            let action_h = fit_text(42.0, fs);
            let open_btn = neu_btn(
                "Apri nel browser",
                action_w(164.0),
                action_h,
                14.0,
                scaled_px(13.0, fs),
                true,
                !article.link.is_empty(),
                Some(Message::OpenSelectedArticle),
            );
            let read_btn = neu_btn(
                if article.read {
                    "Già letto"
                } else {
                    "Segna come letto"
                },
                action_w(148.0),
                action_h,
                14.0,
                scaled_px(13.0, fs),
                false,
                !article.read,
                Some(Message::MarkSelectedRead),
            );
            let actions: Element<'_, Message> = if stacked {
                column![open_btn, read_btn].spacing(8).into()
            } else {
                row![open_btn, read_btn].spacing(10).into()
            };

            column![content_scroll, actions].spacing(gap).into()
        } else {
            let empty_glyph: Element<'_, Message> = match self.icons.empty_article() {
                Some(h) => iced_image(h).width(32).height(32).into(),
                None => Space::new().width(32.0).height(32.0).into(),
            };
            container(
                column![
                    empty_glyph,
                    text("Seleziona un articolo")
                        .size(scaled_px(14.0, fs))
                        .font(font_bold())
                        .color(ThemeTokens::TEXT),
                    text("Il contenuto testuale apparirà qui.")
                        .size(scaled_px(11.0, fs))
                        .font(font_regular())
                        .color(TEXT_MUTED),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
        };

        live_panel(
            body,
            true,
            self.live_resizing(),
            Length::Fill,
            Length::Fill,
            pad,
            ThemeTokens::PANEL_RADIUS,
        )
    }

    /// Modal footer: `leading` element, "Annulla", then the accent submit button
    /// (`labels` = idle/busy text). Both buttons are disabled while the modal is busy.
    fn modal_actions<'a>(
        &self,
        leading: impl Into<Element<'a, Message>>,
        labels: (&'static str, &'static str),
        submit_width: f32,
        on_submit: Message,
        fs: f32,
    ) -> widget::Row<'a, Message> {
        let (idle, busy) = labels;
        row![
            leading.into(),
            neu_btn(
                "Annulla",
                Length::Fixed(fit_text(110.0, fs)),
                42.0,
                14.0,
                scaled_px(13.0, fs),
                false,
                !self.modal_busy,
                Some(Message::CloseModal),
            ),
            neu_btn(
                if self.modal_busy { busy } else { idle },
                Length::Fixed(fit_text(submit_width, fs)),
                42.0,
                14.0,
                scaled_px(13.0, fs),
                true,
                !self.modal_busy,
                Some(on_submit),
            ),
        ]
        .spacing(10)
    }

    fn view_modal<'a>(&'a self, modal: &'a ModalState, fs: f32) -> Element<'a, Message> {
        let (eyebrow, title, body): (&str, &str, Element<'a, Message>) = match modal {
            ModalState::AddFeed { url, title } => (
                "Sorgente",
                "Aggiungi un feed",
                column![
                    text("URL del feed o del sito")
                        .size(scaled_px(11.0, fs))
                        .color(ThemeTokens::MUTED),
                    neu_text_field(
                        "https://example.com/feed.xml",
                        url,
                        fs,
                        Message::AddUrlChanged,
                        Some(Message::SubmitAddFeed),
                        None,
                    ),
                    text("Titolo personalizzato")
                        .size(scaled_px(11.0, fs))
                        .color(ThemeTokens::MUTED),
                    neu_text_field(
                        "Opzionale",
                        title,
                        fs,
                        Message::AddTitleChanged,
                        Some(Message::SubmitAddFeed),
                        None,
                    ),
                    text("Se il sito espone un feed RSS/Atom diretto, usa quell’indirizzo.")
                        .size(scaled_px(11.0, fs))
                        .color(TEXT_MUTED),
                    Space::new().height(Length::Fill),
                    self.modal_actions(
                        Space::new().width(Length::Fill),
                        ("Aggiungi feed", "Aggiungo…"),
                        140.0,
                        Message::SubmitAddFeed,
                        fs,
                    ),
                ]
                .spacing(12)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            ),
            ModalState::EditFeed {
                title,
                category,
                url,
                enabled,
                ..
            } => (
                "Sorgente",
                "Modifica feed",
                column![
                    text("Titolo")
                        .size(scaled_px(11.0, fs))
                        .color(ThemeTokens::MUTED),
                    neu_text_field(
                        "Titolo",
                        title,
                        fs,
                        Message::EditTitleChanged,
                        Some(Message::SubmitEditFeed),
                        None,
                    ),
                    text("Categoria")
                        .size(scaled_px(11.0, fs))
                        .color(ThemeTokens::MUTED),
                    neu_text_field(
                        "Es. Tecnologia",
                        category,
                        fs,
                        Message::EditCategoryChanged,
                        Some(Message::SubmitEditFeed),
                        None,
                    ),
                    row![
                        text("Includi negli aggiornamenti")
                            .size(scaled_px(12.0, fs))
                            .color(ThemeTokens::MUTED)
                            .width(Length::Fill),
                        neu_toggle(*enabled, Message::EditToggleEnabled),
                    ]
                    .align_y(Alignment::Center),
                    text(url.clone())
                        .size(scaled_px(10.0, fs))
                        .color(TEXT_MUTED),
                    Space::new().height(Length::Fill),
                    self.modal_actions(
                        Space::new().width(Length::Fill),
                        ("Salva", "Salvo…"),
                        110.0,
                        Message::SubmitEditFeed,
                        fs,
                    ),
                ]
                .spacing(12)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            ),
            ModalState::RemoveFeed { title, .. } => (
                "Conferma",
                "Rimuovi feed",
                column![
                    text(format!(
                        "Rimuovere “{title}” e gli articoli salvati associati a questa sorgente?"
                    ))
                    .size(scaled_px(13.0, fs))
                    .color(ThemeTokens::MUTED),
                    Space::new().height(Length::Fill),
                    self.modal_actions(
                        Space::new().width(Length::Fill),
                        ("Rimuovi", "Rimuovo…"),
                        110.0,
                        Message::SubmitRemoveFeed,
                        fs,
                    ),
                ]
                .spacing(20)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            ),
            ModalState::Settings {
                interval,
                auto_read,
                notify,
                close_to_tray,
                scale,
            } => {
                let mut interval_row = row![].spacing(6);
                for mins in [1i64, 5, 15, 30, 60, 120, 360] {
                    let lbl = if mins < 60 {
                        format!("{mins}m")
                    } else {
                        format!("{}h", mins / 60)
                    };
                    interval_row = interval_row.push(neu_btn(
                        lbl,
                        Length::Fixed(58.0),
                        34.0,
                        12.0,
                        scaled_px(11.0, fs),
                        *interval == mins,
                        true,
                        Some(Message::SettingsIntervalChanged(mins)),
                    ));
                }

                let scale_pct = format!("{}%", (scale * 100.0).round() as i32);

                (
                    "Preferenze",
                    "Impostazioni",
                    column![
                        text("Aggiornamento automatico")
                            .size(scaled_px(13.0, fs))
                            .font(font_bold())
                            .color(ThemeTokens::TEXT),
                        interval_row,
                        divider_line(true),
                        row![
                            text("Segna letto quando cambi articolo")
                                .size(scaled_px(12.0, fs))
                                .color(ThemeTokens::MUTED)
                                .width(Length::Fill),
                            neu_toggle(*auto_read, Message::SettingsToggleAutoRead),
                        ]
                        .align_y(Alignment::Center),
                        row![
                            text("Notifiche desktop per nuovi articoli")
                                .size(scaled_px(12.0, fs))
                                .color(ThemeTokens::MUTED)
                                .width(Length::Fill),
                            neu_toggle(*notify, Message::SettingsToggleNotify),
                        ]
                        .align_y(Alignment::Center),
                        row![
                            text("Chiudi la finestra nel tray")
                                .size(scaled_px(12.0, fs))
                                .color(ThemeTokens::MUTED)
                                .width(Length::Fill),
                            neu_toggle(*close_to_tray, Message::SettingsToggleCloseToTray),
                        ]
                        .align_y(Alignment::Center),
                        divider_line(true),
                        row![
                            text("Dimensione testo")
                                .size(scaled_px(12.0, fs))
                                .color(ThemeTokens::MUTED)
                                .width(Length::Fixed(180.0)),
                            neu_btn(
                                "−",
                                Length::Fixed(36.0),
                                32.0,
                                12.0,
                                scaled_px(14.0, fs),
                                false,
                                true,
                                Some(Message::SettingsScaleDelta(-0.05)),
                            ),
                            neu_inset(
                                container(
                                    text(scale_pct)
                                        .size(scaled_px(11.0, fs))
                                        .color(ThemeTokens::TEXT),
                                )
                                .width(Length::Fill)
                                .height(Length::Fill)
                                .align_x(Horizontal::Center)
                                .align_y(Vertical::Center),
                            )
                            .width(Length::Fixed(70.0))
                            .height(Length::Fixed(32.0))
                            .radius(12.0),
                            neu_btn(
                                "+",
                                Length::Fixed(36.0),
                                32.0,
                                12.0,
                                scaled_px(14.0, fs),
                                false,
                                true,
                                Some(Message::SettingsScaleDelta(0.05)),
                            ),
                            Space::new().width(Length::Fill),
                            neu_btn(
                                "Apri log",
                                Length::Fixed(90.0),
                                34.0,
                                12.0,
                                scaled_px(11.0, fs),
                                false,
                                true,
                                Some(Message::OpenLog),
                            ),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center),
                        Space::new().height(Length::Fill),
                        self.modal_actions(
                            text(format!("Versione {}", AppMeta::VERSION))
                                .size(scaled_px(11.0, fs))
                                .color(TEXT_MUTED)
                                .width(Length::Fill),
                            ("Salva", "Salvo…"),
                            110.0,
                            Message::SubmitSettings,
                            fs,
                        )
                        .align_y(Alignment::Center),
                    ]
                    .spacing(12)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into(),
                )
            }
            ModalState::LogViewer {
                path,
                wrapped_lines,
                scroll_y,
                viewport_h,
                ..
            } => {
                let line_px = scaled_px(10.0, fs);
                let line_h = log_line_height(fs);
                let log_body: Element<'a, Message> = if wrapped_lines.is_empty() {
                    text("Il log è vuoto.")
                        .size(line_px)
                        .font(font_mono())
                        .color(ThemeTokens::MUTED)
                        .width(Length::Fill)
                        .into()
                } else {
                    let total = wrapped_lines.len();
                    let max_scroll = (total as f32 * line_h - *viewport_h).max(0.0);
                    let clamped_y = scroll_y.clamp(0.0, max_scroll);
                    let first = ((clamped_y / line_h).floor() as usize).saturating_sub(2);
                    let visible = ((*viewport_h / line_h).ceil() as usize) + 5;
                    let end = (first + visible).min(total);
                    let start = first.min(end);

                    let mut col = column![].spacing(0).width(Length::Fill);
                    if start > 0 {
                        col = col.push(Space::new().height(Length::Fixed(start as f32 * line_h)));
                    }
                    for line in &wrapped_lines[start..end] {
                        col = col.push(
                            container(
                                text(line.as_str())
                                    .size(line_px)
                                    .wrapping(text::Wrapping::None)
                                    .font(font_mono())
                                    .color(ThemeTokens::MUTED),
                            )
                            .width(Length::Fill)
                            .height(Length::Fixed(line_h))
                            .align_y(Vertical::Center),
                        );
                    }
                    let trailing = total.saturating_sub(end);
                    if trailing > 0 {
                        col =
                            col.push(Space::new().height(Length::Fixed(trailing as f32 * line_h)));
                    }
                    col.into()
                };

                (
                    "Diagnostica",
                    "Log applicazione",
                    column![
                        text(path.clone())
                            .size(scaled_px(10.0, fs))
                            .color(TEXT_MUTED),
                        neu_inset(
                            scrollable(log_body)
                                .id(self.log_scroll_id.clone())
                                .width(Length::Fill)
                                .height(Length::Fill)
                                .on_scroll(Message::LogScrolled)
                                .style(styles::neu_scrollbar),
                        )
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .padding(12)
                        .radius(ThemeTokens::CONTROL_RADIUS),
                        row![
                            Space::new().width(Length::Fill),
                            neu_btn(
                                "Copia",
                                Length::Fixed(fit_text(100.0, fs)),
                                38.0,
                                14.0,
                                scaled_px(12.0, fs),
                                false,
                                true,
                                Some(Message::CopyLog),
                            ),
                            neu_btn(
                                "Chiudi",
                                Length::Fixed(fit_text(100.0, fs)),
                                38.0,
                                14.0,
                                scaled_px(12.0, fs),
                                false,
                                true,
                                Some(Message::CloseModal),
                            ),
                        ]
                        .spacing(10),
                    ]
                    .spacing(10)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into(),
                )
            }
        };

        modal_surface(
            eyebrow,
            title,
            fs,
            self.window_size.width,
            self.window_size.height,
            Message::CloseModal,
            body,
        )
    }
}

/// Format sidebar status string for one feed source.
fn format_source_status(
    enabled: bool,
    last_updated: Option<Timestamp>,
    local_tz: &TimeZone,
) -> String {
    match last_updated {
        _ if !enabled => "In pausa".to_string(),
        Some(ts) => {
            let z = ts.to_zoned(local_tz.clone());
            format!("Aggiornato {}", z.strftime("%d/%m %H:%M"))
        }
        None => "Mai aggiornato".to_string(),
    }
}

/// Height of one row in the log viewer.
fn log_line_height(font_scale: f32) -> f32 {
    (scaled_px(10.0, font_scale) * 1.4).ceil()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write the latest wanted preferences.
fn write_wanted_prefs(mgr: &SettingsManager, wanted: &Mutex<Settings>) -> Result<(), String> {
    mgr.update(|s| copy_prefs(&lock(wanted), s))
        .map(drop)
        .map_err(|e| e.to_string())
}

impl Drop for NewsApp {
    /// iced stops without `begin_shutdown` when it cannot draw the window (and `main`
    /// then starts again with OpenGL): save what `begin_shutdown` would have saved.
    fn drop(&mut self) {
        if !self.shutting_down {
            info!("Interfaccia chiusa senza arresto ordinato: salvo i dati");
            self.stop_services();
        }
    }
}

/// Copy the preferences the main window changes directly into `to`.
fn copy_prefs(from: &Settings, to: &mut Settings) {
    to.show_unread_only = from.show_unread_only;
    to.source_split_width = from.source_split_width;
    to.window_width = from.window_width;
    to.window_height = from.window_height;
}

/// Wrap raw log lines to at most `max_cols` monospace columns per visual row, counting wide
/// characters (CJK, emoji) as two and tabs as eight like the text engine, so the log viewer can virtualize fixed-height rows
/// without losing text.
fn wrap_log_lines(lines: &[String], max_cols: usize) -> Vec<String> {
    let limit = max_cols.max(16);
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let mut start = 0usize;
        let mut cols = 0usize;
        for (idx, c) in line.char_indices() {
            let width = if c == '\t' { 8 } else { c.width().unwrap_or(0) };
            if cols + width > limit && idx > start {
                out.push(line[start..idx].to_string());
                start = idx;
                cols = 0;
            }
            cols += width;
        }
        out.push(line[start..].to_string());
    }
    out
}

/// Async stream awaiting POSIX `SIGTERM` and `SIGINT` without any polling timer.
/// After receiving the first signal, restores `SIG_DFL` so a second signal
/// guarantees immediate termination if shutdown stalls.
fn posix_signal_stream() -> BoxStream<'static, Message> {
    Box::pin(stream::unfold(false, |done| async move {
        if done {
            return std::future::pending().await;
        }
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let mut sigint =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

        match (sigterm.as_mut(), sigint.as_mut()) {
            (Some(t), Some(i)) => {
                tokio::select! {
                    _ = t.recv() => {}
                    _ = i.recv() => {}
                }
            }
            (Some(t), None) => {
                let _ = t.recv().await;
            }
            (None, Some(i)) => {
                let _ = i.recv().await;
            }
            (None, None) => return std::future::pending().await,
        }

        // Restore default disposition so a second SIGTERM/SIGINT terminates immediately.
        // SAFETY: `libc::signal` with `SIG_DFL` is async-signal-safe and standard POSIX.
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
        }
        Some((Message::PosixSignal, true))
    }))
}

/// Shared object a subscription reads from, told apart by its address.
struct Source<T>(Arc<T>);

impl<T> Hash for Source<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

type TrayReceiver = Mutex<Option<tokio_mpsc::UnboundedReceiver<TrayCommand>>>;

fn tray_command_stream(source: &Source<TrayReceiver>) -> BoxStream<'static, Message> {
    let rx_slot = Arc::clone(&source.0);
    lazy_stream(move || {
        let rx = rx_slot.lock().ok().and_then(|mut g| g.take());
        stream::unfold(rx, |mut maybe_rx| async move {
            let Some(ref mut receiver) = maybe_rx else {
                return std::future::pending().await;
            };
            let cmd = receiver.recv().await?;
            Some((Message::TrayCommandReceived(cmd), maybe_rx))
        })
        .boxed()
    })
}

/// Build the stream on its first poll, inside the async runtime.
fn lazy_stream(
    build: impl FnOnce() -> BoxStream<'static, Message> + Send + 'static,
) -> BoxStream<'static, Message> {
    stream::once(async move { build() }).flatten().boxed()
}

/// A second launch asks this instance to show its window.
fn show_request_stream(
    source: &Source<Mutex<Option<UnixDatagram>>>,
) -> BoxStream<'static, Message> {
    let socket_slot = Arc::clone(&source.0);
    lazy_stream(move || {
        let socket = socket_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .and_then(|socket| tokio::net::UnixDatagram::from_std(socket).ok());
        stream::unfold(socket, |socket| async move {
            let Some(listener) = &socket else {
                return std::future::pending().await;
            };
            if let Err(err) = next_show_request(listener).await {
                error!("Richieste di altre istanze interrotte: {err}");
                return std::future::pending().await;
            }
            Some((
                Message::TrayCommandReceived(TrayCommand::ShowWindow),
                socket,
            ))
        })
        .boxed()
    })
}

fn feed_event_stream(source: &Source<FeedManager>) -> BoxStream<'static, Message> {
    let feed_mgr = Arc::clone(&source.0);
    lazy_stream(move || {
        stream::unfold(feed_mgr.subscribe(), |mut receiver| async move {
            loop {
                match receiver.recv().await {
                    Ok(ev) => return Some((Message::FeedEventReceived(ev), receiver)),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        return std::future::pending().await;
                    }
                }
            }
        })
        .boxed()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use na_infra::single_instance::{self, InstanceClaim};

    fn app_in(dir: &tempfile::TempDir, start_hidden: bool) -> NewsApp {
        let paths = AppPaths::in_root(dir.path());
        paths.ensure_user_dirs().unwrap();
        let InstanceClaim::Primary(instance) = single_instance::claim(&paths.data_dir) else {
            panic!("the temporary data directory must be free");
        };
        let flags = AppFlags {
            autostart: false,
            enable_tray: false,
            start_hidden,
        };
        NewsApp::new(flags, paths, instance).0
    }

    fn report(success: usize, failed: usize) -> RefreshAllReport {
        RefreshAllReport {
            success,
            failed,
            cancelled: 0,
            errors: Vec::new(),
        }
    }

    #[test]
    fn hidden_start_without_tray_opens_the_window() {
        let dir = tempfile::tempdir().unwrap();
        assert!(app_in(&dir, true).main_window.is_some());
    }

    #[test]
    fn showing_while_the_window_opens_does_not_open_another() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        let first = app.main_window.unwrap();
        let _ = app.update(Message::TrayCommandReceived(TrayCommand::ShowWindow));
        assert_eq!(app.main_window, Some(first));

        // Once open it is replaced, so that it comes to the front on Wayland.
        let _ = app.update(Message::WindowOpened(first));
        app.article_scroll_y = 500.0;
        let _ = app.update(Message::TrayCommandReceived(TrayCommand::ShowWindow));
        assert!(app.main_window.is_some_and(|id| id != first));
        assert!(!app.window_ready);
        assert_eq!(app.article_scroll_y, 0.0);
    }

    #[test]
    fn large_text_never_changes_the_chosen_sidebar_width() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        app.window_size = Size::new(1280.0, 800.0);
        app.settings.font_scale_factor = 1.5;
        app.sidebar_width = 240.0;
        let min = app.sidebar_min_width();
        assert!(min > 240.0);
        assert_eq!(app.resized_sidebar(240.0, 0.0), 240.0);
        assert_eq!(app.resized_sidebar(240.0, -16.0), 240.0);
        assert_eq!(app.resized_sidebar(240.0, 16.0), min + 16.0);
        assert_eq!(app.resized_sidebar(400.0, -16.0), 384.0);
        assert_eq!(app.resized_sidebar(min + 16.0, -16.0), min);
        assert_eq!(app.resized_sidebar(min - 10.0, -1.0), min - 11.0);

        // The chosen width is not on screen here: steps must not change it.
        app.window_size = Size::new(1100.0, 800.0);
        let _ = app.update(Message::SidebarStepResize(16));
        assert_eq!(app.sidebar_width, 240.0);
    }

    #[test]
    fn preference_saves_always_end_with_the_latest_values() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        let first = app.unread_only;

        // A save started for the first toggle runs only after the second one.
        let _ = app.update(Message::ToggleUnreadOnly);
        let _ = app.update(Message::ToggleUnreadOnly);
        write_wanted_prefs(&app.settings_mgr, &app.wanted_prefs).unwrap();
        assert_eq!(app.settings_mgr.snapshot().show_unread_only, first);

        // Saving the settings dialog meanwhile does not bring back an older filter.
        let _ = app.update(Message::ToggleUnreadOnly);
        let older = app.settings_mgr.snapshot();
        let _ = app.update(Message::SettingsSaved(Ok(older)));
        assert_eq!(app.settings.show_unread_only, !first);

        // Closing writes what is still unsaved, and a save that runs late keeps it.
        app.save_prefs_now();
        write_wanted_prefs(&app.settings_mgr, &app.wanted_prefs).unwrap();
        let on_disk = SettingsManager::new(app.paths.settings_file.clone());
        assert_eq!(on_disk.snapshot().show_unread_only, !first);
    }

    #[test]
    fn log_lines_wrap_by_their_width_on_screen() {
        let lines = vec![
            "a".repeat(40),
            String::new(),
            "日本".repeat(10),
            "ab\tcd".to_string(),
            "abcdefghij\tk".to_string(),
        ];
        let wrapped = wrap_log_lines(&lines, 16);
        assert_eq!(
            wrapped,
            vec![
                "a".repeat(16),
                "a".repeat(16),
                "a".repeat(8),
                String::new(),
                "日本".repeat(4),
                "日本".repeat(4),
                "日本".repeat(2),
                "ab\tcd".to_string(),
                "abcdefghij".to_string(),
                "\tk".to_string(),
            ]
        );
    }

    #[test]
    fn resizing_keeps_the_same_log_line_at_the_top() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        let id = app.main_window.unwrap();
        let _ = app.update(Message::WindowResized(id, Size::new(1920.0, 1000.0)));
        let raw_lines: Vec<String> = (0..50)
            .map(|i| format!("{i:03}{}", "x".repeat(120)))
            .collect();
        let columns = app.log_columns();
        let wrapped_lines = wrap_log_lines(&raw_lines, columns);
        let line_h = log_line_height(app.font_scale());
        let top = wrapped_lines
            .iter()
            .position(|l| l.starts_with("020"))
            .unwrap();
        app.modal = Some(ModalState::LogViewer {
            path: String::new(),
            raw_lines,
            wrapped_lines,
            columns,
            scroll_y: top as f32 * line_h,
            viewport_h: 400.0,
        });

        let _ = app.update(Message::WindowResized(id, Size::new(560.0, 700.0)));
        let Some(ModalState::LogViewer {
            wrapped_lines,
            columns: now,
            scroll_y,
            ..
        }) = &app.modal
        else {
            panic!("the log stays open");
        };
        assert!(*now < columns);
        let line_h = log_line_height(app.font_scale());
        assert!(wrapped_lines[(*scroll_y / line_h) as usize].starts_with("020"));
    }

    #[test]
    fn showing_the_window_at_its_size_is_not_a_resize() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        let id = app.main_window.unwrap();
        let _ = app.update(Message::WindowResized(id, app.window_size));
        assert!(!app.live_resizing());
        let _ = app.update(Message::WindowResized(id, Size::new(900.0, 600.0)));
        assert!(app.live_resizing());
    }

    #[test]
    fn resizing_keeps_the_same_articles_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        let id = app.main_window.unwrap();
        app.settings.font_scale_factor = 1.5;
        let _ = app.update(Message::WindowResized(id, Size::new(900.0, 600.0)));
        app.article_scroll_y = 100.0 * app.row_pitch();
        let before = app.row_pitch();
        app.resize_anchor_row = None;
        let _ = app.update(Message::WindowResized(id, Size::new(1400.0, 800.0)));
        // A late scroll notification with the old offset must not move the list.
        app.article_scroll_y = 100.0 * before;
        let _ = app.update(Message::WindowResized(id, Size::new(1920.0, 1080.0)));
        assert!(app.row_pitch() > before);
        assert!((app.article_scroll_y / app.row_pitch() - 100.0).abs() < 0.01);
    }

    #[test]
    fn only_requested_refreshes_show_a_toast() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);

        let _ = app.update(Message::AutoRefreshTick);
        let _ = app.update(Message::RefreshAllCompleted(report(1, 1)));
        assert!(app.toast.is_none());
        assert!(!app.refresh_state.active);

        let _ = app.update(Message::RefreshAll);
        let _ = app.update(Message::RefreshAllCompleted(report(2, 0)));
        assert_eq!(app.toast.as_ref().unwrap().message, "2 feed aggiornati");
    }

    #[test]
    fn damaged_feeds_are_reported_when_the_window_opens() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::in_root(dir.path());
        paths.ensure_user_dirs().unwrap();
        std::fs::write(&paths.feeds_file, "{").unwrap();
        let mut app = app_in(&dir, false);
        let window = app.main_window.unwrap();
        let _ = app.update(Message::WindowOpened(window));
        assert!(app.toast.as_ref().unwrap().is_error);
    }

    #[test]
    fn missing_icons_are_requested_once_until_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        let feed = app.feed_mgr.add("https://a.example/feed.xml", "A").unwrap();
        let _ = app.sync_navigation();
        assert!(app.pending_icons.contains(&feed.id()));
        let _ = app.update(Message::SiteIconMissed(feed.id()));
        assert!(app.pending_icons.is_empty());
    }

    #[test]
    fn edit_modal_can_pause_a_feed() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_in(&dir, false);
        let feed = app.feed_mgr.add("https://a.example/feed.xml", "A").unwrap();
        let _ = app.sync_all();
        let row = app
            .source_rows
            .iter()
            .position(|row| row.identifier == feed.id())
            .unwrap();
        let _ = app.update(Message::SelectSource(row));
        let _ = app.update(Message::OpenEditFeed);
        let _ = app.update(Message::EditToggleEnabled);
        let Some(ModalState::EditFeed { enabled, .. }) = app.modal else {
            panic!("edit modal must be open");
        };
        assert!(!enabled);
    }

    #[test]
    fn o1_unread_decrement_keeps_feed_category_all_and_total_exact() {
        use jiff::SignedDuration;
        use na_core::feed_serializer::serialize_catalog;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::in_root(dir.path());
        paths.ensure_user_dirs().unwrap();
        let now = Timestamp::now();

        let mut f1 = FeedSource::new("https://a.example/feed.xml", "Feed A");
        f1.category = "Tech".to_string();
        let sid1 = f1.id();
        f1.items = vec![
            FeedItem::from_raw(
                &sid1,
                "A1",
                "https://a.example/1",
                "",
                now - SignedDuration::from_mins(1),
                "",
                "a1",
            ),
            FeedItem::from_raw(
                &sid1,
                "A2",
                "https://a.example/2",
                "",
                now - SignedDuration::from_mins(2),
                "",
                "a2",
            ),
        ];

        let mut f2 = FeedSource::new("https://b.example/feed.xml", "Feed B");
        f2.category = "Tech".to_string();
        let sid2 = f2.id();
        f2.items = vec![FeedItem::from_raw(
            &sid2,
            "B1",
            "https://b.example/1",
            "",
            now - SignedDuration::from_mins(3),
            "",
            "b1",
        )];

        let mut f3 = FeedSource::new("https://c.example/feed.xml", "Feed C");
        let sid3 = f3.id();
        f3.items = vec![FeedItem::from_raw(
            &sid3,
            "C1",
            "https://c.example/1",
            "",
            now - SignedDuration::from_mins(4),
            "",
            "c1",
        )];

        std::fs::write(
            &paths.feeds_file,
            serialize_catalog([&f1, &f2, &f3]).unwrap(),
        )
        .unwrap();
        let mut app = app_in(&dir, false);
        app.settings.mark_read_on_select = true;

        let check_matches_catalog = |app: &NewsApp| {
            let summary = app.feed_mgr.get_source_summaries(app.now_cache);
            assert_eq!(app.total_unread, summary.total_unread);
            assert_eq!(app.source_rows[0].unread_count, summary.total_unread);
            let tech_expected: usize = summary
                .sources
                .iter()
                .filter(|s| s.category == "Tech")
                .map(|s| s.unread_count)
                .sum();
            let tech_idx = app.category_row_index["Tech"];
            assert_eq!(app.source_rows[tech_idx].unread_count, tech_expected);
            for src in &summary.sources {
                let row_idx = app.source_row_index[&src.id];
                assert_eq!(app.source_rows[row_idx].unread_count, src.unread_count);
            }
        };

        check_matches_catalog(&app);
        assert_eq!(app.total_unread, 4);

        // Select A1 (stays unread), then switch to A2 (auto-marks A1 read in O(1))
        let _ = app.update(Message::SelectArticle(0));
        check_matches_catalog(&app);
        assert_eq!(app.total_unread, 4);

        let _ = app.update(Message::SelectArticle(1));
        check_matches_catalog(&app);
        assert_eq!(app.total_unread, 3);
        assert!(app.all_articles[0].item.read);
        assert!(!app.all_articles[1].item.read);

        // Mark currently selected A2 read via MarkSelectedRead
        let _ = app.update(Message::MarkSelectedRead);
        check_matches_catalog(&app);
        assert_eq!(app.total_unread, 2);
        assert!(app.all_articles[1].item.read);

        // Repeat MarkSelectedRead on already-read A2 must NOT double-decrement
        let _ = app.update(Message::MarkSelectedRead);
        check_matches_catalog(&app);
        assert_eq!(app.total_unread, 2);

        // Select uncategorized C1 and mark read
        let _ = app.update(Message::SelectArticle(3));
        let _ = app.update(Message::MarkSelectedRead);
        check_matches_catalog(&app);
        assert_eq!(app.total_unread, 1);
    }

    #[test]
    fn single_source_refresh_event_updates_only_changed_row_and_deltas_accurately() {
        use jiff::SignedDuration;
        use na_core::feed_serializer::serialize_catalog;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::in_root(dir.path());
        paths.ensure_user_dirs().unwrap();
        let now = Timestamp::now();

        let mut f1 = FeedSource::new("https://a.example/feed.xml", "Feed A");
        f1.category = "News".to_string();
        let sid1 = f1.id();
        f1.items = vec![
            FeedItem::from_raw(
                &sid1,
                "A1",
                "https://a.example/1",
                "",
                now - SignedDuration::from_mins(1),
                "",
                "a1",
            ),
            FeedItem::from_raw(
                &sid1,
                "A2",
                "https://a.example/2",
                "",
                now - SignedDuration::from_mins(2),
                "",
                "a2",
            ),
        ];

        let mut f2 = FeedSource::new("https://b.example/feed.xml", "Feed B");
        f2.category = "News".to_string();
        let sid2 = f2.id();
        f2.items = vec![FeedItem::from_raw(
            &sid2,
            "B1",
            "https://b.example/1",
            "",
            now - SignedDuration::from_mins(3),
            "",
            "b1",
        )];

        std::fs::write(&paths.feeds_file, serialize_catalog([&f1, &f2]).unwrap()).unwrap();
        let mut app = app_in(&dir, false);
        assert_eq!(app.total_unread, 3);

        // Mutate read state in FeedManager directly (simulating a refresh that reduced unread count)
        app.feed_mgr.mark_read(&sid1, &f1.items[0].id).unwrap();
        app.refresh_state.begin(RefreshScope::All, 2, "");
        let _ = app.update(Message::FeedEventReceived(
            FeedEvent::FeedRefreshCompleted {
                source_id: sid1.clone(),
                url: f1.url.clone(),
                title: f1.title.clone(),
                new_count: 0,
                total_count: 2,
                not_modified: true,
            },
        ));

        assert_eq!(app.refresh_state.current, 1);
        assert_eq!(app.total_unread, 2);
        assert_eq!(app.source_rows[0].unread_count, 2);
        let news_idx = app.category_row_index["News"];
        assert_eq!(app.source_rows[news_idx].unread_count, 2);
        let f1_idx = app.source_row_index[&sid1];
        assert_eq!(app.source_rows[f1_idx].unread_count, 1);
        let f2_idx = app.source_row_index[&sid2];
        assert_eq!(app.source_rows[f2_idx].unread_count, 1);
    }

    #[test]
    fn visible_article_indices_filtering_selection_and_keyboard_navigation() {
        use jiff::SignedDuration;
        use na_core::feed_serializer::serialize_catalog;

        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::in_root(dir.path());
        paths.ensure_user_dirs().unwrap();
        let now = Timestamp::now();

        let mut f1 = FeedSource::new("https://a.example/feed.xml", "TechDaily");
        let sid1 = f1.id();
        let mut read_item = FeedItem::from_raw(
            &sid1,
            "Caffè Rust",
            "https://a.example/1",
            "Read",
            now - SignedDuration::from_mins(1),
            "",
            "1",
        );
        read_item.read = true;
        let unread_item = FeedItem::from_raw(
            &sid1,
            "Kernel Caffè",
            "https://a.example/2",
            "Unread",
            now - SignedDuration::from_mins(2),
            "",
            "2",
        );
        let other_item = FeedItem::from_raw(
            &sid1,
            "Wayland Guide",
            "https://a.example/3",
            "Other",
            now - SignedDuration::from_mins(3),
            "",
            "3",
        );
        f1.items = vec![read_item, unread_item.clone(), other_item];

        std::fs::write(&paths.feeds_file, serialize_catalog([&f1]).unwrap()).unwrap();
        let mut app = app_in(&dir, false);
        assert_eq!(app.all_articles.len(), 3);
        assert_eq!(app.visible_article_indices, vec![0, 1, 2]);

        // Unicode case-insensitive search narrows visible indices without cloning ArticleRowData
        let _ = app.update(Message::SearchChanged("CAFFÈ".to_string()));
        assert_eq!(app.visible_article_indices, vec![0, 1]);

        // ToggleUnreadOnly keeps only unread matching article (index 1 in all_articles)
        let _ = app.update(Message::ToggleUnreadOnly);
        assert_eq!(app.visible_article_indices, vec![1]);

        // Selecting visible row 0 selects all_articles[1]
        let _ = app.update(Message::SelectArticle(0));
        assert_eq!(
            app.selected_article_id.as_deref(),
            Some(unread_item.id.as_str())
        );
        assert_eq!(app.selected_article_row(), Some(0));
    }
}
