//! Dark Neumorphism widgets shared by the application views.

use iced::alignment::{Horizontal, Vertical};
use iced::widget::{
    self, Space, button, column, container, mouse_area, opaque, row, text, text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Shadow, font};
use na_core::constants::UIConstraints;
use suite_ui::{
    NeuKind, NeuSurface, ThemeTokens, neu_inset, neu_raised_soft, neu_raised_strong, styles,
};

pub const TEXT_MUTED: Color = Color::from_rgb(90.0 / 255.0, 90.0 / 255.0, 90.0 / 255.0);
pub const LINE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.04);
pub const ACCENT_BORDER: Color = Color::from_rgba(1.0, 0.4, 0.0, 0.24);
pub const ACCENT_LINE: Color = Color::from_rgba(1.0, 0.4, 0.0, 0.16);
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

/// Panel surface that renders full Gaussian SDF shadows at rest, and a zero-allocation
/// vector bevel during active sidebar dragging or live window resizing so intermediate
/// dimensions never thrash `SHADOW_CACHE` or bloat RSS with throwaway shadow bitmaps.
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
        container(content)
            .width(width)
            .height(height)
            .padding(padding)
            .style(move |_| container::Style {
                background: Some(Background::Color(ThemeTokens::SURFACE)),
                border: Border {
                    color: ThemeTokens::DIVIDER,
                    width: 1.0,
                    radius: radius.into(),
                },
                ..Default::default()
            })
            .into()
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

/// Modal backdrop + centered dark neumorphic dialog.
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
            .align_y(Vertical::Center)
            .style(|_| container::Style {
                background: Some(Background::Color(MODAL_BACKDROP)),
                ..Default::default()
            }),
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

#[cfg(test)]
mod tests {
    use super::{elide_right, fit_text};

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
