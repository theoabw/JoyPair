//! Shared light/dark palettes and small visual primitives for the pairing window.
//!
//! Both themes follow a clear three-level surface hierarchy:
//! a rail header/footer, a sidebar, and a content canvas with distinct cards.

use std::cell::Cell;

use gpui::{
    App, ClickEvent, Div, FontWeight, SharedString, Stateful, Window, WindowAppearance, div,
    prelude::*, px, rgb, rgba,
};

use crate::{bluetooth::Side, config::ThemePreference};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Palette {
    pub content: u32,
    pub rail: u32,
    pub sidebar: u32,
    pub card: u32,
    pub elevated: u32,
    pub hover: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub subtle: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub green: u32,
    pub yellow: u32,
    pub red: u32,
    pub left: u32,
    pub right: u32,
    pub white: u32,
    /// Translucent hover tint for list/toggle rows (0xRRGGBBAA).
    pub row_hover: u32,
    /// Modal backdrop overlay (0xRRGGBBAA).
    pub scrim: u32,
    /// Stick tester crosshair lines (0xRRGGBBAA).
    pub crosshair: u32,
    /// Alpha channel for soft colored badge backgrounds (0x00..=0xFF).
    pub badge_alpha: u32,
    /// Alpha channel for colored side-glyph borders (0x00..=0xFF).
    pub glyph_border_alpha: u32,
    /// Toggle switch knob color when unchecked.
    pub toggle_knob_off: u32,
}

pub(super) const DARK: Palette = Palette {
    content: 0x313338,
    rail: 0x1e1f22,
    sidebar: 0x2b2d31,
    card: 0x2b2d31,
    elevated: 0x383a40,
    hover: 0x404249,
    border: 0x3a3c42,
    text: 0xf2f3f5,
    muted: 0xb5bac1,
    subtle: 0x949ba4,
    accent: 0x5865f2,
    accent_hover: 0x4752c4,
    green: 0x23a55a,
    yellow: 0xf0b232,
    red: 0xf23f43,
    left: 0x00c8ff,
    right: 0xff4554,
    white: 0xffffff,
    row_hover: 0xffffff08,
    scrim: 0x0b0c0fcc,
    crosshair: 0xffffff0a,
    badge_alpha: 0x33,
    glyph_border_alpha: 0x66,
    toggle_knob_off: 0x949ba4,
};

pub(super) const LIGHT: Palette = Palette {
    content: 0xf4f5f8,
    rail: 0xeaecef,
    sidebar: 0xefeff4,
    card: 0xfdfdfe,
    elevated: 0xebedf2,
    hover: 0xe1e4ec,
    border: 0xe2e5ec,
    text: 0x2c3038,
    muted: 0x5d6572,
    subtle: 0x7b8391,
    accent: 0x5865f2,
    accent_hover: 0x4752c4,
    green: 0x238c52,
    yellow: 0xb87314,
    red: 0xd63c47,
    left: 0x098ec2,
    right: 0xe03e4d,
    white: 0xffffff,
    row_hover: 0x00000008,
    scrim: 0x181c2466,
    crosshair: 0x00000010,
    badge_alpha: 0x1a,
    glyph_border_alpha: 0x38,
    toggle_knob_off: 0xffffff,
};

thread_local! {
    static ACTIVE_DARK: Cell<bool> = const { Cell::new(true) };
}

/// Resolve whether the UI should render dark mode for a saved preference and
/// the current OS window appearance.
pub(super) fn resolve_is_dark(preference: ThemePreference, appearance: WindowAppearance) -> bool {
    match preference {
        ThemePreference::Dark => true,
        ThemePreference::Light => false,
        ThemePreference::System => matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    }
}

/// Set the active palette for the current GPUI render pass (main UI thread).
pub(super) fn set_active(is_dark: bool) {
    ACTIVE_DARK.with(|slot| slot.set(is_dark));
}

/// Returns whether the active render pass is using the dark palette.
pub(super) fn is_dark() -> bool {
    ACTIVE_DARK.with(Cell::get)
}

/// Read the active palette for the current render pass.
pub(super) fn palette() -> Palette {
    if ACTIVE_DARK.with(Cell::get) {
        DARK
    } else {
        LIGHT
    }
}

pub(super) const SIDEBAR_WIDTH: f32 = 248.0;
pub(super) const CONTENT_MAX_WIDTH: f32 = 680.0;

pub(super) fn card() -> Div {
    let p = palette();
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(rgb(p.card))
        .border_1()
        .border_color(rgb(p.border))
}

pub(super) fn section_label(label: &'static str) -> Div {
    let p = palette();
    div()
        .px_1()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(p.subtle))
        .child(label)
}

pub(super) fn muted(text: impl Into<SharedString>) -> Div {
    let p = palette();
    div().text_sm().text_color(rgb(p.muted)).child(text.into())
}

pub(super) fn badge(label: impl Into<SharedString>, color: u32) -> Div {
    let p = palette();
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .whitespace_nowrap()
        .gap_1()
        .px_2()
        .py_0p5()
        .rounded_sm()
        .bg(rgba((color << 8) | p.badge_alpha))
        .text_color(rgb(color))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

pub(super) fn dot(color: u32) -> Div {
    div()
        .size(px(8.0))
        .rounded_full()
        .bg(rgb(color))
        .flex_shrink_0()
}

pub(super) fn side_glyph(side: Side) -> Div {
    let p = palette();
    let (color, letter) = match side {
        Side::Left => (p.left, "L"),
        Side::Right => (p.right, "R"),
    };
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(36.0))
        .rounded_md()
        .bg(rgba((color << 8) | p.badge_alpha))
        .border_1()
        .border_color(rgba((color << 8) | p.glyph_border_alpha))
        .text_color(rgb(color))
        .font_weight(FontWeight::BOLD)
        .child(letter)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tone {
    Primary,
    Secondary,
    Danger,
}

pub(super) fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    enabled: bool,
    tone: Tone,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let p = palette();
    let mut element = div()
        .id(id.into())
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .whitespace_nowrap()
        .h(px(34.0))
        .px_4()
        .rounded_md()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .child(label.into());
    element = match tone {
        Tone::Primary => element
            .bg(rgb(p.accent))
            .text_color(rgb(p.white))
            .hover(move |style| style.bg(rgb(p.accent_hover))),
        Tone::Secondary => element
            .bg(rgb(p.elevated))
            .text_color(rgb(p.text))
            .border_1()
            .border_color(rgb(p.border))
            .hover(move |style| style.bg(rgb(p.hover))),
        Tone::Danger => element
            .bg(rgba((p.red << 8) | 0x1e))
            .text_color(rgb(p.red))
            .border_1()
            .border_color(rgba((p.red << 8) | 0x5c))
            .hover(move |style| style.bg(rgba((p.red << 8) | 0x2e))),
    };
    if enabled {
        element = element
            .cursor_pointer()
            .active(|style| style.opacity(0.85))
            .on_click(on_click);
    } else {
        element = element.cursor_not_allowed().opacity(0.45);
    }
    element
}

/// A row-sized switch. The whole row is clickable when enabled.
pub(super) fn toggle(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    description: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let p = palette();
    let (background, knob_position) = if checked {
        (p.accent, true)
    } else {
        (p.elevated, false)
    };
    let mut row = div()
        .id(id.into())
        .flex()
        .items_start()
        .justify_between()
        .gap_4()
        .p_3()
        .rounded_md()
        .hover(move |style| style.bg(rgba(p.row_hover)))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_auto()
                .min_w(px(0.0))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if enabled { p.text } else { p.subtle }))
                        .child(label.into()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.subtle))
                        .child(description.into()),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .w(px(38.0))
                .h(px(22.0))
                .p(px(2.0))
                .rounded_full()
                .bg(rgb(background))
                .when(knob_position, |element| element.justify_end())
                .when(!knob_position, |element| element.justify_start())
                .child(div().size(px(18.0)).rounded_full().bg(rgb(if checked {
                    p.white
                } else {
                    p.toggle_knob_off
                }))),
        );
    if enabled {
        row = row.cursor_pointer().on_click(on_click);
    } else {
        row = row.cursor_not_allowed().opacity(0.45);
    }
    row
}

pub(super) fn modal(width: f32) -> Div {
    let p = palette();
    div()
        .flex()
        .flex_col()
        .gap_4()
        .w(px(width))
        .p_6()
        .rounded_lg()
        .bg(rgb(p.card))
        .border_1()
        .border_color(rgb(p.border))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_is_dark_respects_preference_and_system_appearance() {
        assert!(resolve_is_dark(
            ThemePreference::Dark,
            WindowAppearance::Light
        ));
        assert!(!resolve_is_dark(
            ThemePreference::Light,
            WindowAppearance::Dark
        ));
        assert!(resolve_is_dark(
            ThemePreference::System,
            WindowAppearance::Dark
        ));
        assert!(resolve_is_dark(
            ThemePreference::System,
            WindowAppearance::VibrantDark
        ));
        assert!(!resolve_is_dark(
            ThemePreference::System,
            WindowAppearance::Light
        ));
        assert!(!resolve_is_dark(
            ThemePreference::System,
            WindowAppearance::VibrantLight
        ));
    }

    #[test]
    fn active_palette_switches_between_dark_and_light() {
        set_active(false);
        assert_eq!(palette(), LIGHT);
        set_active(true);
        assert_eq!(palette(), DARK);
    }
}
