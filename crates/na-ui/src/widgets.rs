//! Dark Neumorphism widgets shared by the application views.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::alignment::{Horizontal, Vertical};
use iced::widget::{
    self, Space, button, column, container, mouse_area, opaque, row, text, text_input,
};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Font, Length, Point, Rectangle, Shadow,
    Size, Vector, font, mouse, window,
};
use na_core::constants::UIConstraints;
use suite_ui::{
    NeuKind, NeuSurface, ThemeTokens, neu_inset, neu_raised_soft, neu_raised_strong, styles,
};

pub const TEXT_MUTED: Color = Color::from_rgb(90.0 / 255.0, 90.0 / 255.0, 90.0 / 255.0);
pub const LINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.04);
pub const ACCENT_BORDER: Color = Color::from_rgba(1.0, 0.4, 0.0, 0.24);
pub const ACCENT_LINE: Color = Color::from_rgba(1.0, 0.4, 0.0, 0.16);
/// Translucent dark scrim behind centered modal dialogs. Rendered by `ModalHost`
/// as 4 hollow edge quads around the opaque modal panel interior to skip occluded
/// fragment overdraw behind the dialog.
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
/// vector bevel (`FlatPanel`) during active sidebar dragging or live window resizing, so
/// intermediate frames never thrash `SHADOW_CACHE`, while preserving child `Tree` state
/// across toggles.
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

/// Size of the dialog drawn by `modal_surface` in a window of the given size.
pub fn modal_panel_size(window: Size) -> Size {
    Size::new(
        (window.width - 80.0).clamp(320.0, 620.0),
        (window.height - 80.0).clamp(300.0, 650.0),
    )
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
    let Size {
        width: panel_w,
        height: panel_h,
    } = modal_panel_size(Size::new(window_w, window_h));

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
///   modal panel interior to avoid occluded fragment overdraw behind the dialog.
/// - Sends events only to the top layer (the dialog when one is open), so the hidden
///   shell does no work; operations reach every shown layer.
/// - Draws the toast in its own bottom-right layer.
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

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for ModalHost<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn state(&self) -> tree::State {
        tree::State::None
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
        let shell_node =
            self.children[0]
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
        // Every shown layer, so scroll and focus tasks reach the shell under a dialog.
        let shown = [true, self.has_modal, self.has_toast];
        for (((child, state), child_layout), _) in self
            .children
            .iter_mut()
            .zip(&mut tree.children)
            .zip(layout.children())
            .zip(shown)
            .filter(|(_, shown)| *shown)
        {
            child
                .as_widget_mut()
                .operate(state, child_layout, renderer, operation);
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
        // Under a dialog the shell only learns that the pointer is gone and that buttons
        // were released, so nothing behind the dialog stays hovered or grabbed.
        if self.has_modal
            && matches!(
                event,
                Event::Window(window::Event::RedrawRequested(_))
                    | Event::Mouse(mouse::Event::ButtonReleased(_) | mouse::Event::CursorLeft)
            )
            && let Some(shell_layout) = layout.children().next()
        {
            self.children[0].as_widget_mut().update(
                &mut tree.children[0],
                event,
                shell_layout,
                mouse::Cursor::Unavailable,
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

        // The dialog panel: `modal_surface` is a full-window container around it.
        if let Some(pb) = modal_layout
            .filter(|_| self.has_modal)
            .and_then(|ml| ml.children().next())
            .map(|panel| panel.bounds())
        {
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
                // 4 hollow scrim strips around the opaque modal panel interior to
                // avoid unnecessary fragment overdraw behind the dialog.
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

        // Only the toast corner is its own layer.
        if self.has_toast
            && let Some(tl) = toast_layout
        {
            let toast_bounds = Rectangle::new(
                Point::new(
                    (viewport.x + viewport.width - self.toast_size.width).max(viewport.x),
                    (viewport.y + viewport.height - self.toast_size.height).max(viewport.y),
                ),
                Size::new(
                    self.toast_size.width.min(viewport.width),
                    self.toast_size.height.min(viewport.height),
                ),
            );
            renderer.with_layer(toast_bounds, |renderer| {
                self.children[2].as_widget().draw(
                    &tree.children[2],
                    renderer,
                    theme,
                    style,
                    tl,
                    cursor,
                    viewport,
                );
            });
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
    use super::{elide_right, fit_text};

    #[test]
    fn live_panel_keeps_the_inner_state_when_the_shadow_changes() {
        use super::live_panel;
        use iced::Length;
        use iced::advanced::widget::Tree;
        use iced::widget::text_input;

        type InputState =
            text_input::State<<iced::Renderer as iced::advanced::text::Renderer>::Paragraph>;

        let panel = |live_resizing| -> iced::Element<'static, ()> {
            live_panel(
                text_input("placeholder", "hello"),
                true,
                live_resizing,
                Length::Fill,
                Length::Fill,
                12,
                14.0,
            )
        };
        fn input(tree: &mut Tree) -> &mut InputState {
            tree.children[0].state.downcast_mut()
        }

        let mut tree = Tree::new(panel(false));
        input(&mut tree).focus();

        for live_resizing in [true, false] {
            tree.diff(panel(live_resizing));
            assert!(
                input(&mut tree).is_focused(),
                "live_resizing = {live_resizing}"
            );
        }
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
