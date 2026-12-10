//! Native Linux desktop integrations:
//! - StatusNotifierItem tray icon via `ksni` (pure Rust `zbus`) with 64x64 ARGB32
//!   dynamic unread badge (`0..99+`, `#FF6600` fill + `#141414` outline)
//! - Freedesktop desktop notifications via `suite-dbus::DesktopNotifier`
//! - Validated `http`/`https` external browser launch

use std::process::{Command, Stdio};
use std::sync::OnceLock;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use ksni::blocking::TrayMethods;
use na_core::constants::AppMeta;
use na_core::view_models::validate_external_url;
use suite_dbus::DesktopNotifier;
use tiny_skia::{Pixmap, PixmapPaint, Transform};
use tokio::sync::mpsc as tokio_mpsc;
use tracing::{debug, warn};

const SYSTEM_BOLD_FONT_PATHS: &[&str] = &[
    "/usr/share/fonts/noto/NotoSans-Bold.ttf",
    "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
];

fn load_badge_font_bytes() -> Option<&'static [u8]> {
    static FONT_BYTES: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    FONT_BYTES
        .get_or_init(|| {
            for path in SYSTEM_BOLD_FONT_PATHS {
                if let Ok(bytes) = std::fs::read(path) {
                    return Some(bytes);
                }
            }
            None
        })
        .as_deref()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    RefreshAll,
    Quit,
}

struct NewsTray {
    svg_bytes: &'static [u8],
    unread_count: usize,
    icon_cache: ksni::Icon,
    tx: tokio_mpsc::UnboundedSender<TrayCommand>,
}

impl ksni::Tray for NewsTray {
    fn id(&self) -> String {
        AppMeta::NAME.to_string()
    }

    fn title(&self) -> String {
        if self.unread_count == 0 {
            AppMeta::DISPLAY_NAME.to_string()
        } else {
            format!(
                "{} — {} non letti",
                AppMeta::DISPLAY_NAME,
                self.unread_count
            )
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.icon_cache.clone()]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.title(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCommand::ShowWindow);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        vec![
            StandardItem {
                label: "Mostra".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ShowWindow);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Aggiorna tutti".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::RefreshAll);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Esci".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct TrayService {
    handle: Option<ksni::blocking::Handle<NewsTray>>,
    last_count: usize,
}

impl TrayService {
    /// Start the StatusNotifierItem tray service. Returns `(service, command_rx)`.
    /// If D-Bus/SNI is unavailable (e.g. headless test), returns an inactive service gracefully.
    pub fn start(svg_bytes: &'static [u8]) -> (Self, tokio_mpsc::UnboundedReceiver<TrayCommand>) {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let initial_icon = render_tray_icon_argb32(svg_bytes, 0);
        let tray = NewsTray {
            svg_bytes,
            unread_count: 0,
            icon_cache: initial_icon,
            tx,
        };
        let handle = match tray.spawn() {
            Ok(h) => {
                debug!("System tray registrato via StatusNotifierItem");
                Some(h)
            }
            Err(err) => {
                warn!("System tray non disponibile: {err}");
                None
            }
        };
        (
            Self {
                handle,
                last_count: 0,
            },
            rx,
        )
    }

    pub fn is_available(&self) -> bool {
        self.handle.is_some()
    }

    /// Update the dynamic unread badge only when the count actually changed.
    pub fn set_unread_count(&mut self, count: usize) {
        if count == self.last_count {
            return;
        }
        self.last_count = count;
        if let Some(handle) = &self.handle {
            handle.update(|tray| {
                tray.unread_count = count;
                tray.icon_cache = render_tray_icon_argb32(tray.svg_bytes, count);
            });
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
        }
    }
}

impl Drop for TrayService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Rasterize `news-aggregator.svg` onto a 64x64 ARGB32 network-byte-order `ksni::Icon`,
/// compositing the dynamic unread counter (`0..99+`) in `#FF6600` with `#141414` outline
/// on the right-hand region.
pub fn render_tray_icon_argb32(svg_bytes: &[u8], unread_count: usize) -> ksni::Icon {
    let mut canvas = Pixmap::new(64, 64).expect("64x64 pixmap allocation");

    if unread_count == 0 {
        if let Some(svg_pm) = rasterize_svg(svg_bytes, 64, 64) {
            canvas.draw_pixmap(
                0,
                0,
                svg_pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
    } else {
        if let Some(svg_pm) = rasterize_svg(svg_bytes, 40, 40) {
            canvas.draw_pixmap(
                0,
                12,
                svg_pm.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                None,
            );
        }
        let label = if unread_count > 99 {
            "99+".to_string()
        } else {
            unread_count.to_string()
        };
        draw_badge_text(&mut canvas, &label);
    }

    // Convert tiny-skia premultiplied RGBA -> unpremultiplied ARGB32 big-endian for ksni.
    let mut argb = Vec::with_capacity(64 * 64 * 4);
    for px in canvas.pixels() {
        let c = px.demultiply();
        argb.push(c.alpha());
        argb.push(c.red());
        argb.push(c.green());
        argb.push(c.blue());
    }

    ksni::Icon {
        width: 64,
        height: 64,
        data: argb,
    }
}

/// Rasterize one of the bundled SVG icons, centered and scaled to fit.
pub fn rasterize_svg(svg_bytes: &[u8], width: u32, height: u32) -> Option<Pixmap> {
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

fn draw_badge_text(canvas: &mut Pixmap, text: &str) {
    let Some(font_bytes) = load_badge_font_bytes() else {
        return;
    };
    let Ok(font) = FontRef::try_from_slice(font_bytes) else {
        return;
    };

    // Dedicated right-hand rectangle for the counter
    let rect_x = 31.0f32;
    let rect_y = 4.0f32;
    let rect_w = 33.0f32;
    let rect_h = 56.0f32;

    let mut px_size = 36.0f32;
    let mut text_width = measure_text_width(&font, text, px_size);
    while text_width > rect_w - 2.0 && px_size > 17.0 {
        px_size -= 2.0;
        text_width = measure_text_width(&font, text, px_size);
    }

    let scaled = font.as_scaled(PxScale::from(px_size));
    let origin_x = rect_x + (rect_w - text_width) * 0.5;
    let baseline_y = rect_y + (rect_h + scaled.ascent() + scaled.descent()) * 0.5;

    // 8-direction dark `#141414` outline around the glyph itself
    const OUTLINE_OFFSETS: &[(f32, f32)] = &[
        (-2.0, 0.0),
        (2.0, 0.0),
        (0.0, -2.0),
        (0.0, 2.0),
        (-1.0, -1.0),
        (1.0, -1.0),
        (-1.0, 1.0),
        (1.0, 1.0),
    ];
    for &(dx, dy) in OUTLINE_OFFSETS {
        blit_text(
            canvas,
            &font,
            text,
            px_size,
            origin_x + dx,
            baseline_y + dy,
            (20, 20, 20),
        );
    }
    // Bright orange `#FF6600` foreground digits
    blit_text(
        canvas,
        &font,
        text,
        px_size,
        origin_x,
        baseline_y,
        (255, 102, 0),
    );
}

fn measure_text_width(font: &FontRef<'_>, text: &str, px_size: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px_size));
    let mut width = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            width += scaled.kern(p, id);
        }
        width += scaled.h_advance(id);
        prev = Some(id);
    }
    width
}

fn blit_text(
    canvas: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    px_size: f32,
    start_x: f32,
    baseline_y: f32,
    rgb: (u8, u8, u8),
) {
    let scaled = font.as_scaled(PxScale::from(px_size));
    let mut cursor_x = start_x;
    let mut prev = None;
    let cw = canvas.width() as i32;
    let ch = canvas.height() as i32;
    let data = canvas.data_mut();

    for c in text.chars() {
        let id = scaled.glyph_id(c);
        if let Some(p) = prev {
            cursor_x += scaled.kern(p, id);
        }
        let glyph = id.with_scale_and_position(
            PxScale::from(px_size),
            ab_glyph::point(cursor_x, baseline_y),
        );
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let alpha = (cov.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                if alpha == 0 {
                    return;
                }
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px < 0 || py < 0 || px >= cw || py >= ch {
                    return;
                }
                let idx = ((py as usize) * (cw as usize) + (px as usize)) * 4;
                // Porter-Duff source-over on premultiplied RGBA buffer
                let sa = alpha as f32 / 255.0;
                let sr = (rgb.0 as f32 / 255.0) * sa;
                let sg = (rgb.1 as f32 / 255.0) * sa;
                let sb = (rgb.2 as f32 / 255.0) * sa;

                let dr = data[idx] as f32 / 255.0;
                let dg = data[idx + 1] as f32 / 255.0;
                let db = data[idx + 2] as f32 / 255.0;
                let da = data[idx + 3] as f32 / 255.0;

                let inv = 1.0 - sa;
                let out_r = (sr + dr * inv).clamp(0.0, 1.0);
                let out_g = (sg + dg * inv).clamp(0.0, 1.0);
                let out_b = (sb + db * inv).clamp(0.0, 1.0);
                let out_a = (sa + da * inv).clamp(0.0, 1.0);

                data[idx] = (out_r * 255.0 + 0.5) as u8;
                data[idx + 1] = (out_g * 255.0 + 0.5) as u8;
                data[idx + 2] = (out_b * 255.0 + 0.5) as u8;
                data[idx + 3] = (out_a * 255.0 + 0.5) as u8;
            });
        }
        cursor_x += scaled.h_advance(id);
        prev = Some(id);
    }
}

/// Create the Freedesktop desktop notifier for new article alerts.
pub fn create_notifier() -> DesktopNotifier {
    DesktopNotifier::new(AppMeta::DISPLAY_NAME, AppMeta::NAME)
}

/// Send a desktop notification for newly arrived articles (`count` from `source_title`).
pub async fn notify_new_items(notifier: &DesktopNotifier, count: usize, source_title: &str) {
    if count == 0 {
        return;
    }
    let label = if count == 1 {
        "nuovo articolo"
    } else {
        "nuovi articoli"
    };
    let body = format!("{count} {label} da {source_title}");
    if let Err(err) = notifier.notify(AppMeta::DISPLAY_NAME, &body, 4500).await {
        debug!("Notifica desktop non consegnata: {err}");
    }
}

/// Environment variables the app set for itself, which programs it opens must not inherit.
static APP_ONLY_ENV: OnceLock<Vec<&'static str>> = OnceLock::new();

/// Remember the environment variables the app set for itself (GPU backend, thread pools).
pub fn set_app_only_env(names: Vec<&'static str>) {
    let _ = APP_ONLY_ENV.set(names);
}

fn browser_launcher(url: &str) -> Command {
    let mut launcher = Command::new("xdg-open");
    launcher.arg(url);
    for name in APP_ONLY_ENV.get().into_iter().flatten() {
        launcher.env_remove(name);
    }
    launcher
}

/// Validate that `raw_url` is `http://` or `https://` and open it in the system browser.
pub fn open_external_url(raw_url: &str) -> Result<(), String> {
    let valid = validate_external_url(raw_url)?;
    let mut child = browser_launcher(&valid)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Impossibile aprire il browser".to_string())?;
    // Reap the launcher so it does not stay behind as a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_programs_do_not_inherit_the_app_only_environment() {
        set_app_only_env(vec!["WGPU_BACKEND", "MALLOC_ARENA_MAX"]);
        let launcher = browser_launcher("https://example.com/");
        let removed: Vec<_> = launcher
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        assert_eq!(removed.len(), 2);
        assert!(removed.iter().any(|n| n == "WGPU_BACKEND"));
        assert!(removed.iter().any(|n| n == "MALLOC_ARENA_MAX"));
    }
}
