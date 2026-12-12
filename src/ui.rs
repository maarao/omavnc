//! Small building blocks shared by the launcher and the viewer.

use gpui::{Div, FontWeight, Hsla, IntoElement, ParentElement, SharedString, Styled, div, px};

use crate::theme::{Look, with_alpha};

/// A key cap, e.g. `Ctrl+N`.
pub fn kbd(label: impl Into<SharedString>, look: &Look) -> Div {
    let p = &look.palette;
    div()
        .flex_none()
        .px(px(5.0))
        .py(px(1.0))
        .min_w(px(18.0))
        .flex()
        .justify_center()
        .rounded(look.radius_sm())
        .border_1()
        .border_color(look.c(p.selection))
        .bg(look.c(p.lighter_background))
        .text_color(look.c(p.light_foreground))
        .text_size(look.text_scaled(0.9))
        .line_height(look.text_scaled(1.3))
        .child(label.into())
}

/// Key caps followed by what they do, for footers and toolbars.
pub fn hint(keys: &[&str], label: impl Into<SharedString>, look: &Look) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .children(
            keys.iter()
                .map(|k| kbd(SharedString::from(k.to_string()), look)),
        )
        .child(
            div()
                .text_color(look.c(look.palette.dark_foreground))
                .child(label.into()),
        )
}

/// A small upper-case label above a group.
pub fn eyebrow(text: impl Into<SharedString>, look: &Look) -> Div {
    div()
        .text_size(look.text_scaled(0.85))
        .font_weight(FontWeight::MEDIUM)
        .text_color(look.c(look.palette.dark_foreground))
        .child(text.into())
}

/// Error text, in the theme's red.
pub fn error_text(text: impl Into<SharedString>, look: &Look) -> Div {
    div()
        .flex()
        .flex_row()
        .gap(px(8.0))
        .items_start()
        .text_color(look.c(look.palette.red))
        .child(
            div()
                .flex_none()
                .w(px(3.0))
                .h(look.text_scaled(1.4))
                .bg(look.c(look.palette.red)),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// A card that floats over a dimmed window: prompts and overlays.
pub fn scrim(look: &Look) -> Div {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(with_alpha(
            look.c(look.palette.darker_background),
            if look.palette.light { 0.55 } else { 0.75 },
        ))
}

pub fn card(look: &Look) -> Div {
    let p = &look.palette;
    div()
        .flex()
        .flex_col()
        .bg(look.c(p.background))
        .border_1()
        .border_color(look.c(p.selection))
        .rounded(look.radius())
        .text_color(look.c(p.foreground))
}

/// The keyboard shortcuts overlay's content.
pub struct ShortcutGroup {
    pub title: &'static str,
    pub rows: &'static [(&'static [&'static str], &'static str)],
}

pub const SHORTCUTS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title: "Connections",
        rows: &[
            (&["↑", "↓"], "Select a connection"),
            (&["Enter"], "Connect"),
            (&["Ctrl+N"], "New connection"),
            (&["Ctrl+E"], "Edit, or save while editing"),
            (&["Enter"], "Save while editing"),
            (&["Esc"], "Cancel editing"),
            (&["Delete"], "Delete, after confirming"),
            (&["F1"], "Show or hide these shortcuts"),
            (&["Ctrl+Q"], "Quit"),
        ],
    },
    ShortcutGroup {
        title: "Remote screen",
        rows: &[
            (&["F8"], "Toolbar: disconnect, full screen, scaling"),
            (&["F8", "I"], "Toggle connection statistics"),
            (&["F11"], "Full screen, while the toolbar is open"),
            (&["Esc"], "Close the toolbar"),
        ],
    },
];

pub fn shortcuts_card(look: &Look) -> Div {
    let p = &look.palette;
    let mut body = div().flex().flex_col().gap(px(22.0));
    for group in SHORTCUTS {
        let mut rows = div().flex().flex_col().gap(px(7.0));
        for (keys, what) in group.rows {
            rows = rows.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .w(px(150.0))
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .children(keys.iter().map(|k| kbd(SharedString::from(*k), look))),
                    )
                    .child(div().text_color(look.c(p.foreground)).child(*what)),
            );
        }
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(eyebrow(group.title, look))
                .child(rows),
        );
    }
    card(look)
        .w(px(520.0))
        .p(px(28.0))
        .gap(px(22.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(look.text_scaled(1.35))
                        .text_color(look.c(p.bright_foreground))
                        .child("Keyboard shortcuts"),
                )
                .child(hint(&["Esc"], "close", look)),
        )
        .child(body)
}

pub fn accent_bar(color: Hsla) -> Div {
    div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(px(2.0))
        .bg(color)
}

pub fn spacer() -> impl IntoElement {
    div().flex_1()
}
