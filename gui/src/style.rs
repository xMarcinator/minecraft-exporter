//! Visual language of the editor: a dark, green-accented look with rounded
//! cards, quiet borders and IBM Plex type.

use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

pub const GROUND: u32 = 0x141816;
pub const SURFACE: u32 = 0x1c211e;
pub const SURFACE_HOVER: u32 = 0x232a26;
pub const BORDER: u32 = 0x2c332f;
pub const BORDER_STRONG: u32 = 0x5b6660;
pub const TEXT: u32 = 0xe6ebe7;
pub const TEXT_SOFT: u32 = 0xc4ccc6;
pub const TEXT_MUTED: u32 = 0xb0b8b2;
pub const ACCENT: u32 = 0x4cc38a;
pub const ACCENT_HOVER: u32 = 0x5fd09a;
pub const ACCENT_ACTIVE: u32 = 0x3fae79;
pub const ACCENT_TEXT: u32 = 0x7fd8a8;
pub const ACCENT_TINT: u32 = 0x1f3a2a;
pub const INFO_TEXT: u32 = 0x8ab8dc;
pub const INFO_TINT: u32 = 0x1e2833;
pub const WARN_TEXT: u32 = 0xf0c87a;
pub const DANGER: u32 = 0xf2a29a;
pub const DANGER_TINT: u32 = 0x3a1f1c;

pub const RADIUS: f32 = 10.;
pub const CARD_RADIUS: f32 = 12.;
pub const CONTROL_HEIGHT: f32 = 40.;

pub fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// Mono font for addresses and paths; set in [`apply`].
pub struct Fonts {
    pub mono: SharedString,
}
impl Global for Fonts {}

/// Makes the component library's theme match the palette above.
pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let installed = cx.text_system().all_font_names();
    let has = |name: &str| installed.iter().any(|f| f == name);

    let theme = Theme::global_mut(cx);
    // IBM Plex when installed; otherwise the system defaults stay.
    if has("IBM Plex Sans") {
        theme.font_family = "IBM Plex Sans".into();
    }
    if has("IBM Plex Mono") {
        theme.mono_font_family = "IBM Plex Mono".into();
    }
    theme.font_size = px(14.);
    theme.radius = px(RADIUS);
    theme.radius_lg = px(CARD_RADIUS);
    let mono = theme.mono_font_family.clone();

    let c = &mut theme.colors;
    c.background = color(GROUND);
    c.foreground = color(TEXT);
    c.border = color(BORDER);
    c.input = color(BORDER_STRONG);
    c.ring = color(ACCENT);
    c.caret = color(TEXT);
    c.selection = color(ACCENT).opacity(0.3);
    c.muted = color(SURFACE);
    c.muted_foreground = color(TEXT_MUTED);
    c.accent = color(SURFACE_HOVER);
    c.accent_foreground = color(TEXT);
    c.popover = color(SURFACE);
    c.popover_foreground = color(TEXT);
    c.primary = color(ACCENT);
    c.primary_hover = color(ACCENT_HOVER);
    c.primary_active = color(ACCENT_ACTIVE);
    c.primary_foreground = color(GROUND);
    c.button_primary = color(ACCENT);
    c.button_primary_hover = color(ACCENT_HOVER);
    c.button_primary_active = color(ACCENT_ACTIVE);
    c.button_primary_foreground = color(GROUND);
    c.secondary = color(SURFACE);
    c.secondary_hover = color(SURFACE_HOVER);
    c.secondary_active = color(BORDER);
    c.secondary_foreground = color(TEXT);
    c.danger = color(DANGER);
    c.danger_foreground = color(GROUND);
    c.success = color(ACCENT);
    c.link = color(INFO_TEXT);
    c.scrollbar = color(GROUND).opacity(0.);
    c.scrollbar_thumb = color(BORDER_STRONG);
    c.scrollbar_thumb_hover = color(TEXT_MUTED);

    // Buttons read their fills from the token table rather than `colors`.
    let t = &mut theme.tokens;
    t.primary = color(ACCENT).into();
    t.primary_hover = color(ACCENT_HOVER).into();
    t.primary_active = color(ACCENT_ACTIVE).into();
    t.button_primary = color(ACCENT).into();
    t.button_primary_hover = color(ACCENT_HOVER).into();
    t.button_primary_active = color(ACCENT_ACTIVE).into();
    t.secondary = color(SURFACE).into();
    t.secondary_hover = color(SURFACE_HOVER).into();
    t.secondary_active = color(BORDER).into();

    cx.set_global(Fonts { mono });
}

pub fn mono(cx: &App) -> SharedString {
    cx.global::<Fonts>().mono.clone()
}

#[derive(Clone, Copy)]
pub enum Kind {
    /// The one main action: solid accent.
    Primary,
    /// Everything else: surface with a strong outline.
    Secondary,
    /// Removes something: outlined, in the danger colour.
    Danger,
    /// A quiet positive action inside a list: accent-tinted.
    Accent,
}

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: Kind, cx: &App) -> Button {
    let base = Button::new(id).label(label).rounded(ButtonRounded::Size(px(RADIUS))).h(px(CONTROL_HEIGHT)).px_4();
    // Custom variants draw their colour as a tint, which suits everything but the solid main action.
    let (tint, fg, hover, outlined) = match kind {
        Kind::Primary => return base.primary().font_weight(FontWeight::SEMIBOLD),
        Kind::Secondary => (SURFACE, TEXT, SURFACE_HOVER, true),
        Kind::Danger => (SURFACE, DANGER, DANGER_TINT, true),
        Kind::Accent => (ACCENT, ACCENT_TEXT, 0x254733, false),
    };
    let variant = ButtonCustomVariant::new(cx).color(color(tint)).foreground(color(fg)).hover(color(hover)).active(color(hover));
    let button = base.custom(variant);
    if outlined {
        button.border_1().border_color(color(BORDER_STRONG))
    } else {
        button
    }
}

/// A small rounded label.
pub fn pill(text: impl Into<SharedString>, fg: u32, bg: u32) -> Div {
    div()
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .bg(color(bg))
        .text_color(color(fg))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}
