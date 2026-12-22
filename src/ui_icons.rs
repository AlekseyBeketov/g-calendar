//! Font-independent, original line icons drawn in a shared 24-unit coordinate space.
//!
//! Use `icon_button` for icon-only actions so their visible meaning is also
//! available through a tooltip, keyboard focus, and the accessibility tree.

use eframe::egui::{self, Color32, Painter, Rect, Response, Shape, Stroke, Ui, vec2};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Icon {
    Calendar,
    Tasks,
    Sidebar,
    Search,
    Refresh,
    Settings,
    Plus,
    Trash,
    Edit,
    ChevronLeft,
    ChevronRight,
    ChevronDown,
    More,
    Lock,
    Star,
    StarFilled,
    Board,
    List,
    Close,
    Check,
    Mail,
    Clock,
    Info,
    ExternalLink,
    Copy,
    Heart,
    Shield,
    ArrowUpRight,
    ArrowLeft,
    Eye,
    EyeOff,
    Bell,
}

const ICON_SIDE: f32 = 18.0;
const BUTTON_SIDE: f32 = 30.0;

/// One focusable, accessible target with at least 30 points on each side.
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool) -> Response {
    let mut control = egui::Button::new("").min_size(vec2(BUTTON_SIDE, BUTTON_SIDE));
    if !enabled || !ui.is_enabled() {
        let palette = crate::product_ui::UiPalette::for_theme(ui.ctx().theme());
        control = control
            .fill(palette.canvas)
            .stroke(Stroke::new(1.0, palette.divider));
    }
    let response = ui.add_enabled(enabled, control);
    finish_icon_button(ui, response, icon, label)
}

/// Compact trailing action within a labeled input, not a stand-alone toolbar item.
pub(crate) fn compact_icon_button(ui: &mut Ui, icon: Icon, label: &str, side: f32) -> Response {
    let control = egui::Button::new("")
        .frame_when_inactive(false)
        .min_size(vec2(side, side))
        .corner_radius(9);
    let response = ui.add_sized([side, side], control);
    finish_icon_button(ui, response, icon, label)
}

/// Open an egui popup from an icon-only trigger with a named accessibility node.
pub fn icon_menu_button<R>(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    contents: impl FnOnce(&mut Ui) -> R,
) -> (Response, Option<egui::InnerResponse<R>>) {
    let control = egui::Button::new("").min_size(vec2(BUTTON_SIDE, BUTTON_SIDE));
    let (response, contents_response) =
        egui::containers::menu::MenuButton::from_button(control).ui(ui, contents);
    (
        finish_icon_button(ui, response, icon, label),
        contents_response,
    )
}

fn finish_icon_button(ui: &Ui, response: Response, icon: Icon, label: &str) -> Response {
    let palette = crate::product_ui::UiPalette::for_theme(ui.ctx().theme());
    let color = if response.enabled() {
        palette.accent
    } else {
        palette.text_secondary
    };
    paint_icon(ui.painter(), response.rect, icon, color);
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), label));
    crate::ui_controls::pointing(response)
        .on_hover_text(label)
        .on_disabled_hover_text(label)
}

/// Paint a centred icon without allocating a new interaction target.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height()).min(ICON_SIDE);
    if !side.is_finite() || side <= 0.0 || !painter.is_visible() {
        return;
    }
    let scale = side / 24.0;
    let origin = rect.center() - vec2(side, side) * 0.5;
    let point = |[x, y]: [f32; 2]| origin + vec2(x, y) * scale;
    let stroke = Stroke::new(1.65 * side / ICON_SIDE, color);
    let line = |a, b| {
        painter.line_segment([point(a), point(b)], stroke);
    };
    let path = |points: &[[f32; 2]]| {
        painter.add(Shape::line(
            points.iter().copied().map(point).collect(),
            stroke,
        ));
    };
    let outline = |points: &[[f32; 2]]| {
        painter.add(Shape::closed_line(
            points.iter().copied().map(point).collect(),
            stroke,
        ));
    };
    let frame = |a, b, rounding| {
        painter.rect_stroke(
            Rect::from_two_pos(point(a), point(b)),
            rounding,
            stroke,
            egui::StrokeKind::Middle,
        );
    };
    let ring = |at, radius| {
        painter.circle_stroke(point(at), radius * scale, stroke);
    };
    let dot = |at, radius| {
        painter.circle_filled(point(at), radius * scale, color);
    };

    match icon {
        Icon::Calendar => {
            frame([3., 5.], [21., 21.], 2);
            line([3., 10.], [21., 10.]);
            line([8., 3.], [8., 7.]);
            line([16., 3.], [16., 7.]);
            dot([8., 14.], 0.8);
            dot([12., 14.], 0.8);
            dot([16., 14.], 0.8);
            dot([8., 17.5], 0.8);
            dot([12., 17.5], 0.8);
        }
        Icon::Tasks => {
            frame([4., 4.], [20., 20.], 2);
            path(&[[7.5, 12.], [10.5, 15.], [16.5, 9.]]);
        }
        Icon::Sidebar => {
            frame([3., 4.5], [21., 19.5], 2);
            line([9.5, 4.5], [9.5, 19.5]);
            for y in [8., 11.5, 15.] {
                line([5.4, y], [7.2, y]);
            }
        }
        Icon::Search => {
            ring([10., 10.], 5.5);
            line([14., 14.], [20., 20.]);
        }
        Icon::Refresh => {
            for turn in [0.0, std::f32::consts::PI] {
                let (arc, arrowhead) = sync_arrow(turn);
                path(&arc);
                path(&arrowhead);
            }
        }
        Icon::Settings => {
            let teeth: Vec<[f32; 2]> = (0..32)
                .map(|index| {
                    let angle = index as f32 * (std::f32::consts::TAU / 32.);
                    let radius = if matches!(index % 4, 1 | 2) { 9. } else { 7.1 };
                    [12. + radius * angle.cos(), 12. + radius * angle.sin()]
                })
                .collect();
            outline(&teeth);
            ring([12., 12.], 3.05);
        }
        Icon::Edit => {
            outline(&[
                [5., 19.],
                [6.2, 14.3],
                [15.8, 4.7],
                [19.3, 8.2],
                [9.7, 17.8],
            ]);
            line([13.5, 7.], [17., 10.5]);
        }
        Icon::Trash => {
            line([4.5, 6.5], [19.5, 6.5]);
            path(&[[9., 6.5], [9., 4.], [15., 4.], [15., 6.5]]);
            path(&[[6.5, 7.5], [7.6, 20.], [16.4, 20.], [17.5, 7.5]]);
            line([10.3, 10.], [10.7, 17.]);
            line([13.7, 10.], [13.3, 17.]);
        }
        Icon::Plus => {
            line([5., 12.], [19., 12.]);
            line([12., 5.], [12., 19.]);
        }
        Icon::ChevronLeft => path(&[[15., 5.5], [8.5, 12.], [15., 18.5]]),
        Icon::ChevronRight => path(&[[9., 5.5], [15.5, 12.], [9., 18.5]]),
        Icon::ChevronDown => path(&[[5.5, 9.], [12., 15.5], [18.5, 9.]]),
        Icon::More => {
            for x in [5.5, 12., 18.5] {
                dot([x, 12.], 1.65);
            }
        }
        Icon::Lock => {
            frame([5., 10.], [19., 21.], 2);
            path(&[
                [8., 10.],
                [8., 7.],
                [9.2, 4.8],
                [12., 4.],
                [14.8, 4.8],
                [16., 7.],
                [16., 10.],
            ]);
            dot([12., 15.], 0.9);
            line([12., 15.], [12., 17.5]);
        }
        Icon::Star | Icon::StarFilled => {
            let points: Vec<_> = (0..10)
                .map(|index| {
                    let angle =
                        index as f32 * (std::f32::consts::TAU / 10.) - std::f32::consts::FRAC_PI_2;
                    let radius = if index % 2 == 0 { 9. } else { 4. };
                    [12. + radius * angle.cos(), 12. + radius * angle.sin()]
                })
                .collect();
            if icon == Icon::StarFilled {
                // A star is concave. Fill its five points and centre
                // separately rather than creating an invalid convex polygon.
                let inner = [1, 3, 5, 7, 9].map(|index| point(points[index]));
                painter.add(Shape::convex_polygon(inner.to_vec(), color, Stroke::NONE));
                for tooth in [0, 2, 4, 6, 8] {
                    let triangle = [
                        points[(tooth + 9) % 10],
                        points[tooth],
                        points[(tooth + 1) % 10],
                    ];
                    painter.add(Shape::convex_polygon(
                        triangle.into_iter().map(point).collect(),
                        color,
                        Stroke::NONE,
                    ));
                }
            }
            outline(&points);
        }
        Icon::Board => {
            frame([3., 4.], [21., 20.], 2);
            line([9., 4.], [9., 20.]);
            line([15., 4.], [15., 20.]);
        }
        Icon::List => {
            for y in [6., 12., 18.] {
                dot([5., y], 1.2);
                line([9., y], [20., y]);
            }
        }
        Icon::Close => {
            line([6.5, 6.5], [17.5, 17.5]);
            line([17.5, 6.5], [6.5, 17.5]);
        }
        Icon::Check => path(&[[5., 12.], [10., 17.], [19., 8.]]),
        Icon::Mail => {
            frame([3., 5.5], [21., 18.5], 2);
            path(&[[3.5, 7.], [12., 13.], [20.5, 7.]]);
        }
        Icon::Clock => {
            ring([12., 12.], 8.8);
            path(&[[12., 7.], [12., 12.], [16., 14.5]]);
        }
        Icon::Info => {
            ring([12., 12.], 8.8);
            dot([12., 8.], 1.05);
            line([12., 11.], [12., 16.]);
        }
        Icon::ExternalLink => {
            path(&[[11., 5.], [4., 5.], [4., 20.], [19., 20.], [19., 13.]]);
            path(&[[14., 4.], [20., 4.], [20., 10.]]);
            line([20., 4.], [11., 13.]);
        }
        Icon::Copy => {
            path(&[[16., 6.], [16., 3.5], [4., 3.5], [4., 16.], [6.5, 16.]]);
            frame([8., 7.5], [20., 20.5], 2);
        }
        Icon::Heart => outline(&[
            [12., 20.],
            [4., 12.5],
            [3., 9.],
            [4.5, 6.],
            [7.6, 5.],
            [10.1, 6.],
            [12., 8.],
            [13.9, 6.],
            [16.4, 5.],
            [19.5, 6.],
            [21., 9.],
            [20., 12.5],
        ]),
        Icon::Shield => {
            outline(&[
                [12., 3.5],
                [20., 6.5],
                [19., 14.],
                [16., 18.],
                [12., 20.5],
                [8., 18.],
                [5., 14.],
                [4., 6.5],
            ]);
            path(&[[8.5, 12.], [11., 14.5], [16., 9.5]]);
        }
        Icon::ArrowUpRight => {
            path(&[[10., 5.], [19., 5.], [19., 14.]]);
            line([19., 5.], [5., 19.]);
        }
        Icon::ArrowLeft => {
            path(&[[11., 5.], [4., 12.], [11., 19.]]);
            line([4., 12.], [20., 12.]);
        }
        Icon::Eye | Icon::EyeOff => {
            outline(&[
                [2.5, 12.],
                [6., 8.5],
                [9.5, 7.],
                [14.5, 7.],
                [18., 8.5],
                [21.5, 12.],
                [18., 15.5],
                [14.5, 17.],
                [9.5, 17.],
                [6., 15.5],
            ]);
            ring([12., 12.], 2.4);
            if icon == Icon::EyeOff {
                line([4., 4.], [20., 20.]);
            }
        }
        Icon::Bell => {
            outline(&[
                [12., 4.],
                [15., 5.],
                [16.6, 8.],
                [16.6, 12.],
                [19.2, 16.],
                [4.8, 16.],
                [7.4, 12.],
                [7.4, 8.],
                [9., 5.],
            ]);
            path(&[[9.8, 19.], [12., 20.], [14.2, 19.]]);
        }
    }
}

/// Two mirrored open arcs with arrowheads tangent to clockwise motion.
/// Keeping a gap between arcs makes the icon legible at toolbar size.
fn sync_arrow(turn: f32) -> ([[f32; 2]; 17], [[f32; 2]; 3]) {
    const RADIUS: f32 = 7.7;
    const BASE: f32 = 3.8;
    const WING: f32 = 2.45;
    let start = 187.0_f32.to_radians() + turn;
    let end = 328.0_f32.to_radians() + turn;
    let arc = std::array::from_fn(|index| {
        let angle = start + (end - start) * index as f32 / 16.0;
        [12.0 + RADIUS * angle.cos(), 12.0 + RADIUS * angle.sin()]
    });
    let head = arc[16];
    let backward = [end.sin(), -end.cos()];
    let normal = [end.cos(), end.sin()];
    let tail = [head[0] + BASE * backward[0], head[1] + BASE * backward[1]];
    let wing = |side| {
        [
            tail[0] + WING * side * normal[0],
            tail[1] + WING * side * normal[1],
        ]
    };
    (arc, [wing(-1.0), head, wing(1.0)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_button_is_sized_and_labelled_in_the_accessibility_tree() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut full = context.run_ui(egui::RawInput::default(), |ui| {
            let enabled = icon_button(ui, Icon::Search, "Поиск", true);
            let disabled = icon_button(ui, Icon::Lock, "Только чтение", false);
            let (menu, _) = icon_menu_button(ui, Icon::More, "Действия", |popup| {
                popup.label("Проверка");
            });
            assert!(enabled.rect.width() >= 30.0 && enabled.rect.height() >= 30.0);
            assert!(enabled.enabled());
            assert!(!disabled.enabled());
            assert!(menu.enabled());
        });
        full.textures_delta.clear();
        let tree = full
            .platform_output
            .accesskit_update
            .expect("accesskit tree");
        for (label, disabled) in [
            ("Поиск", false),
            ("Только чтение", true),
            ("Действия", false),
        ] {
            let (_, node) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .expect("icon button has an accessible name");
            assert_eq!(node.role(), egui::accesskit::Role::Button);
            assert_eq!(node.is_disabled(), disabled);
        }
    }

    #[test]
    fn sync_arcs_are_opposed_and_arrows_follow_each_arc() {
        let (top, top_head) = sync_arrow(0.0);
        let (bottom, bottom_head) = sync_arrow(std::f32::consts::PI);
        for (arc, head) in [(top, top_head), (bottom, bottom_head)] {
            let end = arc[16];
            assert_eq!(end, head[1]);
            let delta = [end[0] - arc[15][0], end[1] - arc[15][1]];
            for wing in [head[0], head[2]] {
                let dot = (end[0] - wing[0]) * delta[0] + (end[1] - wing[1]) * delta[1];
                assert!(dot > 0.0, "arrow points back against the arc");
            }
        }
        assert!(top_head[1][0] > 12.0 && top_head[1][1] < 12.0);
        assert!(bottom_head[1][0] < 12.0 && bottom_head[1][1] > 12.0);
        for (a, b) in top.into_iter().zip(bottom) {
            assert!((a[0] + b[0] - 24.0).abs() < 0.001);
            assert!((a[1] + b[1] - 24.0).abs() < 0.001);
        }
    }

    #[test]
    fn icons_emit_vector_shapes_without_text_glyphs() {
        use Icon::*;
        let icons = [
            Calendar,
            Tasks,
            Sidebar,
            Search,
            Refresh,
            Settings,
            Plus,
            ChevronLeft,
            ChevronRight,
            ChevronDown,
            More,
            Lock,
            Star,
            StarFilled,
            Board,
            List,
            Close,
            Check,
            Mail,
            Clock,
            Info,
            ExternalLink,
            Copy,
            Heart,
            Shield,
            ArrowUpRight,
            ArrowLeft,
            Eye,
            EyeOff,
            Bell,
        ];
        for icon in icons {
            let context = egui::Context::default();
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                paint_icon(
                    ui.painter(),
                    Rect::from_min_size(egui::pos2(40., 40.), vec2(24., 24.)),
                    icon,
                    Color32::BLUE,
                );
            });
            output.textures_delta.clear();
            assert!(!output.shapes.is_empty(), "{icon:?} has no vector path");
            assert!(
                !output
                    .shapes
                    .iter()
                    .any(|entry| matches!(entry.shape, Shape::Text(_))),
                "{icon:?} produces a font glyph",
            );
        }
    }
}
