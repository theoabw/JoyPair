//! Shared palette and small visual primitives for the pairing window.
//!
//! The surfaces follow the dark, low-contrast hierarchy of a modern chat client:
//! a near-black rail, a dark sidebar, and a slightly lighter content pane.

use gpui::{
    App, ClickEvent, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, rgb,
    rgba,
};

use crate::bluetooth::Side;

pub(super) const CONTENT: u32 = 0x313338;
pub(super) const RAIL: u32 = 0x1e1f22;
pub(super) const SIDEBAR: u32 = 0x2b2d31;
pub(super) const CARD: u32 = 0x2b2d31;
pub(super) const ELEVATED: u32 = 0x383a40;
pub(super) const HOVER: u32 = 0x404249;
pub(super) const BORDER: u32 = 0x3a3c42;
pub(super) const TEXT: u32 = 0xf2f3f5;
pub(super) const MUTED: u32 = 0xb5bac1;
pub(super) const SUBTLE: u32 = 0x949ba4;
pub(super) const ACCENT: u32 = 0x5865f2;
pub(super) const ACCENT_HOVER: u32 = 0x4752c4;
pub(super) const GREEN: u32 = 0x23a55a;
pub(super) const YELLOW: u32 = 0xf0b232;
pub(super) const RED: u32 = 0xf23f43;
pub(super) const LEFT: u32 = 0x00c8ff;
pub(super) const RIGHT: u32 = 0xff4554;
pub(super) const WHITE: u32 = 0xffffff;

pub(super) const SIDEBAR_WIDTH: f32 = 248.0;
pub(super) const CONTENT_MAX_WIDTH: f32 = 680.0;

pub(super) fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(rgb(CARD))
        .border_1()
        .border_color(rgb(BORDER))
}

pub(super) fn section_label(label: &'static str) -> Div {
    div()
        .px_1()
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(SUBTLE))
        .child(label)
}

pub(super) fn muted(text: impl Into<SharedString>) -> Div {
    div().text_sm().text_color(rgb(MUTED)).child(text.into())
}

pub(super) fn badge(label: impl Into<SharedString>, color: u32) -> Div {
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .whitespace_nowrap()
        .gap_1()
        .px_2()
        .py_0p5()
        .rounded_sm()
        .bg(rgba((color << 8) | 0x33))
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
    let (color, letter) = match side {
        Side::Left => (LEFT, "L"),
        Side::Right => (RIGHT, "R"),
    };
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(36.0))
        .rounded_md()
        .bg(rgba((color << 8) | 0x2e))
        .border_1()
        .border_color(rgba((color << 8) | 0x66))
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
            .bg(rgb(ACCENT))
            .text_color(rgb(WHITE))
            .hover(|style| style.bg(rgb(ACCENT_HOVER))),
        Tone::Secondary => element
            .bg(rgb(ELEVATED))
            .text_color(rgb(TEXT))
            .border_1()
            .border_color(rgb(BORDER))
            .hover(|style| style.bg(rgb(HOVER))),
        Tone::Danger => element
            .bg(rgba((RED << 8) | 0x22))
            .text_color(rgb(RED))
            .border_1()
            .border_color(rgba((RED << 8) | 0x66))
            .hover(|style| style.bg(rgba((RED << 8) | 0x33))),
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
    let (background, knob_position) = if checked {
        (ACCENT, true)
    } else {
        (ELEVATED, false)
    };
    let mut row = div()
        .id(id.into())
        .flex()
        .items_start()
        .justify_between()
        .gap_4()
        .p_3()
        .rounded_md()
        .hover(|style| style.bg(rgba(0xffffff08)))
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
                        .text_color(rgb(if enabled { TEXT } else { SUBTLE }))
                        .child(label.into()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(SUBTLE))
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
                    WHITE
                } else {
                    SUBTLE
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
    div()
        .flex()
        .flex_col()
        .gap_4()
        .w(px(width))
        .p_6()
        .rounded_lg()
        .bg(rgb(SIDEBAR))
        .border_1()
        .border_color(rgb(BORDER))
}
