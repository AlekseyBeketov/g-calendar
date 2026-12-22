//! Shared centered modal treatment for workspace forms and confirmations.

use crate::product_ui::UiPalette;
use crate::ui_controls::{self, ActionStyle};
use crate::ui_icons::Icon;
use crate::ui_typography::{TextRole, font, text};
use eframe::egui;

pub(crate) const ACTION_HEIGHT: f32 = 36.0;

pub(crate) struct DialogLayout {
    body_id: egui::Id,
    max_body_height: f32,
}

impl DialogLayout {
    pub(crate) fn body<R>(&self, ui: &mut egui::Ui, render: impl FnOnce(&mut egui::Ui) -> R) -> R {
        egui::ScrollArea::vertical()
            .id_salt(self.body_id)
            .max_height(self.max_body_height)
            .auto_shrink([false, true])
            .show(ui, render)
            .inner
    }

    pub(crate) fn footer<R>(
        &self,
        ui: &mut egui::Ui,
        render: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        ui.add_space(14.0);
        ui.separator();
        ui.add_space(9.0);
        ui.with_layout(
            egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                render(ui)
            },
        )
        .inner
    }

    pub(crate) fn split_footer<L, R>(
        &self,
        ui: &mut egui::Ui,
        action: impl FnOnce(&mut egui::Ui) -> L,
        dismiss: impl FnOnce(&mut egui::Ui) -> R,
    ) -> (L, R) {
        self.footer(ui, |ui| action_row(ui, action, dismiss))
    }
}

pub(crate) fn action_row<L, R>(
    ui: &mut egui::Ui,
    action: impl FnOnce(&mut egui::Ui) -> L,
    dismiss: impl FnOnce(&mut egui::Ui) -> R,
) -> (L, R) {
    let action = action(ui);
    let dismiss = ui
        .with_layout(egui::Layout::right_to_left(egui::Align::Center), dismiss)
        .inner;
    (action, dismiss)
}

pub(crate) fn styled_modal(
    ctx: &egui::Context,
    id: egui::Id,
    area: egui::Area,
    margins: egui::Margin,
) -> egui::Modal {
    let palette = UiPalette::for_theme(ctx.theme());
    egui::Modal::new(id)
        // The Area's constraint is also its painter clip, including egui's
        // backdrop. Inset the *dialog* through its dimensions, never the Area.
        .area(area.constrain_to(ctx.content_rect()).fade_in(false))
        .backdrop_color(egui::Color32::from_black_alpha(65))
        .frame(
            egui::Frame::new()
                .fill(palette.surface)
                .stroke(egui::Stroke::new(1.0, palette.divider))
                .corner_radius(17)
                .inner_margin(margins)
                .shadow(egui::Shadow {
                    offset: [0, 4],
                    blur: 20,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(50),
                }),
        )
}

pub(crate) fn show<R>(
    ctx: &egui::Context,
    id: &'static str,
    title: &str,
    width: f32,
    render: impl FnOnce(&mut egui::Ui, &DialogLayout) -> R,
) -> egui::ModalResponse<R> {
    let viewport = ctx.content_rect();
    let palette = UiPalette::for_theme(ctx.theme());
    let id = egui::Id::unique(id);
    let inset = if viewport.width() < 360.0 { 14 } else { 22 };
    let content_width = width.min((viewport.width() - 2.0 * f32::from(inset) - 24.0).max(0.0));
    // Reserve room for the title and two footer rows down to the app's
    // minimum viewport. Only the body scrolls when content grows.
    let layout = DialogLayout {
        body_id: id.with("scroll-body"),
        max_body_height: (viewport.height() - 2.0 * f32::from(inset) - 126.0).max(0.0),
    };
    styled_modal(
        ctx,
        id,
        egui::Modal::default_area(id).default_width(content_width),
        egui::Margin::same(inset),
    )
    .show(ctx, |ui| {
        ui.set_width(content_width);
        ui.label(text(TextRole::Title, title).color(palette.text_primary));
        ui.add_space(8.0);
        render(ui, &layout)
    })
}

pub(crate) fn button(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    action(ui, label, ActionStyle::Secondary, enabled)
}

pub(crate) fn primary_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    action(ui, label, ActionStyle::Primary, enabled)
}

pub(crate) fn dismiss_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    action(ui, label, ActionStyle::Neutral, enabled)
}

pub(crate) fn destructive_button(
    ui: &mut egui::Ui,
    label: &'static str,
    enabled: bool,
) -> egui::Response {
    action(ui, label, ActionStyle::Destructive, enabled)
}

fn action(ui: &mut egui::Ui, label: &str, style: ActionStyle, enabled: bool) -> egui::Response {
    let palette = UiPalette::for_theme(ui.ctx().theme());
    let width = action_width(ui, label);
    ui_controls::action_with_min_size(
        ui,
        palette,
        label,
        style,
        enabled,
        egui::vec2(width, ACTION_HEIGHT),
    )
}

pub(crate) fn action_width(ui: &egui::Ui, label: &str) -> f32 {
    let width = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            font(TextRole::Emphasis),
            egui::Color32::WHITE,
        )
        .size()
        .x;
    (width + 28.0).max(88.0)
}

pub(crate) fn selector(
    ui: &mut egui::Ui,
    label: &str,
    icon: Icon,
    value: &str,
    enabled: bool,
    choices: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let palette = UiPalette::for_theme(ui.ctx().theme());
    let caption = ui.label(text(TextRole::Section, label).color(palette.text_primary));
    ui.add_enabled_ui(enabled, |ui| {
        let panel_width = ui.available_width().clamp(140.0, 340.0);
        let (response, _) =
            ui_controls::toolbar_menu(ui, palette, icon, value, panel_width, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(190.0)
                    .auto_shrink([false, true])
                    .show(ui, choices);
            });
        response.labelled_by(caption.id)
    })
    .inner
}

pub(crate) fn text_field(value: &mut String, palette: UiPalette) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(value)
        .background_color(palette.canvas)
        .margin(egui::Margin::symmetric(8, 5))
}

pub(crate) fn title_field(value: &mut String, palette: UiPalette) -> egui::TextEdit<'_> {
    // Let the form handle Return from this input only. Don't infer a submit
    // from lost focus (which can also come from clicking another control).
    text_field(value, palette).return_key(None)
}

pub(crate) fn submit_from_title(
    ui: &mut egui::Ui,
    title: &egui::Response,
    autofocus_on_open: &mut bool,
) -> bool {
    if std::mem::take(autofocus_on_open) {
        title.request_focus();
        return false;
    }
    title.enabled()
        && title.has_focus()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
}

pub(crate) fn escape_requested<T>(response: &egui::ModalResponse<T>) -> bool {
    !response.backdrop_response.clicked() && response.should_close()
}

pub(crate) fn confirm_delete(
    ctx: &egui::Context,
    id: &'static str,
    title: &str,
    description: impl Into<String>,
    label: &'static str,
    enabled: bool,
) -> (bool, bool, egui::Rect) {
    let response = show(ctx, id, title, 370.0, |ui, layout| {
        layout.body(ui, |ui| {
            ui.label(text(TextRole::Body, description));
        });
        let (confirm, cancel) = layout.split_footer(
            ui,
            |ui| destructive_button(ui, label, enabled),
            |ui| dismiss_button(ui, "Отмена", true),
        );
        (confirm.clicked(), cancel.clicked(), confirm.rect)
    });
    (
        response.inner.0,
        response.inner.1 || response.should_close(),
        response.inner.2,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame<R>(
        context: &egui::Context,
        viewport: egui::Rect,
        events: Vec<egui::Event>,
        mut render: impl FnMut() -> R,
    ) -> R {
        let mut result = None;
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                events,
                ..Default::default()
            },
            |_| {
                result = Some(render());
            },
        );
        output.textures_delta.clear();
        result.expect("modal rendered")
    }

    #[test]
    fn delete_confirmation_paints_red_action_and_white_cancel_in_both_themes() {
        use egui::{Color32, Pos2, RawInput, Rect, Shape, vec2};
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            context.set_theme(theme);
            crate::ui_typography::install(&context);
            let viewport = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 360.0));
            let render = || {
                let mut output = context.run_ui(
                    RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |_| {
                        confirm_delete(
                            &context,
                            "delete-colors",
                            "Удалить список?",
                            "Действие необратимо.",
                            "Удалить",
                            true,
                        );
                    },
                );
                output.textures_delta.clear();
                output
            };
            let _ = render();
            let output = render();
            let button = |fill| {
                output
                    .shapes
                    .iter()
                    .find_map(|clipped| match &clipped.shape {
                        Shape::Rect(rect)
                            if rect.fill == fill
                                && (rect.rect.height() - ACTION_HEIGHT).abs() < 2.0 =>
                        {
                            Some(rect.rect)
                        }
                        _ => None,
                    })
                    .expect("footer button uses intended fill")
            };
            let delete = button(Color32::from_rgb(180, 35, 24));
            let cancel = button(Color32::WHITE);
            assert!(
                delete.center().x < viewport.center().x && cancel.center().x > viewport.center().x
            );
        }
    }

    #[test]
    fn tall_modal_is_centered_and_footer_is_clickable_in_small_window() {
        let context = egui::Context::default();
        crate::ui_typography::install(&context);
        let viewport = egui::Rect::from_min_size(egui::pos2(14.0, 27.0), egui::vec2(342.0, 360.0));
        let render = || {
            let dialog = show(
                &context,
                "editor-regression",
                "Длинная форма",
                460.0,
                |ui, layout| {
                    layout.body(ui, |ui| {
                        for i in 0..50 {
                            ui.label(format!("Поле {i} с длинным пользовательским содержимым"));
                        }
                    });
                    let (save, cancel) = layout.split_footer(
                        ui,
                        |ui| primary_button(ui, "Сохранить", true),
                        |ui| dismiss_button(ui, "Отмена", true),
                    );
                    (save.rect, cancel.rect, save.clicked())
                },
            );
            (dialog.response.rect, dialog.inner)
        };
        frame(&context, viewport, vec![], render);
        let (outer, (button, cancel, clicked)) = frame(&context, viewport, vec![], render);
        assert!(!clicked);
        assert!(
            viewport.contains_rect(outer),
            "{outer:?} outside {viewport:?}"
        );
        assert!(
            (outer.center() - viewport.center()).length() <= 2.0,
            "{outer:?}"
        );
        assert!(viewport.contains_rect(button));
        assert!(viewport.contains_rect(cancel));
        assert!(button.right() < outer.center().x && cancel.left() > outer.center().x);
        assert_eq!(button.height(), ACTION_HEIGHT);
        assert_eq!(cancel.height(), ACTION_HEIGHT);
        assert!((button.width() - 88.0).abs() <= 14.0);
        assert!(cancel.width() >= 88.0);
        assert_eq!(button.center().y, cancel.center().y);
        let cursor = button.center();
        let event = |pressed| egui::Event::PointerButton {
            pos: cursor,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (_, (_, _, clicked)) = frame(
            &context,
            viewport,
            vec![egui::Event::PointerMoved(cursor), event(true), event(false)],
            render,
        );
        assert!(clicked, "fixed footer receives pointer immediately");
    }

    #[test]
    fn one_full_viewport_backdrop_is_painted_in_light_and_dark() {
        let viewport = egui::Rect::from_min_size(egui::pos2(14.0, 27.0), egui::vec2(342.0, 360.0));
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            context.set_theme(theme);
            crate::ui_typography::install(&context);
            let render = || {
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |_| {
                        show(
                            &context,
                            "one-backdrop",
                            "Редактор",
                            280.0,
                            |ui, layout| layout.body(ui, |ui| ui.label("Текст")),
                        );
                    },
                );
                output.textures_delta.clear();
                output
            };
            let _ = render();
            let output = render();
            let backdrops: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(rect) if rect.fill == egui::Color32::from_black_alpha(65) => {
                        Some(rect.rect.intersect(clipped.clip_rect))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(backdrops, [viewport], "{theme:?}");
        }
    }

    #[test]
    fn narrow_modal_selector_opens_and_chooses_in_both_themes() {
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(342.0, 360.0));
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let context = egui::Context::default();
            context.set_theme(theme);
            crate::ui_typography::install(&context);
            let mut selected = false;
            let mut render = || {
                let mut option = None;
                let current = if selected {
                    "Личные планы"
                } else {
                    "Работа"
                };
                let dialog = show(
                    &context,
                    "select-test",
                    "Новое событие",
                    460.0,
                    |ui, layout| {
                        layout.body(ui, |ui| {
                            selector(
                                ui,
                                "Календарь",
                                Icon::Calendar,
                                current,
                                true,
                                |ui| {
                                    let palette = UiPalette::for_theme(theme);
                                    ui_controls::menu_choice(ui, palette, "Работа", !selected);
                                    let choice = ui_controls::menu_choice(
                                        ui,
                                        palette,
                                        "Личные планы",
                                        selected,
                                    );
                                    option = Some(choice.rect);
                                    if choice.clicked() {
                                        selected = true;
                                        ui.close();
                                    }
                                },
                            )
                            .rect
                        })
                    },
                );
                (dialog.inner, option, selected)
            };
            let mut run = |events| frame(&context, viewport, events, &mut render);
            let click = |pos, pressed| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            run(vec![]);
            let (selector_rect, _, _) = run(vec![]);
            run(click(selector_rect.center(), true));
            run(click(selector_rect.center(), false));
            let (_, option, selected_before_click) = run(vec![]);
            let option = option.expect("popup remains open");
            assert!(viewport.contains_rect(option), "{theme:?}: {option:?}");
            assert!(!selected_before_click);
            run(click(option.center(), true));
            assert!(run(click(option.center(), false)).2, "{theme:?}");
            assert!(run(vec![]).1.is_none(), "option closes popup");
        }
    }

    #[test]
    fn escape_cancels_but_backdrop_does_not_discard_a_draft() {
        let context = egui::Context::default();
        crate::ui_typography::install(&context);
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480.0, 440.0));
        let render = || {
            let dialog = show(
                &context,
                "editor-escape",
                "Редактор",
                280.0,
                |ui, layout| {
                    layout.body(ui, |ui| ui.label("draft"));
                    layout.footer(ui, |ui| primary_button(ui, "Сохранить", true));
                },
            );
            escape_requested(&dialog)
        };
        frame(&context, viewport, vec![], render);
        frame(&context, viewport, vec![], render);
        let cursor = egui::pos2(2.0, 2.0);
        let pointer = |pressed| egui::Event::PointerButton {
            pos: cursor,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(!frame(
            &context,
            viewport,
            vec![
                egui::Event::PointerMoved(cursor),
                pointer(true),
                pointer(false)
            ],
            render,
        ));
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(frame(&context, viewport, vec![escape], render));
    }
}
