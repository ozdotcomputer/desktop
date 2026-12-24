//! The window's own frame: the title bar with the Oz mark and window buttons,
//! and on Linux the rounded corners, shadow and resize edges that the
//! compositor leaves to the app under client-side decorations.
//!
//! On macOS the system draws the frame and resizes the window; the title bar
//! is transparent there and its traffic lights are hidden in favor of ours.

use gpui::{
    AnyElement, Bounds, BoxShadow, Context, Corners, CursorStyle, Decorations, Hitbox,
    HitboxBehavior, Hsla, IntoElement, MouseButton, ParentElement, Pixels, Point, Render,
    ResizeEdge, SharedString, Size, Styled, Tiling, Window, WindowControlArea, canvas, div, point,
    prelude::*, px, rgb, svg, transparent_black,
};

use crate::{assets, theme};

/// The invisible band around the window that holds the shadow and the
/// resize edges.
const SHADOW: Pixels = px(12.);
const RADIUS: Pixels = px(10.);
pub const HEIGHT: Pixels = px(40.);

pub struct TitleBar {
    title: SharedString,
    /// The left button went down on the bar and the pointer has not moved
    /// yet. The move starts on the first motion, so a double-click still
    /// reaches the bar.
    should_move: bool,
}

impl TitleBar {
    pub fn new(title: impl Into<SharedString>) -> TitleBar {
        TitleBar {
            title: title.into(),
            should_move: false,
        }
    }
}

/// Whether the app draws the window buttons. The system draws them under
/// server-side decorations on Linux; on macOS ours replace the traffic lights.
fn draws_controls(decorations: Decorations) -> bool {
    cfg!(target_os = "macos") || matches!(decorations, Decorations::Client { .. })
}

fn tiling(window: &Window) -> Tiling {
    match window.window_decorations() {
        Decorations::Client { tiling } => tiling,
        // Nothing to round or pad.
        Decorations::Server => Tiling::tiled(),
    }
}

fn control(id: &'static str, icon: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .w(px(34.))
        .h(px(28.))
        .rounded(px(6.))
        .cursor_pointer()
        .group(id)
        .hover(|s| s.bg(rgb(theme::INK_RAISED)))
        // Keep the bar from starting a move under a button.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        // An svg takes its own text color, not its parent's.
        .child(
            svg()
                .path(icon)
                .size(px(16.))
                .text_color(rgb(theme::LILAC))
                .group_hover(id, |s| s.text_color(rgb(theme::LAVENDER))),
        )
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let decorations = window.window_decorations();
        let tiling = tiling(window);
        let controls = window.window_controls();
        let maximized = window.is_maximized();
        let buttons = draws_controls(decorations).then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .pr(px(8.))
                .when(controls.minimize, |d| {
                    d.child(
                        control("window-minimize", assets::MINIMIZE)
                            .on_click(|_, window, _| window.minimize_window()),
                    )
                })
                .when(controls.maximize, |d| {
                    d.child(
                        control(
                            "window-maximize",
                            if maximized {
                                assets::RESTORE
                            } else {
                                assets::MAXIMIZE
                            },
                        )
                        .on_click(|_, window, _| window.zoom_window()),
                    )
                })
                .child(
                    control("window-close", assets::CLOSE)
                        .on_click(|_, window, _| window.remove_window()),
                )
        });

        div()
            .id("titlebar")
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(HEIGHT)
            .w_full()
            .pl(px(16.))
            .bg(rgb(theme::INK))
            .border_b_1()
            .border_color(rgb(theme::INK_LINE))
            .when(!(tiling.top || tiling.left), |d| d.rounded_tl(RADIUS))
            .when(!(tiling.top || tiling.right), |d| d.rounded_tr(RADIUS))
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.should_move = true),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.should_move = false),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, _| this.should_move = false))
            .on_mouse_move(cx.listener(|this, _, window, _| {
                if this.should_move {
                    this.should_move = false;
                    window.start_window_move();
                }
            }))
            .on_click(|e, window, _| {
                if e.click_count() == 2 {
                    if cfg!(target_os = "macos") {
                        // Follows the system setting: zoom or minimize.
                        window.titlebar_double_click();
                    } else {
                        window.zoom_window();
                    }
                }
            })
            .on_mouse_down(MouseButton::Right, |e, window, _| {
                window.show_window_menu(e.position)
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        svg()
                            .path(assets::OZ)
                            .w(px(22.))
                            .h(px(16.))
                            .text_color(rgb(theme::VIOLET)),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(theme::LILAC))
                            .child(self.title.clone()),
                    ),
            )
            .children(buttons)
    }
}

/// Wraps the window's content. Under client-side decorations it adds the
/// shadow band, the resize edges and the rounded, outlined window shape;
/// otherwise it returns the content as it is.
pub fn frame(content: impl IntoElement, window: &mut Window) -> AnyElement {
    let decorations = window.window_decorations();
    let Decorations::Client { tiling } = decorations else {
        window.set_client_inset(px(0.));
        return div()
            .size_full()
            .bg(rgb(theme::INK))
            .child(content)
            .into_any_element();
    };
    window.set_client_inset(SHADOW);
    window.set_client_corner_radii(Corners {
        top_left: corner(tiling.top || tiling.left),
        top_right: corner(tiling.top || tiling.right),
        bottom_left: corner(tiling.bottom || tiling.left),
        bottom_right: corner(tiling.bottom || tiling.right),
    });

    div()
        .id("window-backdrop")
        .size_full()
        .bg(transparent_black())
        .when(!tiling.top, |d| d.pt(SHADOW))
        .when(!tiling.bottom, |d| d.pb(SHADOW))
        .when(!tiling.left, |d| d.pl(SHADOW))
        .when(!tiling.right, |d| d.pr(SHADOW))
        .child(
            canvas(
                |_bounds, window, _cx| {
                    window.insert_hitbox(
                        Bounds::new(
                            point(px(0.), px(0.)),
                            window.window_bounds().get_bounds().size,
                        ),
                        HitboxBehavior::Normal,
                    )
                },
                move |_bounds, hitbox: Hitbox, window, _cx| {
                    let size = window.window_bounds().get_bounds().size;
                    if let Some(edge) = resize_edge(window.mouse_position(), size, tiling) {
                        window.set_cursor_style(cursor(edge), &hitbox);
                    }
                },
            )
            .size_full()
            .absolute(),
        )
        .on_mouse_move(|_, window, _| window.refresh())
        .on_mouse_down(MouseButton::Left, move |e, window, _| {
            let size = window.window_bounds().get_bounds().size;
            if let Some(edge) = resize_edge(e.position, size, tiling) {
                window.start_window_resize(edge);
            }
        })
        .child(
            div()
                .size_full()
                .cursor(CursorStyle::Arrow)
                .bg(rgb(theme::INK))
                .border_color(rgb(theme::INK_LINE))
                .when(!(tiling.top || tiling.left), |d| d.rounded_tl(RADIUS))
                .when(!(tiling.top || tiling.right), |d| d.rounded_tr(RADIUS))
                .when(!(tiling.bottom || tiling.left), |d| d.rounded_bl(RADIUS))
                .when(!(tiling.bottom || tiling.right), |d| d.rounded_br(RADIUS))
                .when(!tiling.top, |d| d.border_t_1())
                .when(!tiling.bottom, |d| d.border_b_1())
                .when(!tiling.left, |d| d.border_l_1())
                .when(!tiling.right, |d| d.border_r_1())
                .when(!tiling.is_tiled(), |d| {
                    d.shadow(vec![
                        BoxShadow::new(
                            px(0.),
                            px(2.),
                            Hsla {
                                h: 0.,
                                s: 0.,
                                l: 0.,
                                a: 0.45,
                            },
                        )
                        .blur_radius(SHADOW / 2.),
                    ])
                })
                // The content keeps the pointer: no resize cursor inside it.
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .child(content),
        )
        .into_any_element()
}

fn corner(tiled: bool) -> Pixels {
    if tiled { px(0.) } else { RADIUS }
}

/// Rounds the bottom corners of an element that reaches the bottom of the
/// window, such as a dimming overlay, to match the frame.
pub fn round_bottom_like_window<E: Styled>(el: E, window: &Window) -> E {
    let t = tiling(window);
    el.rounded_bl(corner(t.bottom || t.left))
        .rounded_br(corner(t.bottom || t.right))
}

fn cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

/// Which edge or corner the pointer is on, in the shadow band. A tiled side
/// has no band and does not resize from inside the window.
fn resize_edge(pos: Point<Pixels>, size: Size<Pixels>, tiling: Tiling) -> Option<ResizeEdge> {
    // Corners reach a little further in, so they are easy to grab.
    let corner = SHADOW * 1.5;
    let top = !tiling.top && pos.y < SHADOW;
    let bottom = !tiling.bottom && pos.y > size.height - SHADOW;
    let left = !tiling.left && pos.x < SHADOW;
    let right = !tiling.right && pos.x > size.width - SHADOW;
    let near_top = !tiling.top && pos.y < corner;
    let near_bottom = !tiling.bottom && pos.y > size.height - corner;
    let near_left = !tiling.left && pos.x < corner;
    let near_right = !tiling.right && pos.x > size.width - corner;
    let edge = if (top && near_left) || (left && near_top) {
        ResizeEdge::TopLeft
    } else if (top && near_right) || (right && near_top) {
        ResizeEdge::TopRight
    } else if (bottom && near_left) || (left && near_bottom) {
        ResizeEdge::BottomLeft
    } else if (bottom && near_right) || (right && near_bottom) {
        ResizeEdge::BottomRight
    } else if top {
        ResizeEdge::Top
    } else if bottom {
        ResizeEdge::Bottom
    } else if left {
        ResizeEdge::Left
    } else if right {
        ResizeEdge::Right
    } else {
        return None;
    };
    Some(edge)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    const WINDOW: Size<Pixels> = Size {
        width: px(800.),
        height: px(600.),
    };

    fn free() -> Tiling {
        Tiling::default()
    }

    #[test]
    fn edges_and_corners_in_the_shadow_band() {
        let at = |x: f32, y: f32| resize_edge(point(px(x), px(y)), WINDOW, free());
        assert_eq!(at(400., 4.), Some(ResizeEdge::Top));
        assert_eq!(at(400., 596.), Some(ResizeEdge::Bottom));
        assert_eq!(at(4., 300.), Some(ResizeEdge::Left));
        assert_eq!(at(796., 300.), Some(ResizeEdge::Right));
        assert_eq!(at(4., 4.), Some(ResizeEdge::TopLeft));
        assert_eq!(at(14., 4.), Some(ResizeEdge::TopLeft));
        assert_eq!(at(796., 596.), Some(ResizeEdge::BottomRight));
        assert_eq!(at(4., 590.), Some(ResizeEdge::BottomLeft));
        assert_eq!(at(790., 4.), Some(ResizeEdge::TopRight));
        assert_eq!(at(400., 300.), None);
    }

    #[test]
    fn tiled_sides_do_not_resize() {
        let tiled = Tiling {
            top: true,
            left: true,
            right: false,
            bottom: false,
        };
        let at = |x: f32, y: f32| resize_edge(point(px(x), px(y)), size(px(800.), px(600.)), tiled);
        assert_eq!(at(400., 4.), None);
        assert_eq!(at(4., 300.), None);
        assert_eq!(at(796., 300.), Some(ResizeEdge::Right));
        assert_eq!(at(796., 4.), Some(ResizeEdge::Right));
    }
}
