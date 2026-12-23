//! Colors, type and controls shared by every screen. Blue marks only what needs the user.

use std::borrow::Cow;

use gpui::{
    App, Context, Div, ElementId, FontWeight, Render, Role, SharedString, Stateful, Window, div,
    prelude::*, px, rgb,
};

pub const GROUND: u32 = 0xf7f8f6;
pub const PAPER: u32 = 0xffffff;
pub const INK: u32 = 0x232824;
pub const SOFT: u32 = 0x656d67;
pub const LINE: u32 = 0xd7dcd8;
pub const HOVER: u32 = 0xeaedea;
pub const WAVE: u32 = 0xb9c0bb;
pub const OUTLINE: u32 = 0xc6ccc8;
pub const TODO: u32 = 0x2f6fb3;

pub const FONT: &str = "Figtree";

/// Static weights, because the Linux text system ignores variable font axes.
pub fn load_fonts(cx: &App) {
    let fonts = vec![
        Cow::Borrowed(include_bytes!("../fonts/Figtree-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../fonts/Figtree-SemiBold.ttf").as_slice()),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        eprintln!("Using the system font: {error}");
    }
}

fn control(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label(label.clone())
        .flex_shrink_0()
        .whitespace_nowrap()
        .rounded(px(7.))
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|el| el.border_color(rgb(TODO)))
        .child(label)
}

/// The one main action on a screen.
pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id, label)
        .px(px(17.))
        .py(px(7.))
        .bg(rgb(INK))
        .text_color(rgb(GROUND))
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|el| el.bg(rgb(0x454a46)))
}

/// An action beside the main one.
pub fn secondary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id, label)
        .px(px(11.))
        .py(px(7.))
        .border_color(rgb(LINE))
        .hover(|el| el.bg(rgb(HOVER)))
}

/// An action that stays in the background.
pub fn quiet(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id, label)
        .px(px(11.))
        .py(px(7.))
        .text_color(rgb(SOFT))
        .hover(|el| el.bg(rgb(HOVER)).text_color(rgb(INK)))
}

/// An action inside a sentence.
pub fn link(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    control(id, label)
        .mx(px(-1.))
        .text_color(rgb(SOFT))
        .underline()
        .text_decoration_color(rgb(OUTLINE))
        .hover(|el| el.text_color(rgb(INK)))
}

pub fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(25.))
        .line_height(px(31.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn soft(content: impl IntoElement) -> Div {
    div().text_color(rgb(SOFT)).child(content)
}

/// A name that appears as soon as the pointer reaches a small target.
pub struct Tip(pub SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The wrapper leaves room between the pointer and the text.
        div().pt_2().pl_1().child(
            div()
                .max_w(px(340.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .bg(rgb(INK))
                .text_color(rgb(PAPER))
                .font_family(FONT)
                .text_size(px(13.5))
                .child(self.0.clone()),
        )
    }
}
