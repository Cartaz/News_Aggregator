//! Dark Neumorphism widgets shared by the application views.

use std::cell::RefCell;

use iced::advanced::graphics::damage;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::operation::{Focusable, TextInput};
use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::alignment::{Horizontal, Vertical};
use iced::keyboard::{self, Key, key::Named};
use iced::widget::{
    self, Space, button, column, container, mouse_area, opaque, row, text, text_input,
};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Font, Length, Point, Rectangle, Shadow,
    Size, Vector, font, mouse,
};
use iced_tiny_skia::Layer;
use na_core::constants::UIConstraints;
use suite_ui::{
    NeuKind, NeuSurface, ThemeTokens, neu_inset, neu_raised_soft, neu_raised_strong, styles,
};

pub const TEXT_MUTED: Color = Color::from_rgb(90.0 / 255.0, 90.0 / 255.0, 90.0 / 255.0);
pub const LINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.04);
pub const ACCENT_BORDER: Color = Color::from_rgba(1.0, 0.4, 0.0, 0.24);
pub const ACCENT_LINE: Color = Color::from_rgba(1.0, 0.4, 0.0, 0.16);
/// Translucent dark scrim behind centered modal dialogs. Rendered by `ModalHost`
/// as 4 hollow edge quads around the opaque modal panel interior so `tiny-skia`
/// skips ~358k occluded pixels per frame at 1080p.
pub const MODAL_BACKDROP: Color = Color::from_rgba(0.0, 0.0, 0.0, 0.56);

pub fn font_semibold() -> Font {
    Font {
        // Noto Sans often has no semibold file: iced would fall back to bold.
        weight: font::Weight::Medium,
        ..Font::with_name(ThemeTokens::FONT_NAME)
    }
}

pub fn font_bold() -> Font {
    Font {
        weight: font::Weight::Bold,
        ..Font::with_name(ThemeTokens::FONT_NAME)
    }
}

pub fn font_regular() -> Font {
    Font::with_name(ThemeTokens::FONT_NAME)
}

pub fn font_mono() -> Font {
    Font::MONOSPACE
}

pub fn scaled_px(base: f32, font_scale: f32) -> f32 {
    (base * font_scale).round().max(8.0)
}

/// Size of a box holding text: the design leaves room for the automatic scaling of
/// wide windows, and grows beyond that only with the size chosen by the user.
pub fn fit_text(base: f32, font_scale: f32) -> f32 {
    (base * (font_scale / UIConstraints::MAX_VIEWPORT_TEXT_SCALE).max(1.0)).round()
}

/// Neumorphic button.
#[allow(clippy::too_many_arguments)]
pub fn neu_btn<'a, Message: Clone + 'a>(
    label: impl Into<String>,
    width: Length,
    height: f32,
    radius: f32,
    text_size: f32,
    accent: bool,
    enabled: bool,
    on_press: Option<Message>,
) -> Element<'a, Message> {
    let text_el = text(label.into())
        .size(text_size)
        .font(font_semibold())
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center);

    let mut btn = button(
        container(text_el)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding([0, 2])
    .style(move |_theme, status| {
        let mut tc = if accent {
            ThemeTokens::ACCENT
        } else if matches!(status, button::Status::Hovered) {
            ThemeTokens::TEXT
        } else {
            ThemeTokens::MUTED
        };
        if !enabled || matches!(status, button::Status::Disabled) {
            tc.a *= 0.42;
        }
        button::Style {
            background: None,
            text_color: tc,
            border: Border {
                color: if accent {
                    ACCENT_BORDER
                } else {
                    Color::TRANSPARENT
                },
                width: if accent { 1.0 } else { 0.0 },
                radius: radius.into(),
            },
            shadow: Shadow::default(),
            snap: false,
        }
    });

    if enabled && let Some(msg) = on_press {
        btn = btn.on_press(msg);
    }

    NeuSurface::new(btn, NeuKind::RaisedSoft)
        .width(width)
        .height(Length::Fixed(height))
        .radius(radius)
        .opacity(if enabled { 1.0 } else { 0.42 })
        .into()
}

/// Neumorphic icon button with a crisp cached vector glyph.
pub fn neu_icon_btn<'a, Message: Clone + 'a>(
    icon: Element<'a, Message>,
    width: Length,
    height: f32,
    radius: f32,
    accent: bool,
    enabled: bool,
    on_press: Option<Message>,
) -> Element<'a, Message> {
    let mut btn = button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(0)
    .style(move |_theme, _status| button::Style {
        background: None,
        text_color: ThemeTokens::TEXT,
        border: Border {
            color: if accent {
                ACCENT_BORDER
            } else {
                Color::TRANSPARENT
            },
            width: if accent { 1.0 } else { 0.0 },
            radius: radius.into(),
        },
        shadow: Shadow::default(),
        snap: false,
    });

    if enabled && let Some(msg) = on_press {
        btn = btn.on_press(msg);
    }

    NeuSurface::new(btn, NeuKind::RaisedSoft)
        .width(width)
        .height(Length::Fixed(height))
        .radius(radius)
        .opacity(if enabled { 1.0 } else { 0.42 })
        .into()
}

/// Neumorphic sliding pill toggle (`46×26`).
pub fn neu_toggle<'a, Message: Clone + 'a>(
    checked: bool,
    on_toggle: Message,
) -> Element<'a, Message> {
    let dot_color = if checked {
        ThemeTokens::ACCENT
    } else {
        TEXT_MUTED
    };

    let dot = container(Space::new().width(9.0).height(9.0)).style(move |_| container::Style {
        background: Some(Background::Color(dot_color)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 5.0.into(),
        },
        ..Default::default()
    });

    let thumb = neu_raised_soft(
        container(dot)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
    )
    .width(Length::Fixed(18.0))
    .height(Length::Fixed(18.0))
    .radius(9.0);

    let track_content: Element<'a, Message> = if checked {
        row![Space::new().width(Length::Fixed(24.0)), thumb]
            .align_y(Alignment::Center)
            .into()
    } else {
        row![Space::new().width(Length::Fixed(4.0)), thumb]
            .align_y(Alignment::Center)
            .into()
    };

    let track = neu_inset(
        container(track_content)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Vertical::Center)
            .style(move |_| container::Style {
                border: Border {
                    color: if checked {
                        ACCENT_BORDER
                    } else {
                        Color::TRANSPARENT
                    },
                    width: if checked { 1.0 } else { 0.0 },
                    radius: 13.0.into(),
                },
                ..Default::default()
            }),
    )
    .width(Length::Fixed(46.0))
    .height(Length::Fixed(26.0))
    .radius(13.0);

    mouse_area(track)
        .on_press(on_toggle)
        .interaction(iced::mouse::Interaction::Pointer)
        .into()
}

/// Neumorphic text field (`height: 42`).
pub fn neu_text_field<'a, Message: Clone + 'a>(
    placeholder: &str,
    value: &str,
    font_scale: f32,
    on_input: impl Fn(String) -> Message + 'a,
    on_submit: Option<Message>,
    id: Option<widget::Id>,
) -> Element<'a, Message> {
    let mut input = text_input(placeholder, value)
        .on_input(on_input)
        .size(scaled_px(13.0, font_scale))
        .font(font_regular())
        .padding([0, 14])
        .width(Length::Fill)
        .style(styles::neu_text_input);

    if let Some(msg) = on_submit {
        input = input.on_submit(msg);
    }
    if let Some(tid) = id {
        input = input.id(tid);
    }

    neu_inset(
        container(input)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Vertical::Center),
    )
    .width(Length::Fill)
    .height(Length::Fixed(42.0))
    .radius(ThemeTokens::CONTROL_RADIUS)
    .into()
}

/// Lightweight vector-bevel panel matching `NeuSurface`'s exact `Tree` shape
/// (`tag = content.tag()`, `children = [Tree::new(&content)]`) so toggling between
/// `NeuSurface` and `FlatPanel` preserves all child widget state (scroll offsets,
/// focused inputs, and `cosmic-text` paragraph caches).
struct FlatPanel<'a, Message> {
    content: Element<'a, Message>,
    width: Length,
    height: Length,
    padding: iced::Padding,
    radius: f32,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for FlatPanel<'_, Message> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::padded(limits, self.width, self.height, self.padding, |inner| {
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, inner)
        })
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                child_layout,
                renderer,
                operation,
            );
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        layout
            .children()
            .next()
            .map(|child_layout| {
                self.content.as_widget().mouse_interaction(
                    &tree.children[0],
                    child_layout,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        renderer.fill_quad(
            renderer::Quad {
                bounds: layout.bounds(),
                border: Border {
                    color: ThemeTokens::DIVIDER,
                    width: 1.0,
                    radius: self.radius.into(),
                },
                shadow: Shadow::default(),
                snap: false,
            },
            Background::Color(ThemeTokens::SURFACE),
        );

        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                child_layout,
                cursor,
                viewport,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let child_layout = layout.children().next()?;
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            child_layout,
            renderer,
            viewport,
            translation,
        )
    }
}

/// Panel surface that renders full Gaussian SDF shadows at rest, and a zero-allocation
/// vector bevel (`FlatPanel`) during active sidebar dragging, live window resizing, or
/// behind a translucent modal scrim so intermediate frames never thrash `SHADOW_CACHE`
/// or pay for 5 dimmed full-height shadow blits — while preserving 100% of child `Tree`
/// state across toggles.
pub fn live_panel<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    strong: bool,
    live_resizing: bool,
    width: Length,
    height: Length,
    padding: impl Into<iced::Padding>,
    radius: f32,
) -> Element<'a, Message> {
    if live_resizing {
        Element::new(FlatPanel {
            content: content.into(),
            width,
            height,
            padding: padding.into(),
            radius,
        })
    } else if strong {
        neu_raised_strong(content)
            .width(width)
            .height(height)
            .padding(padding)
            .radius(radius)
            .into()
    } else {
        neu_raised_soft(content)
            .width(width)
            .height(height)
            .padding(padding)
            .radius(radius)
            .into()
    }
}

/// Horizontal 1px subtle divider matching `Theme.line`.
pub fn divider_line<'a, Message: 'a>(visible: bool) -> Element<'a, Message> {
    let color = if visible { LINE } else { Color::TRANSPARENT };
    container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(move |_| container::Style {
            background: Some(Background::Color(color)),
            ..Default::default()
        })
        .into()
}

/// Centered dark neumorphic modal dialog.
///
/// The translucent `MODAL_BACKDROP` scrim around the dialog is painted by
/// `ModalHost` as 4 hollow edge quads around the opaque panel core so clicks
/// inside the dialog never trigger fullscreen scrim alpha-blending.
pub fn modal_surface<'a, Message: Clone + 'a>(
    eyebrow: &str,
    title: &str,
    font_scale: f32,
    window_w: f32,
    window_h: f32,
    close_msg: Message,
    body: Element<'a, Message>,
) -> Element<'a, Message> {
    let panel_w = (window_w - 80.0).clamp(320.0, 620.0);
    let panel_h = (window_h - 80.0).clamp(300.0, 650.0);

    let header = row![
        column![
            text(eyebrow.to_uppercase())
                .size(scaled_px(10.0, font_scale))
                .font(font_bold())
                .color(TEXT_MUTED),
            text(title.to_string())
                .size(scaled_px(21.0, font_scale))
                .font(font_semibold())
                .color(ThemeTokens::TEXT),
        ]
        .spacing(2)
        .width(Length::Fill),
        neu_btn(
            "×",
            Length::Fixed(38.0),
            38.0,
            ThemeTokens::CONTROL_RADIUS,
            scaled_px(15.0, font_scale),
            false,
            true,
            Some(close_msg.clone()),
        ),
    ]
    .align_y(Alignment::Center);

    let inner = column![header, body]
        .spacing(18)
        .width(Length::Fill)
        .height(Length::Fill);

    let panel = neu_raised_strong(inner)
        .width(Length::Fixed(panel_w))
        .height(Length::Fixed(panel_h))
        .padding(28)
        .radius(ThemeTokens::PANEL_RADIUS);

    mouse_area(
        container(opaque(panel))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
    )
    .on_press(close_msg)
    .into()
}

/// Bottom-right toast notification.
pub fn toast_overlay<'a, Message: 'a>(
    title: &str,
    message: &str,
    is_error: bool,
    font_scale: f32,
) -> Element<'a, Message> {
    let bar_color = if is_error {
        TEXT_MUTED
    } else {
        ThemeTokens::ACCENT
    };
    let bar = container(Space::new().width(4.0).height(58.0)).style(move |_| container::Style {
        background: Some(Background::Color(bar_color)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 2.0.into(),
        },
        ..Default::default()
    });

    let texts = column![
        text(elide_right(
            title,
            fit_text(280.0, font_scale),
            7.2 * font_scale
        ))
        .size(scaled_px(13.0, font_scale))
        .font(font_bold())
        .color(ThemeTokens::TEXT),
        text(elide_right(
            message,
            fit_text(520.0, font_scale),
            6.2 * font_scale
        ))
        .size(scaled_px(11.0, font_scale))
        .font(font_regular())
        .color(ThemeTokens::MUTED),
    ]
    .spacing(4)
    .width(Length::Fill);

    let card = NeuSurface::new(
        row![bar, texts]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .height(Length::Fill),
        NeuKind::RaisedSoft,
    )
    .width(Length::Fixed(fit_text(330.0, font_scale)))
    .height(Length::Fixed(fit_text(86.0, font_scale)))
    .padding([12, 14])
    .radius(ThemeTokens::CONTROL_RADIUS)
    .focused(!is_error);

    container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Right)
        .align_y(Vertical::Bottom)
        .padding(iced::Padding {
            top: 0.0,
            right: 24.0,
            bottom: 24.0,
            left: 0.0,
        })
        .into()
}

/// Approximate right-elision (`…`).
pub fn elide_right(s: &str, max_width_px: f32, avg_char_px: f32) -> String {
    let avg = avg_char_px.max(4.0);
    let max_width = max_width_px.max(avg * 4.0);
    let width_of = |c: char| avg * char_width_ratio(c);
    if s.chars().map(width_of).sum::<f32>() <= max_width {
        return s.to_string();
    }
    let mut used = width_of('…');
    let mut out: String = s
        .chars()
        .take_while(|&c| {
            used += width_of(c);
            used <= max_width
        })
        .collect();
    out.push('…');
    out
}

/// Width of a glyph relative to the average one, deliberately a little generous
/// so that text never spills out of its row.
fn char_width_ratio(c: char) -> f32 {
    match c {
        ' ' | '\'' | '’' | '.' | ',' | ':' | ';' | '!' | '|' | 'i' | 'j' | 'l' | 'I' | 'f'
        | 't' | 'r' | '(' | ')' | '[' | ']' | '-' | '/' => 0.6,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | '—' | '…' => 1.4,
        c if c.is_uppercase() => 1.15,
        // CJK, kana, hangul, fullwidth forms and emoji are about two columns wide.
        '\u{1100}'..='\u{11FF}'
        | '\u{2E80}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FFEF}'
        | '\u{1F000}'..='\u{3FFFF}' => 1.8,
        _ => 0.95,
    }
}

/// Root layer container for `[shell, modal, toast]`.
///
/// - Preserves `shell`'s widget `Tree` state (scroll offsets, inputs) across modal open/close.
/// - Paints the translucent `MODAL_BACKDROP` scrim as 4 hollow edge quads around the opaque
///   modal panel interior so `tiny-skia` skips occluded pixels and zero scrim pixels are
///   touched on interactions inside the dialog.
/// - Keeps a tight bottom-right toast layer slot so non-toast frames never run `clip_mask.clear()`
///   for an empty fullscreen layer and toast show/hide only damages the corner card.
/// - Coalesces fragmented multi-rect damage into 1 origin-anchored bounding rect using a single
///   layer snapshot (replacing `suite_ui::window_root`), while preserving focused `text_input`
///   shortcut capture.
pub struct ModalHost<'a, Message> {
    children: [Element<'a, Message>; 3],
    has_modal: bool,
    has_toast: bool,
    toast_size: Size,
}

pub fn modal_host<'a, Message: 'a>(
    shell: impl Into<Element<'a, Message>>,
    modal: Option<Element<'a, Message>>,
    toast: Option<Element<'a, Message>>,
    font_scale: f32,
) -> ModalHost<'a, Message> {
    let has_modal = modal.is_some();
    let has_toast = toast.is_some();
    // Match `toast_overlay` dimensions + shadow/padding margin in bottom-right corner.
    let toast_size = Size::new(
        fit_text(330.0, font_scale) + 56.0,
        fit_text(86.0, font_scale) + 56.0,
    );
    ModalHost {
        children: [
            shell.into(),
            modal.unwrap_or_else(|| Space::new().into()),
            toast.unwrap_or_else(|| Space::new().into()),
        ],
        has_modal,
        has_toast,
        toast_size,
    }
}

#[derive(Default)]
struct ModalHostState(RefCell<CoalesceFrame>);

#[derive(Default)]
struct CoalesceFrame {
    layers: Vec<Layer>,
    epoch: u32,
    marker_extent: (f32, f32),
    prev_has_modal: bool,
}

/// Centered modal panel outer bounds matching `modal_surface`.
fn modal_panel_bounds(window: Rectangle) -> Rectangle {
    let pw = (window.width - 80.0).clamp(320.0, 620.0);
    let ph = (window.height - 80.0).clamp(300.0, 650.0);
    Rectangle::new(
        Point::new(
            window.x + ((window.width - pw) * 0.5).floor(),
            window.y + ((window.height - ph) * 0.5).floor(),
        ),
        Size::new(pw, ph),
    )
}

impl CoalesceFrame {
    fn update(&mut self, layers: &[Layer], window: Rectangle, has_modal: bool) -> bool {
        let was_modal = self.prev_has_modal;
        self.prev_has_modal = has_modal;

        if has_modal && !was_modal {
            // Opening a modal: emit a full-viewport origin-anchored marker (`center = (0, 0)`)
            // and bump `epoch` so:
            // - Double-buffered close->reopen collapses N fragmented rects into 1 pass.
            // - The next frame (`T + 1`, updating the 2nd swapchain buffer) AND subsequent
            //   `CloseModal` frames (`Tiny` vs `Full(epoch)`) automatically fold all shell
            //   shadow/scrim diffs into 1 single fullscreen pass.
            self.marker_extent = (window.width, window.height);
            self.layers.clear();
            self.layers.extend_from_slice(layers);
            return true;
        }

        if !has_modal && was_modal {
            // Closing a modal: return to resting `Tiny` marker. Because both `T - 1` and
            // `T - 2` (or `T - 1` alone for 1-frame modals) held `Full(epoch)` with center
            // `(0, 0)`, `damage::diff` emits that `Full(epoch)` rect on `T` and `T + 1`
            // (merging all restored shell shadow diffs into 1 pass), while `T + 2` onward
            // sees `Tiny == Tiny` with zero marker spill.
            self.marker_extent = (0.0, 0.0);
            self.layers.clear();
            self.layers.extend_from_slice(layers);
            return false;
        }

        let should_coalesce = if self.layers.is_empty() {
            false
        } else {
            let areas = damage::diff(&self.layers, layers, |l| vec![l.bounds], Layer::damage);
            let grouped = damage::group(areas, window);
            let k = grouped.len();
            if k <= 1 {
                false
            } else if has_modal {
                // While a modal remains open, keep `marker_extent = (window.width, window.height)`
                // invariant so `CloseModal` always diffs against `Full(epoch)`. Only bump
                // `epoch` when an in-modal update fragments into >= 4 rects.
                if k >= 4 {
                    self.marker_extent = (window.width, window.height);
                    true
                } else {
                    false
                }
            } else {
                let mut max_r = 0.0f32;
                let mut max_b = 0.0f32;
                let mut sum_area = 0.0f32;
                for r in &grouped {
                    max_r = max_r.max(r.x + r.width);
                    max_b = max_b.max(r.y + r.height);
                    sum_area += r.area();
                }
                let win_area = window.area().max(1.0);
                let area_frac = sum_area / win_area;
                // Collapse only heavily fragmented or near-full-screen damage
                // (drag, filter, scroll) so localized updates (select-article,
                // mark-selected-read) never spill full redraws onto the next buffer.
                if k > 14 || (k >= 3 && area_frac > 0.80) {
                    self.marker_extent = (max_r.min(window.width), max_b.min(window.height));
                    true
                } else {
                    false
                }
            }
        };

        self.layers.clear();
        self.layers.extend_from_slice(layers);
        should_coalesce
    }

    fn marker(&self, window: Rectangle) -> Rectangle {
        let (rx, by) = self.marker_extent;
        if rx <= 0.0 || by <= 0.0 {
            return Rectangle::new(Point::new(-2.0, -2.0), Size::new(1.0, 1.0));
        }
        let nudge = 1.0 + (self.epoch % 4) as f32;
        let half_w = (rx + nudge).min(window.width + nudge);
        let half_h = (by + nudge).min(window.height + nudge);
        Rectangle::new(
            Point::new(-half_w, -half_h),
            Size::new(2.0 * half_w, 2.0 * half_h),
        )
    }
}

/// Operation matching `suite_ui::WindowRoot` so a focused text input keeps
/// keys it does not consume from firing global app shortcuts.
#[derive(Default)]
struct Typing {
    in_text_input: bool,
    found: bool,
}

impl Operation for Typing {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn text_input(&mut self, _: Option<&widget::Id>, _: Rectangle, _: &mut dyn TextInput) {
        self.in_text_input = true;
    }

    fn focusable(&mut self, _: Option<&widget::Id>, _: Rectangle, state: &mut dyn Focusable) {
        self.found |= std::mem::take(&mut self.in_text_input) && state.is_focused();
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for ModalHost<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ModalHostState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ModalHostState::default())
    }

    fn children(&self) -> Vec<Tree> {
        self.children.iter().map(Tree::new).collect()
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.children);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.max();
        let full = layout::Limits::new(Size::ZERO, size);
        let shell_node = self.children[0]
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, &full);
        let modal_node = if self.has_modal {
            self.children[1]
                .as_widget_mut()
                .layout(&mut tree.children[1], renderer, &full)
        } else {
            layout::Node::new(Size::ZERO)
        };
        let toast_node = if self.has_toast {
            self.children[2]
                .as_widget_mut()
                .layout(&mut tree.children[2], renderer, &full)
        } else {
            layout::Node::new(Size::ZERO)
        };
        layout::Node::with_children(size, vec![shell_node, modal_node, toast_node])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let active = if self.has_modal { 1 } else { 0 };
        if let Some(child_layout) = layout.children().nth(active) {
            self.children[active].as_widget_mut().operate(
                &mut tree.children[active],
                child_layout,
                renderer,
                operation,
            );
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let active = if self.has_modal { 1 } else { 0 };
        if let Some(child_layout) = layout.children().nth(active) {
            self.children[active].as_widget_mut().update(
                &mut tree.children[active],
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }

        if let Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) = event
            && !matches!(
                key,
                Key::Named(Named::Tab | Named::ArrowUp | Named::ArrowDown)
            )
            && !shell.is_event_captured()
        {
            let mut typing = Typing::default();
            self.operate(tree, layout, renderer, &mut typing);
            if typing.found {
                shell.capture_event();
            }
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let active = if self.has_modal { 1 } else { 0 };
        layout
            .children()
            .nth(active)
            .map(|child_layout| {
                self.children[active].as_widget().mouse_interaction(
                    &tree.children[active],
                    child_layout,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let mut layouts = layout.children();
        let shell_layout = layouts.next();
        let modal_layout = layouts.next();
        let toast_layout = layouts.next();

        if let Some(sl) = shell_layout {
            self.children[0].as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                sl,
                cursor,
                viewport,
            );
        }

        if self.has_modal {
            let pb = modal_panel_bounds(*viewport);
            let inset = ThemeTokens::PANEL_RADIUS + 2.0;
            let ix = (pb.x + inset).ceil();
            let iy = (pb.y + inset).ceil();
            let ir = (pb.x + pb.width - inset).floor();
            let ib = (pb.y + pb.height - inset).floor();
            let scrim = Background::Color(MODAL_BACKDROP);
            let fill_strip = |r: &mut iced::Renderer, bounds: Rectangle| {
                if bounds.width > 0.0 && bounds.height > 0.0 {
                    r.fill_quad(
                        renderer::Quad {
                            bounds,
                            border: Border::default(),
                            shadow: Shadow::default(),
                            snap: false,
                        },
                        scrim,
                    );
                }
            };

            renderer.with_layer(*viewport, |renderer| {
                // 4 hollow scrim strips around the opaque modal panel interior so
                // tiny-skia skips ~358k occluded pixels on open and 0 scrim pixels
                // on clicks/typing inside the dialog.
                fill_strip(
                    renderer,
                    Rectangle::new(
                        Point::new(viewport.x, viewport.y),
                        Size::new(viewport.width, iy - viewport.y),
                    ),
                );
                fill_strip(
                    renderer,
                    Rectangle::new(
                        Point::new(viewport.x, ib),
                        Size::new(viewport.width, viewport.y + viewport.height - ib),
                    ),
                );
                fill_strip(
                    renderer,
                    Rectangle::new(
                        Point::new(viewport.x, iy),
                        Size::new(ix - viewport.x, ib - iy),
                    ),
                );
                fill_strip(
                    renderer,
                    Rectangle::new(
                        Point::new(ir, iy),
                        Size::new(viewport.x + viewport.width - ir, ib - iy),
                    ),
                );
                if let Some(ml) = modal_layout {
                    self.children[1].as_widget().draw(
                        &tree.children[1],
                        renderer,
                        theme,
                        style,
                        ml,
                        cursor,
                        viewport,
                    );
                }
            });
        }

        // Tight bottom-right layer bounds for toast: when hidden, a 1x1 corner
        // box avoids extra `clip_mask.clear()` passes on unrelated window damage;
        // when shown, only the toast corner is invalidated.
        let toast_bounds = if self.has_toast {
            Rectangle::new(
                Point::new(
                    (viewport.x + viewport.width - self.toast_size.width).max(viewport.x),
                    (viewport.y + viewport.height - self.toast_size.height).max(viewport.y),
                ),
                Size::new(
                    self.toast_size.width.min(viewport.width),
                    self.toast_size.height.min(viewport.height),
                ),
            )
        } else {
            Rectangle::new(
                Point::new(
                    (viewport.x + viewport.width - 1.0).max(viewport.x),
                    (viewport.y + viewport.height - 1.0).max(viewport.y),
                ),
                Size::new(1.0, 1.0),
            )
        };
        renderer.with_layer(toast_bounds, |renderer| {
            if self.has_toast
                && let Some(tl) = toast_layout
            {
                self.children[2].as_widget().draw(
                    &tree.children[2],
                    renderer,
                    theme,
                    style,
                    tl,
                    cursor,
                    viewport,
                );
            }
        });

        let mut state = tree
            .state
            .downcast_ref::<ModalHostState>()
            .0
            .borrow_mut();
        if state.update(renderer.layers(), *viewport, self.has_modal) {
            state.epoch = state.epoch.wrapping_add(1);
        }
        renderer.with_layer(state.marker(*viewport), |_| {});
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let active = if self.has_modal { 1 } else { 0 };
        let child_layout = layout.children().nth(active)?;
        self.children[active].as_widget_mut().overlay(
            &mut tree.children[active],
            child_layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: 'a> From<ModalHost<'a, Message>> for Element<'a, Message> {
    fn from(host: ModalHost<'a, Message>) -> Self {
        Self::new(host)
    }
}

#[cfg(test)]
mod tests {
    use super::{CoalesceFrame, elide_right, fit_text};
    use iced::advanced::graphics::damage;
    use iced::{Point, Rectangle, Size};

    #[test]
    fn live_panel_preserves_child_tree_state_across_shadow_toggle() {
        use super::live_panel;
        use iced::advanced::widget::Tree;
        use iced::widget::text_input;
        use iced::Length;

        let initial: iced::Element<'_, ()> = live_panel(
            text_input("placeholder", "hello"),
            true,
            false,
            Length::Fill,
            Length::Fill,
            12,
            14.0,
        );
        let mut tree = Tree::new(&initial);
        assert_eq!(tree.children.len(), 1);
        let inner_tag_before = tree.children[0].tag;

        // Mutate inner state pointer via custom state box in a child check:
        // Replace child's state with a sentinel via a stateful wrapper test.
        let toggled_on: iced::Element<'_, ()> = live_panel(
            text_input("placeholder", "hello"),
            true,
            true,
            Length::Fill,
            Length::Fill,
            12,
            14.0,
        );
        let old_ptr = &tree.children[0] as *const Tree;
        tree.diff(&toggled_on);
        assert_eq!(tree.children.len(), 1);
        assert_eq!(tree.children[0].tag, inner_tag_before);
        assert_eq!(&tree.children[0] as *const Tree, old_ptr);

        let toggled_off: iced::Element<'_, ()> = live_panel(
            text_input("placeholder", "hello"),
            true,
            false,
            Length::Fill,
            Length::Fill,
            12,
            14.0,
        );
        tree.diff(&toggled_off);
        assert_eq!(tree.children.len(), 1);
        assert_eq!(tree.children[0].tag, inner_tag_before);
        assert_eq!(&tree.children[0] as *const Tree, old_ptr);
    }

    #[test]
    fn coalesced_marker_folds_modal_rects_into_one_tight_region() {
        let window = Rectangle::with_size(Size::new(1920.0, 1052.0));
        let mut frame = CoalesceFrame {
            marker_extent: (1270.0, 851.0),
            ..Default::default()
        };
        let before = frame.marker(window);
        frame.epoch += 1;
        let after = frame.marker(window);
        assert_ne!(before, after);
        let modal_rects = (0..10).map(|i| {
            Rectangle::new(
                Point::new(
                    680.0 + (i % 5) as f32 * 110.0,
                    260.0 + (i / 5) as f32 * 120.0,
                ),
                Size::new(80.0, 34.0),
            )
        });
        let grouped = damage::group(modal_rects.chain([before, after]).collect(), window);
        assert_eq!(grouped.len(), 1);
        assert!(grouped[0].width <= 1276.0);
        assert!(grouped[0].height <= 857.0);
    }

    #[test]
    fn boxes_grow_only_with_the_chosen_text_size() {
        assert_eq!(fit_text(72.0, 0.8), 72.0);
        assert_eq!(fit_text(72.0, 1.16), 72.0);
        assert_eq!(fit_text(72.0, 1.74), 108.0);
    }

    #[test]
    fn elision_depends_on_glyph_widths() {
        // Narrow letters fit where an equal count of wide ones does not.
        assert_eq!(
            elide_right("Tutti gli articoli", 130.0, 9.0),
            "Tutti gli articoli"
        );
        assert!(elide_right("WWWWWWWWWWWWWWWWWW", 130.0, 9.0).ends_with('…'));
        let wide = elide_right("日本語のとても長い見出しです", 130.0, 9.0);
        assert!(wide.chars().count() <= 8, "{wide}");
    }
}
