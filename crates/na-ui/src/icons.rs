//! Monochrome `#FF6600` tinted icon cache (`AccentIcon.qml` parity), crisp inline
//! vector UI glyphs (zero font-fallback tofu), and window icon builder.
//!
//! All `iced::widget::image::Handle`s are rasterized once and cached so `view()`
//! never allocates or duplicates image IDs in `iced_tiny_skia`.

use std::collections::HashMap;
use std::path::Path;

use iced::widget::image as iced_image;
use iced::window;
use tiny_skia::{Pixmap, Transform};

pub const APP_ICON_SVG: &[u8] = include_bytes!("../../../assets/icons/news-aggregator.svg");

const ACCENT_RGB: (u8, u8, u8) = (255, 102, 0);
const SECONDARY_RGB: (u8, u8, u8) = (135, 135, 135);
const MUTED_RGB: (u8, u8, u8) = (90, 90, 90);

const SEARCH_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><line x1="16.5" y1="16.5" x2="21" y2="21"/></svg>"##;
const REFRESH_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-2.64-6.36"/><polyline points="21 3 21 9 15 9"/></svg>"##;
const SETTINGS_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51h.01a1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>"##;
const DIAMOND_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linejoin="round"><polygon points="12 3 21 12 12 21 3 12"/></svg>"##;
const EMPTY_ARTICLE_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><line x1="7" y1="8.5" x2="17" y2="8.5"/><line x1="7" y1="12" x2="17" y2="12"/><line x1="7" y1="15.5" x2="13.5" y2="15.5"/></svg>"##;

pub fn build_window_icon() -> Option<window::Icon> {
    let pm = rasterize_svg(APP_ICON_SVG, 64, 64)?;
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for px in pm.pixels() {
        let c = px.demultiply();
        rgba.push(c.red());
        rgba.push(c.green());
        rgba.push(c.blue());
        rgba.push(c.alpha());
    }
    window::icon::from_rgba(rgba, 64, 64).ok()
}

pub struct AccentIconCache {
    app_header: Option<iced_image::Handle>,
    app_row_selected: Option<iced_image::Handle>,
    app_row_dim: Option<iced_image::Handle>,
    search: Option<iced_image::Handle>,
    refresh: Option<iced_image::Handle>,
    settings: Option<iced_image::Handle>,
    diamond_selected: Option<iced_image::Handle>,
    diamond_muted: Option<iced_image::Handle>,
    empty_article: Option<iced_image::Handle>,
    favicons: HashMap<(String, bool), Option<iced_image::Handle>>,
}

impl AccentIconCache {
    pub fn new() -> Self {
        Self {
            app_header: tint_svg(APP_ICON_SVG, 44, ACCENT_RGB, 1.0),
            app_row_selected: tint_svg(APP_ICON_SVG, 32, ACCENT_RGB, 1.0),
            app_row_dim: tint_svg(APP_ICON_SVG, 32, ACCENT_RGB, 0.72),
            search: tint_svg(SEARCH_SVG, 28, SECONDARY_RGB, 1.0),
            refresh: tint_svg(REFRESH_SVG, 32, SECONDARY_RGB, 1.0),
            settings: tint_svg(SETTINGS_SVG, 32, ACCENT_RGB, 1.0),
            diamond_selected: tint_svg(DIAMOND_SVG, 24, ACCENT_RGB, 1.0),
            diamond_muted: tint_svg(DIAMOND_SVG, 24, SECONDARY_RGB, 1.0),
            empty_article: tint_svg(EMPTY_ARTICLE_SVG, 56, MUTED_RGB, 1.0),
            favicons: HashMap::new(),
        }
    }

    pub fn app_header(&self) -> Option<iced_image::Handle> {
        self.app_header.clone()
    }

    pub fn app_row(&self, selected: bool) -> Option<iced_image::Handle> {
        if selected {
            self.app_row_selected.clone()
        } else {
            self.app_row_dim.clone()
        }
    }

    pub fn search(&self) -> Option<iced_image::Handle> {
        self.search.clone()
    }

    pub fn refresh(&self) -> Option<iced_image::Handle> {
        self.refresh.clone()
    }

    pub fn settings(&self) -> Option<iced_image::Handle> {
        self.settings.clone()
    }

    pub fn diamond(&self, selected: bool) -> Option<iced_image::Handle> {
        if selected {
            self.diamond_selected.clone()
        } else {
            self.diamond_muted.clone()
        }
    }

    pub fn empty_article(&self) -> Option<iced_image::Handle> {
        self.empty_article.clone()
    }

    pub fn ensure_favicon(&mut self, path: &str) {
        for selected in [false, true] {
            let key = (path.to_string(), selected);
            self.favicons.entry(key).or_insert_with(|| {
                let opacity = if selected { 1.0 } else { 0.72 };
                tint_file_icon(Path::new(path), 32, opacity)
            });
        }
    }

    pub fn favicon(&self, path: &str, selected: bool) -> Option<iced_image::Handle> {
        self.favicons
            .get(&(path.to_string(), selected))
            .and_then(Clone::clone)
    }
}

fn rasterize_svg(svg_bytes: &[u8], width: u32, height: u32) -> Option<Pixmap> {
    let opts = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg_bytes, &opts).ok()?;
    let mut pm = Pixmap::new(width, height)?;
    let size = tree.size();
    let sx = width as f32 / size.width().max(1.0);
    let sy = height as f32 / size.height().max(1.0);
    let scale = sx.min(sy);
    let tx = (width as f32 - size.width() * scale) * 0.5;
    let ty = (height as f32 - size.height() * scale) * 0.5;
    let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
    resvg::render(&tree, transform, &mut pm.as_mut());
    Some(pm)
}

fn tint_svg(
    svg_bytes: &[u8],
    size: u32,
    rgb: (u8, u8, u8),
    opacity: f32,
) -> Option<iced_image::Handle> {
    let pm = rasterize_svg(svg_bytes, size, size)?;
    let mut rgba = Vec::with_capacity((size as usize) * (size as usize) * 4);
    for px in pm.pixels() {
        let a = ((px.alpha() as f32) * opacity).round().clamp(0.0, 255.0) as u8;
        rgba.push(rgb.0);
        rgba.push(rgb.1);
        rgba.push(rgb.2);
        rgba.push(a);
    }
    Some(iced_image::Handle::from_rgba(size, size, rgba))
}

fn tint_file_icon(path: &Path, size: u32, opacity: f32) -> Option<iced_image::Handle> {
    let bytes = std::fs::read(path).ok()?;
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
    {
        return tint_svg(&bytes, size, ACCENT_RGB, opacity);
    }

    let img = image::load_from_memory(&bytes).ok()?;
    let resized = img.resize(size, size, image::imageops::FilterType::Lanczos3);
    let rgba_img = resized.into_rgba8();
    let (w, h) = rgba_img.dimensions();
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgba_img.pixels() {
        // Luminance-preserving monochrome colorization matching Qt Quick MultiEffect
        // (`colorization: 1.0; colorizationColor: #ff6600`).
        let luma =
            (0.299 * (px[0] as f32) + 0.587 * (px[1] as f32) + 0.114 * (px[2] as f32)) / 255.0;
        let a = ((px[3] as f32) * opacity).round().clamp(0.0, 255.0) as u8;
        out.push(((ACCENT_RGB.0 as f32) * luma).round().clamp(0.0, 255.0) as u8);
        out.push(((ACCENT_RGB.1 as f32) * luma).round().clamp(0.0, 255.0) as u8);
        out.push(((ACCENT_RGB.2 as f32) * luma).round().clamp(0.0, 255.0) as u8);
        out.push(a);
    }
    Some(iced_image::Handle::from_rgba(w, h, out))
}
