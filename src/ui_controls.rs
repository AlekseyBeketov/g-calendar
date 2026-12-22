//! Common controls for workspace modes, settings and sheets.
use crate::product_ui::UiPalette;
use crate::ui_icons::{Icon, paint_icon};
use crate::ui_typography::{TextRole, font, text};
use eframe::egui::{self, Color32};

/// Native app chrome for both normal and read-only launches. Egui uses
/// selection.stroke for the selected glyphs, not just for a focus outline.
pub(crate) fn visuals_for_theme(theme: egui::Theme) -> egui::Visuals {
    let palette = UiPalette::for_theme(theme);
    let mut visuals = match theme {
        egui::Theme::Light => egui::Visuals::light(),
        egui::Theme::Dark => egui::Visuals::dark(),
    };
    visuals.panel_fill = palette.canvas;
    visuals.window_fill = palette.surface;
    visuals.extreme_bg_color = palette.surface;
    visuals.faint_bg_color = palette.canvas;
    visuals.override_text_color = Some(palette.text_primary);
    visuals.selection.bg_fill = palette.primary_button_fill();
    visuals.selection.stroke.color = Color32::WHITE;
    visuals.text_cursor.stroke.color = palette.accent;

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_stroke = shell_divider(palette);
    for (state, strength, border, handle_alpha) in [
        (&mut widgets.inactive, 21, 32, 96),
        (&mut widgets.hovered, 36, 57, 132),
        (&mut widgets.active, 48, 86, 164),
        (&mut widgets.open, 40, 65, 132),
    ] {
        // ScrollArea uses the stronger background role for either axis. Keep
        // it translucent too: buttons use weak_bg_fill and calendar/settings
        // checkboxes paint their own unchanged selection color.
        state.bg_fill = blue_veil(palette, handle_alpha);
        state.weak_bg_fill = blue_veil(palette, strength);
        state.bg_stroke.color = blue_veil(palette, border);
        state.bg_stroke.width = 1.0;
    }
    visuals
}

/// Quiet separator shared with the Google account footer. The theme also
/// uses it for native title/side panels and ordinary egui separators.
pub(crate) fn shell_divider(palette: UiPalette) -> egui::Stroke {
    egui::Stroke::new(1.0, palette.divider)
}

/// Brand-blue, thin progress ring. Only the reserved slot is allocated, so
/// swapping a toolbar action for progress does not move adjacent controls.
pub(crate) fn busy_spinner(
    ui: &mut egui::Ui,
    palette: UiPalette,
    slot_size: f32,
    label: &str,
) -> egui::Response {
    const STROKE: f32 = 1.5;
    const POINT_COUNT: usize = 24;
    let (slot, response) =
        ui.allocate_exact_size(egui::Vec2::splat(slot_size), egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, label));
    if ui.is_rect_visible(slot) {
        let start = if ui.style().animation_time > 0.0 {
            ui.request_repaint_after(std::time::Duration::from_millis(16));
            ui.input(|input| (input.time * 0.78).rem_euclid(1.0) as f32 * std::f32::consts::TAU)
        } else {
            -std::f32::consts::FRAC_PI_2
        };
        let radius = (15.0_f32.min(slot_size) - STROKE) / 2.0;
        let points = (0..POINT_COUNT)
            .map(|index| {
                let progress = index as f32 / (POINT_COUNT - 1) as f32;
                let angle = start + progress * std::f32::consts::TAU * 0.72;
                let (sin, cos) = angle.sin_cos();
                slot.center() + egui::vec2(cos, sin) * radius
            })
            .collect();
        ui.painter_at(slot).add(egui::Shape::line(
            points,
            egui::Stroke::new(STROKE, palette.accent),
        ));
    }
    response
}

fn blue_veil(palette: UiPalette, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(
        palette.accent.r(),
        palette.accent.g(),
        palette.accent.b(),
        alpha,
    )
}

/// Translucent buttons retain blue ink, unlike solid text selection.
pub(crate) fn soft_button_fill(palette: UiPalette, emphasized: bool, hovered: bool) -> Color32 {
    blue_veil(
        palette,
        match (emphasized, hovered) {
            (true, true) => 56,
            (true, false) => 38,
            (false, true) => 36,
            (false, false) => 21,
        },
    )
}

#[derive(Clone, Copy)]
pub(crate) enum ActionStyle {
    Primary,
    Secondary,
    Neutral,
    Destructive,
}

pub(crate) fn action(
    ui: &mut egui::Ui,
    palette: UiPalette,
    label: &str,
    style: ActionStyle,
    enabled: bool,
) -> egui::Response {
    action_with_min_size(ui, palette, label, style, enabled, egui::Vec2::ZERO)
}

pub(crate) fn action_with_min_size(
    ui: &mut egui::Ui,
    palette: UiPalette,
    label: &str,
    style: ActionStyle,
    enabled: bool,
    min_size: egui::Vec2,
) -> egui::Response {
    let enabled = enabled && ui.is_enabled();
    let (fill, ink, stroke, width) = match style {
        ActionStyle::Primary => (
            soft_button_fill(palette, true, false),
            palette.accent,
            egui::Stroke::new(1.0, blue_veil(palette, 48)),
            84.0,
        ),
        ActionStyle::Secondary => (
            soft_button_fill(palette, false, false),
            palette.accent,
            egui::Stroke::new(1.0, blue_veil(palette, 32)),
            0.0,
        ),
        ActionStyle::Neutral => (
            Color32::WHITE,
            Color32::from_rgb(35, 44, 58),
            egui::Stroke::new(1.0, Color32::from_rgb(213, 221, 231)),
            0.0,
        ),
        ActionStyle::Destructive => (
            Color32::from_rgb(180, 35, 24),
            Color32::WHITE,
            egui::Stroke::NONE,
            76.0,
        ),
    };
    let (fill, ink, stroke) = if enabled {
        (fill, ink, stroke)
    } else {
        (
            palette.canvas,
            palette.text_secondary,
            egui::Stroke::new(1.0, palette.divider),
        )
    };
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(text(TextRole::Emphasis, label).color(ink))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(8)
            .min_size(egui::vec2(width, 30.0).max(min_size)),
    );
    pointing(response)
}

const SEGMENT_PADDING: f32 = 4.0;
const SEGMENT_GAP: f32 = 2.0;
const SEGMENT_HEIGHT: f32 = 26.0;

pub(crate) fn segmented_width<T>(ui: &egui::Ui, choices: &[(T, &str)]) -> f32 {
    choices
        .iter()
        .map(|&(_, label)| {
            ui.painter()
                .layout_no_wrap(label.to_owned(), font(TextRole::Meta), Color32::WHITE)
                .size()
                .x
                + 16.0
        })
        .sum::<f32>()
        + 2.0 * SEGMENT_PADDING
        + choices.len().saturating_sub(1) as f32 * SEGMENT_GAP
}

/// Select a value in a shared outer capsule. Each fixed hit rect is separate
/// from the painted capsule; moving the selection never moves hit targets.
pub(crate) fn sliding_segments<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    palette: UiPalette,
    choices: &[(T, &str)],
    current: T,
) -> Option<T> {
    let count = choices.len();
    let horizontal_chrome = 2.0 * SEGMENT_PADDING + count.saturating_sub(1) as f32 * SEGMENT_GAP;
    let preferred = segmented_width(ui, choices);
    let width = preferred.min(ui.available_width());
    if count == 0 || width <= horizontal_chrome {
        return None;
    }
    // Reserve geometry without registering an overlapping hover widget.
    // The enabled cells below own the hit targets and their pointer cursor.
    let (_, outer) = ui.allocate_space(egui::vec2(width, SEGMENT_HEIGHT + 2.0 * SEGMENT_PADDING));
    let painter = ui.painter_at(outer);
    painter.rect(
        outer,
        10.0,
        palette.canvas,
        egui::Stroke::new(1.0, palette.divider),
        egui::StrokeKind::Inside,
    );
    let scale = (width - horizontal_chrome) / (preferred - horizontal_chrome);
    let key = ui.make_persistent_id(id);
    let mut left = outer.left() + SEGMENT_PADDING;
    let mut activated = None;
    let mut cells = Vec::with_capacity(count);
    for &(value, label) in choices {
        let line =
            painter.layout_no_wrap(label.to_owned(), font(TextRole::Meta), palette.text_primary);
        let width = (line.size().x + 16.0) * scale;
        let cell = egui::Rect::from_min_size(
            egui::pos2(left, outer.top() + SEGMENT_PADDING),
            egui::vec2(width, SEGMENT_HEIGHT),
        );
        left += width + SEGMENT_GAP;
        let response = pointing(ui.interact(cell, key.with(cells.len()), egui::Sense::click()));
        if response.clicked() {
            activated = Some(value);
        }
        cells.push((value, label, cell, response));
    }
    let selected = activated.unwrap_or(current);
    if let Some((_, _, cell, _)) = cells.iter().find(|(value, _, _, _)| *value == selected) {
        let duration = ui.style().animation_time.clamp(0.0, 0.16);
        let available = (width - 2.0 * SEGMENT_PADDING).max(0.0);
        let moving_width = ui
            .ctx()
            .animate_value_with_time(key.with("width"), cell.width(), duration)
            .clamp(0.0, available);
        let offset = ui
            .ctx()
            .animate_value_with_time(key.with("offset"), cell.left() - outer.left(), duration)
            .clamp(
                SEGMENT_PADDING,
                (outer.width() - SEGMENT_PADDING - moving_width).max(SEGMENT_PADDING),
            );
        painter.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(outer.left() + offset, cell.top()),
                egui::vec2(moving_width, cell.height()),
            ),
            7.0,
            palette.selection,
        );
    }
    for (value, label, cell, response) in cells {
        let chosen = value == selected;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, response.enabled(), chosen, label)
        });
        if response.hovered() && !chosen {
            painter.rect_filled(cell, 7.0, palette.divider.gamma_multiply(0.25));
        }
        if response.has_focus() {
            painter.rect_stroke(
                cell,
                7.0,
                egui::Stroke::new(1.0, palette.accent),
                egui::StrokeKind::Inside,
            );
        }
        let ink = if chosen {
            palette.accent
        } else {
            palette.text_primary
        };
        let mut job = egui::text::LayoutJob::simple_format(
            label.to_owned(),
            egui::TextFormat::simple(font(TextRole::Meta), ink),
        );
        job.wrap.max_width = (cell.width() - 3.0).max(1.0);
        job.wrap.max_rows = 1;
        let line = painter.layout_job(job);
        painter
            .with_clip_rect(cell)
            .galley(cell.center() - line.size() / 2.0, line, ink);
    }
    activated.filter(|value| *value != current)
}

/// Styled task toolbar dropdown. The trigger retains a standard menu response,
/// including keyboard activation and click-away/Escape close.
pub(crate) fn toolbar_menu<R>(
    ui: &mut egui::Ui,
    palette: UiPalette,
    icon: Icon,
    label: &str,
    panel_width: f32,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> (egui::Response, Option<egui::InnerResponse<R>>) {
    // A long board name must leave room for the trailing action, instead
    // of expanding the toolbar or stealing its controls.
    let mut job = egui::text::LayoutJob::simple_format(
        label.to_owned(),
        egui::TextFormat::simple(font(TextRole::Emphasis), palette.text_primary),
    );
    job.wrap.max_width = (ui.available_width() - 53.0).clamp(20.0, 174.0);
    job.wrap.max_rows = 1;
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 53.0, 32.0),
        egui::Sense::click(),
    );
    let response = pointing(response);
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), label));
    let menu = egui::Popup::menu(&response);
    let is_active = response.clicked() || egui::Popup::is_id_open(ui.ctx(), menu.get_id());
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        8.0,
        if is_active || response.hovered() {
            palette.selection
        } else {
            palette.surface
        },
        egui::Stroke::new(
            1.0,
            if response.has_focus() {
                palette.accent
            } else {
                palette.divider
            },
        ),
        egui::StrokeKind::Inside,
    );
    paint_icon(
        &painter,
        egui::Rect::from_center_size(
            rect.left_center() + egui::vec2(16.0, 0.0),
            egui::Vec2::splat(15.0),
        ),
        icon,
        palette.accent,
    );
    paint_icon(
        &painter,
        egui::Rect::from_center_size(
            rect.right_center() - egui::vec2(14.0, 0.0),
            egui::Vec2::splat(12.0),
        ),
        Icon::ChevronDown,
        palette.text_secondary,
    );
    painter.galley(
        egui::pos2(rect.left() + 30.0, rect.center().y - galley.size().y / 2.0),
        galley,
        palette.text_primary,
    );
    let inner = action_popup(&response, palette, panel_width, contents);
    (response, inner)
}

pub(crate) fn action_popup<R>(
    response: &egui::Response,
    palette: UiPalette,
    panel_width: f32,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<egui::InnerResponse<R>> {
    egui::Popup::menu(response)
        .width(panel_width)
        .gap(5.0)
        .frame(
            egui::Frame::new()
                .fill(palette.surface)
                .stroke(egui::Stroke::new(1.0, palette.divider))
                .corner_radius(10)
                .inner_margin(egui::Margin::same(7))
                .shadow(egui::Shadow {
                    offset: [0, 3],
                    blur: 12,
                    spread: 0,
                    color: Color32::from_black_alpha(35),
                }),
        )
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.style_mut().interaction.selectable_labels = false;
            contents(ui)
        })
}

const MENU_ROW_INSET: f32 = 9.0;
const MENU_ICON_GUTTER: f32 = 22.0;

pub(crate) fn menu_heading(ui: &mut egui::Ui, palette: UiPalette, label: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(MENU_ROW_INSET);
        ui.add(
            egui::Label::new(text(TextRole::Emphasis, label).color(palette.text_secondary))
                .selectable(false),
        );
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuActionTone {
    Normal,
    Destructive,
}

pub(crate) fn menu_choice(
    ui: &mut egui::Ui,
    palette: UiPalette,
    label: &str,
    selected: bool,
) -> egui::Response {
    menu_row(
        ui,
        palette,
        label,
        None,
        MenuActionTone::Normal,
        selected,
        true,
    )
}

/// An action row and its icon are one keyboard/pointer target. A destructive
/// action uses a muted red tint; the actual confirmation remains separate.
pub(crate) fn menu_action(
    ui: &mut egui::Ui,
    palette: UiPalette,
    icon: Icon,
    label: &str,
    enabled: bool,
    tone: MenuActionTone,
) -> egui::Response {
    menu_row(ui, palette, label, Some(icon), tone, false, enabled)
}

fn menu_row(
    ui: &mut egui::Ui,
    palette: UiPalette,
    label: &str,
    icon: Option<Icon>,
    tone: MenuActionTone,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let enabled = enabled && ui.is_enabled();
    let destructive = tone == MenuActionTone::Destructive;
    let ink = if !enabled {
        palette.text_secondary
    } else if destructive {
        palette.overdue
    } else if selected {
        palette.accent
    } else {
        palette.text_primary
    };
    let width = ui.available_width().max(46.0);
    let text_offset = MENU_ROW_INSET
        + if icon.is_some() {
            MENU_ICON_GUTTER
        } else {
            0.0
        };
    let mut job = egui::text::LayoutJob::simple_format(
        label.to_owned(),
        egui::TextFormat::simple(font(TextRole::Body), ink),
    );
    job.wrap.max_width =
        (width - text_offset - if selected { 27.0 } else { MENU_ROW_INSET }).max(1.0);
    job.wrap.max_rows = 1;
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, 30.0),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let response = if enabled {
        pointing(response)
    } else {
        response
    };
    let painter = ui.painter_at(rect);
    if selected || destructive || (response.hovered() && enabled) {
        let fill = if destructive && enabled {
            palette
                .overdue
                .gamma_multiply(if response.hovered() { 0.21 } else { 0.11 })
        } else if selected {
            palette.selection
        } else {
            palette.canvas
        };
        painter.rect_filled(rect, 7.0, fill);
    }
    if response.has_focus() {
        painter.rect_stroke(
            rect,
            7.0,
            egui::Stroke::new(
                1.0,
                if destructive {
                    palette.overdue
                } else {
                    palette.accent
                },
            ),
            egui::StrokeKind::Inside,
        );
    }
    if let Some(icon) = icon {
        paint_icon(
            &painter,
            egui::Rect::from_center_size(
                rect.left_center() + egui::vec2(MENU_ROW_INSET + 7.0, 0.0),
                egui::Vec2::splat(15.0),
            ),
            icon,
            ink,
        );
    }
    painter.galley(
        egui::pos2(
            rect.left() + text_offset,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        ink,
    );
    if selected {
        paint_icon(
            &painter,
            egui::Rect::from_center_size(
                rect.right_center() - egui::vec2(14.0, 0.0),
                egui::Vec2::splat(14.0),
            ),
            Icon::Check,
            palette.accent,
        );
    }
    response.widget_info(|| {
        if icon.is_some() {
            egui::WidgetInfo::labeled(egui::Role::Button, enabled, label)
        } else {
            egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, label)
        }
    });
    response
}

pub(crate) fn checkbox(
    ui: &mut egui::Ui,
    palette: UiPalette,
    checked: &mut bool,
    label: &str,
    enabled: bool,
) -> egui::Response {
    marked_choice(ui, palette, checked, label, enabled, false)
}

pub(crate) fn radio_value<T: PartialEq>(
    ui: &mut egui::Ui,
    palette: UiPalette,
    current: &mut T,
    value: T,
    label: &str,
    enabled: bool,
) -> egui::Response {
    let mut selected = *current == value;
    let response = marked_choice(ui, palette, &mut selected, label, enabled, true);
    if response.changed() {
        *current = value;
    }
    response
}

fn marked_choice(
    ui: &mut egui::Ui,
    palette: UiPalette,
    checked: &mut bool,
    label: &str,
    enabled: bool,
    radio: bool,
) -> egui::Response {
    let enabled = enabled && ui.is_enabled();
    let ink = if enabled {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let painter = ui.painter();
    let mut layout = egui::text::LayoutJob::simple_format(
        label.to_owned(),
        egui::TextFormat::simple(font(TextRole::Body), ink),
    );
    layout.wrap.max_width = (ui.available_width() - 24.0).max(15.0);
    // A row of alternative values should wrap between choices, never
    // stack single letters inside the remaining pixels of that row.
    if ui.layout().is_horizontal() {
        layout.wrap.max_width = f32::INFINITY;
    }
    let galley = painter.layout_job(layout);
    let (rect, mut response) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 25.0, (galley.size().y + 6.0).max(24.0)),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    if enabled && response.clicked() && (!radio || !*checked) {
        *checked = !*checked;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            if radio {
                egui::Role::RadioButton
            } else {
                egui::Role::CheckBox
            },
            enabled,
            *checked,
            label,
        )
    });
    let painter = ui.painter_at(rect);
    if response.hovered() && enabled {
        painter.rect_filled(rect, 5.0, palette.canvas);
    }
    if response.has_focus() {
        painter.rect_stroke(
            rect,
            5.0,
            egui::Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    let mark = egui::Rect::from_center_size(
        rect.left_center() + egui::vec2(8.0, 0.0),
        egui::vec2(14.0, 14.0),
    );
    if radio {
        let border = if enabled && *checked {
            palette.primary_button_fill()
        } else {
            palette.text_secondary
        };
        painter.circle(
            mark.center(),
            6.5,
            palette.surface,
            egui::Stroke::new(1.0, border),
        );
        if *checked {
            painter.circle_filled(mark.center(), 3.4, border);
        }
    } else {
        paint_checkbox(&painter, mark, palette, *checked, enabled);
    }
    painter.galley(
        egui::pos2(rect.left() + 21.0, rect.center().y - galley.size().y / 2.0),
        galley,
        ink,
    );
    if enabled {
        pointing(response)
    } else {
        response
    }
}

pub(crate) fn paint_checkbox(
    painter: &egui::Painter,
    rect: egui::Rect,
    palette: UiPalette,
    checked: bool,
    enabled: bool,
) {
    let active = palette.primary_button_fill();
    let (fill, border, mark) = match (enabled, checked) {
        (true, true) => (active, active, Color32::WHITE),
        (false, true) => (
            palette.canvas,
            palette.text_secondary,
            palette.text_secondary,
        ),
        (true, false) => (
            palette.surface,
            palette.text_secondary,
            Color32::TRANSPARENT,
        ),
        (false, false) => (palette.canvas, palette.divider, Color32::TRANSPARENT),
    };
    painter.rect(
        rect,
        3.0,
        fill,
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    if checked {
        paint_icon(painter, rect.expand(1.0), Icon::Check, mark);
    }
}

pub(crate) fn pointing(response: egui::Response) -> egui::Response {
    if response.enabled() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_scrollbars_paint_soft_brand_blue_and_strengthen_on_hover_and_drag() {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            crate::ui_typography::install(&context);
            context.set_visuals_of(theme, visuals_for_theme(theme));
            context.set_theme(match theme {
                egui::Theme::Light => egui::ThemePreference::Light,
                egui::Theme::Dark => egui::ThemePreference::Dark,
            });
            let palette = UiPalette::for_theme(theme);
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(430.0, 320.0));
            let render = |events| {
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        assert!(!ui.spacing().scroll.foreground_color);
                        ui.spacing_mut().scroll.floating = false;
                        egui::ScrollArea::both()
                            .max_width(330.0)
                            .max_height(240.0)
                            .auto_shrink(false)
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                            )
                            .show(ui, |ui| {
                                ui.allocate_space(egui::vec2(720.0, 620.0));
                            });
                    },
                );
                output.textures_delta.clear();
                output
            };
            let handles = |output: &egui::FullOutput, fill: Color32| {
                output
                    .shapes
                    .iter()
                    .filter_map(|entry| match &entry.shape {
                        egui::Shape::Rect(rect)
                            if rect.fill == fill
                                && rect.rect.size().min_elem() < 15.0
                                && rect.rect.size().max_elem() > 25.0 =>
                        {
                            Some(rect.rect)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            render(Vec::new());
            let rest_fill = blue_veil(palette, 96);
            let hover_fill = blue_veil(palette, 132);
            let drag_fill = blue_veil(palette, 164);
            let idle_frame = render(Vec::new());
            assert!(handles(&idle_frame, palette.accent).is_empty());
            let rest = handles(&idle_frame, rest_fill);
            let horizontal = rest
                .iter()
                .find(|rect| rect.width() > rect.height())
                .expect("blue horizontal scroller");
            assert!(
                rest.iter().any(|rect| rect.height() > rect.width()),
                "blue vertical scroller"
            );
            let handle = horizontal.center();
            let hovered = render(vec![egui::Event::PointerMoved(handle)]);
            assert_eq!(handles(&hovered, hover_fill), vec![*horizontal]);
            assert_eq!(handles(&hovered, rest_fill).len(), 1);
            let reached = handle + egui::vec2(42.0, 0.0);
            let held = render(vec![
                egui::Event::PointerMoved(handle),
                egui::Event::PointerButton {
                    pos: handle,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
            assert_eq!(handles(&held, drag_fill), vec![*horizontal]);
            assert_eq!(handles(&held, rest_fill).len(), 1);
            let dragged = handles(&render(vec![egui::Event::PointerMoved(reached)]), drag_fill);
            let moving = dragged
                .iter()
                .find(|rect| rect.width() > rect.height())
                .expect("dragged handle stays blue");
            assert!(moving.left() > horizontal.left() + 15.0);
        }
    }

    #[test]
    fn floating_scrollbars_hide_at_rest_and_reappear_on_edge_hover_or_wheel() {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            crate::ui_typography::install(&context);
            context.set_visuals_of(theme, visuals_for_theme(theme));
            context.set_theme(match theme {
                egui::Theme::Light => egui::ThemePreference::Light,
                egui::Theme::Dark => egui::ThemePreference::Dark,
            });
            let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(430.0, 320.0));
            let bounds = std::cell::Cell::new(egui::Rect::NOTHING);
            let offset = std::cell::Cell::new(egui::Vec2::ZERO);
            let render = |time, events| {
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        ui.style_mut().animation_time = 0.0;
                        let area = egui::ScrollArea::both()
                            .max_width(330.0)
                            .max_height(240.0)
                            .auto_shrink(false)
                            .show(ui, |ui| {
                                ui.allocate_space(egui::vec2(720.0, 620.0));
                            });
                        bounds.set(area.inner_rect);
                        offset.set(area.state.clamped_offset());
                    },
                );
                output.textures_delta.clear();
                output
            };
            let handles = |output: &egui::FullOutput| {
                output
                    .shapes
                    .iter()
                    .filter_map(|entry| match &entry.shape {
                        egui::Shape::Rect(rect)
                            if rect.fill.a() > 0
                                && rect.fill.b() > rect.fill.r()
                                && rect.rect.size().min_elem() < 15.0
                                && rect.rect.size().max_elem() > 25.0 =>
                        {
                            Some(rect.rect)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            render(0.0, Vec::new());
            let center = bounds.get().center();
            assert!(handles(&render(0.01, vec![egui::Event::PointerMoved(center)])).is_empty());
            let horizontal = egui::pos2(bounds.get().left() + 40.0, bounds.get().bottom() - 3.0);
            let hover = render(0.02, vec![egui::Event::PointerMoved(horizontal)]);
            assert!(
                handles(&hover)
                    .iter()
                    .any(|rect| rect.width() > rect.height())
            );
            render(
                0.03,
                vec![egui::Event::PointerButton {
                    pos: horizontal,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            let moved = horizontal + egui::vec2(70.0, 0.0);
            let drag = render(0.04, vec![egui::Event::PointerMoved(moved)]);
            assert!(
                handles(&drag)
                    .iter()
                    .any(|rect| rect.width() > rect.height())
            );
            let dragged_x = offset.get().x;
            assert!(dragged_x > 25.0);
            render(
                0.05,
                vec![egui::Event::PointerButton {
                    pos: moved,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            let wheel = render(
                0.06,
                vec![
                    egui::Event::PointerMoved(center),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -180.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            assert!(
                handles(&wheel)
                    .iter()
                    .any(|rect| rect.height() > rect.width())
            );
            assert!(offset.get().y > 5.0);
            for step in 1..=90 {
                render(0.06 + f64::from(step) / 60.0, Vec::new());
            }
            assert!(handles(&render(1.6, Vec::new())).is_empty());
            assert_eq!(offset.get().x, dragged_x);
        }
    }

    #[test]
    fn native_feedback_selection_recolors_the_actual_glyphs_in_both_themes() {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            crate::ui_typography::install(&context);
            context.set_visuals_of(theme, visuals_for_theme(theme));
            context.set_theme(match theme {
                egui::Theme::Light => egui::ThemePreference::Light,
                egui::Theme::Dark => egui::ThemePreference::Dark,
            });
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 130.0));
            let bounds = std::cell::Cell::new(egui::Rect::NOTHING);
            let label = "Проверка результата после изменения";
            let draw = |events| {
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| bounds.set(ui.label(label).rect),
                );
                output.textures_delta.clear();
                output
            };
            draw(Vec::new());
            draw(Vec::new());
            let bounds = bounds.get();
            let from = bounds.left_center() + egui::vec2(1.0, 0.0);
            let to = bounds.right_center() - egui::vec2(1.0, 0.0);
            let event = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            draw(vec![egui::Event::PointerMoved(from), event(from, true)]);
            let selected = draw(vec![egui::Event::PointerMoved(to), event(to, false)]);
            let palette = UiPalette::for_theme(theme);
            let galley = selected
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => Some(&text.galley),
                    _ => None,
                })
                .expect("painted native-style feedback label");
            let vertices: Vec<_> = galley
                .rows
                .iter()
                .flat_map(|placed| &placed.row.visuals.mesh.vertices)
                .map(|vertex| vertex.color)
                .collect();
            assert!(
                vertices.contains(&palette.primary_button_fill()),
                "selection backdrop in {theme:?}"
            );
            assert!(
                vertices.contains(&Color32::WHITE),
                "selected glyph color in {theme:?}"
            );
        }
    }

    #[test]
    fn enabled_period_arrow_paints_blue_surface_and_glyph_but_disabled_one_is_inert() {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            context.set_visuals_of(theme, visuals_for_theme(theme));
            context.set_theme(match theme {
                egui::Theme::Light => egui::ThemePreference::Light,
                egui::Theme::Dark => egui::ThemePreference::Dark,
            });
            let palette = UiPalette::for_theme(theme);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(280.0, 100.0));
            let active = std::cell::Cell::new(egui::Rect::NOTHING);
            let inactive = std::cell::Cell::new(egui::Rect::NOTHING);
            let draw = |events| {
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        ui.horizontal(|ui| {
                            let back = crate::ui_icons::icon_button(
                                ui,
                                Icon::ChevronLeft,
                                "Предыдущий период",
                                true,
                            );
                            let unavailable = crate::ui_icons::icon_button(
                                ui,
                                Icon::ChevronRight,
                                "Следующий период",
                                false,
                            );
                            active.set(back.rect);
                            inactive.set(unavailable.rect);
                            assert!(!unavailable.enabled() && !unavailable.clicked());
                        });
                    },
                );
                output.textures_delta.clear();
                output
            };
            draw(Vec::new());
            let idle = draw(Vec::new());
            let fill = blue_veil(palette, 21);
            assert!(idle.shapes.iter().any(|entry| matches!(&entry.shape,
                egui::Shape::Rect(shape) if shape.rect.contains(active.get().center()) && shape.fill == fill
            )), "enabled arrow has subtle blue fill in {theme:?}");
            assert!(idle.shapes.iter().any(|entry| matches!(&entry.shape,
                egui::Shape::Path(shape) if shape.points.iter().all(|pos| active.get().contains(*pos))
                    && matches!(shape.stroke.color, egui::epaint::ColorMode::Solid(color) if color == palette.accent)
            )), "enabled arrow uses accent ink in {theme:?}");
            let inactive = inactive.get().center();
            let hover = draw(vec![egui::Event::PointerMoved(inactive)]);
            assert_eq!(hover.platform_output.cursor_icon, egui::CursorIcon::Default);
            draw(vec![
                egui::Event::PointerButton {
                    pos: inactive,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: inactive,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
    }

    #[test]
    fn capsule_animates_inside_the_group_and_respects_disabled_animation() {
        let context = egui::Context::default();
        crate::ui_typography::install(&context);
        let palette = UiPalette::for_theme(egui::Theme::Light);
        let choices = [(0, "День"), (1, "Неделя"), (2, "Месяц")];
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(330.0, 130.0));
        let render = |time, current, duration| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(viewport),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    ui.style_mut().animation_time = duration;
                    assert!(
                        sliding_segments(ui, "test group", palette, &choices, current).is_none()
                    );
                },
            );
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(rect) if rect.fill == palette.selection => Some(rect.rect),
                    _ => None,
                })
                .expect("one visible selected capsule")
        };
        let then = render(0.0, 0, 0.16);
        render(1.0, 2, 0.16);
        let mid = render(1.07, 2, 0.16);
        let end = render(1.3, 2, 0.16);
        assert!(then.left() < mid.left() && mid.left() < end.left());
        assert!(viewport.contains_rect(mid));
        let instant = render(1.31, 0, 0.0);
        assert_eq!(instant, then);
    }
}
