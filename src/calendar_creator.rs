//! A transport-agnostic calendar creation sheet. Only the app shell submits it.

use crate::google_mutations::CalendarDraft;
use crate::product_ui::{ProductIntent, UiPalette};
use crate::ui_dialog;
use crate::ui_typography::{TextRole, font, text};
use eframe::egui;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CreationPhase {
    #[default]
    Editing,
    Saving,
    Verifying,
}

#[derive(Default)]
pub(crate) struct CalendarCreator {
    open: bool,
    title: String,
    phase: CreationPhase,
    needs_focus: bool,
    error: Option<String>,
}

impl std::fmt::Debug for CalendarCreator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CalendarCreator")
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl CalendarCreator {
    pub(crate) fn open(&mut self) {
        *self = Self {
            open: true,
            needs_focus: true,
            ..Self::default()
        };
    }

    pub(crate) const fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn verified(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn fail(&mut self, message: impl Into<String>) {
        if self.open {
            self.phase = CreationPhase::Editing;
            self.error = Some(message.into());
        }
    }

    pub(crate) fn verifying(&mut self) {
        if self.open {
            self.phase = CreationPhase::Verifying;
            self.error = Some(
                "Google ещё не подтвердил создание. Повторная отправка отключена до сверки."
                    .to_owned(),
            );
        }
    }

    pub(crate) fn is_verifying(&self) -> bool {
        self.open && self.phase == CreationPhase::Verifying
    }

    fn submit(&mut self, allowed: bool, time_zone: &str) -> Option<ProductIntent> {
        if !allowed || self.phase != CreationPhase::Editing || self.title.trim().is_empty() {
            return None;
        }
        self.phase = CreationPhase::Saving;
        self.error = None;
        Some(ProductIntent::SaveCalendar(CalendarDraft {
            summary: self.title.trim().to_owned(),
            time_zone: time_zone.to_owned(),
        }))
    }

    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        time_zone: &str,
        can_create: bool,
        can_sign_in: bool,
        ready: bool,
    ) -> Option<ProductIntent> {
        if !self.open {
            return None;
        }
        let mut action = None;
        let mut close = false;
        let palette = UiPalette::for_theme(ctx.theme());
        let sheet = ui_dialog::show(
            ctx,
            "new-calendar",
            "Новый календарь",
            432.0,
            |ui, layout| {
                let enter_submitted = layout.body(ui, |ui| {
                        ui.label(
                            text(
                                TextRole::Body,
                                "Создайте дополнительный календарь в своём аккаунте Google.",
                            )
                            .color(palette.text_secondary),
                        );
                        if !can_create && self.phase == CreationPhase::Editing {
                            ui.add_space(12.0);
                            egui::Frame::new()
                                .fill(palette.canvas)
                                .stroke(egui::Stroke::new(1.0, palette.divider))
                                .corner_radius(10)
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| {
                                    ui.label(
                                        text(
                                            TextRole::Body,
                                            "Для создания календарей нужен дополнительный доступ Google.",
                                        )
                                        .color(palette.text_secondary),
                                    );
                                    ui.add_space(4.0);
                                    if ui_dialog::button(ui, "Предоставить доступ Google", can_sign_in)
                                        .clicked()
                                    {
                                        // Once access is granted, the user
                                        // explicitly opens the form to submit.
                                        action = Some(ProductIntent::SignIn);
                                        close = true;
                                    }
                                });
                        }
                        ui.add_space(12.0);
                        let label = ui.label(
                            text(TextRole::Section, "Название календаря")
                                .color(palette.text_primary),
                        );
                        ui.add_space(2.0);
                        let field_width = ui.available_width();
                        let editing = self.phase == CreationPhase::Editing;
                        let title = ui
                            .add_enabled(
                                editing,
                                ui_dialog::title_field(&mut self.title, palette)
                                    .font(font(TextRole::Body))
                                    .hint_text("Например, Личные планы")
                                    .desired_width(field_width)
                                    .margin(egui::Margin::symmetric(10, 7)),
                            )
                            .labelled_by(label.id);
                        ui.add_space(4.0);
                        ui.label(
                            text(TextRole::Meta, format!("Часовой пояс: {time_zone}"))
                                .color(palette.text_secondary),
                        );
                        if let Some(error) = &self.error {
                            ui.add_space(5.0);
                            ui.label(text(TextRole::Body, error).color(palette.overdue));
                        }
                        ui_dialog::submit_from_title(ui, &title, &mut self.needs_focus)
                    });
                let phase = self.phase;
                let (_, dismissed) = layout.split_footer(
                    ui,
                    |ui| match phase {
                        CreationPhase::Editing => {
                            let allowed = can_create && ready;
                            let enabled = allowed && !self.title.trim().is_empty();
                            if ui_dialog::primary_button(ui, "Создать", enabled).clicked()
                                || enter_submitted
                            {
                                action = self.submit(allowed, time_zone);
                            }
                        }
                        CreationPhase::Saving => {
                            crate::ui_controls::busy_spinner(
                                ui,
                                palette,
                                16.0,
                                "Создание календаря",
                            );
                            ui.label(text(TextRole::Body, "Создаём…"));
                        }
                        CreationPhase::Verifying => {
                            if ui_dialog::primary_button(ui, "Проверить ещё раз", true).clicked()
                            {
                                action = Some(ProductIntent::RetryCalendarVerification);
                            }
                        }
                    },
                    |ui| {
                        ui_dialog::dismiss_button(
                            ui,
                            if phase == CreationPhase::Verifying {
                                "Закрыть"
                            } else {
                                "Отмена"
                            },
                            phase != CreationPhase::Saving,
                        )
                        .clicked()
                    },
                );
                close |= dismissed;
            },
        );
        if close || (self.phase != CreationPhase::Saving && sheet.should_close()) {
            self.verified();
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_requires_permission_and_never_resubmits_while_verifying() {
        let mut form = CalendarCreator::default();
        form.open();
        form.title = " ".to_owned();
        assert_eq!(form.submit(true, "Europe/Moscow"), None);
        form.title = "  Команда  ".to_owned();
        assert_eq!(form.submit(false, "Europe/Moscow"), None);
        assert_eq!(
            form.submit(true, "Europe/Moscow"),
            Some(ProductIntent::SaveCalendar(CalendarDraft {
                summary: "Команда".to_owned(),
                time_zone: "Europe/Moscow".to_owned(),
            })),
        );
        assert_eq!(form.submit(true, "Europe/Moscow"), None);
        form.verifying();
        assert!(form.is_verifying());
        assert_eq!(form.submit(true, "Europe/Moscow"), None);
        form.verified();
        assert!(!form.is_open());
    }

    #[test]
    fn narrow_form_keeps_accessible_controls_and_permission_gates() {
        let cases = [
            (true, "", false, true),
            (false, "Команда", true, true),
            (true, "Команда", false, false),
        ];
        for (can_create, title, expects_permission, save_disabled) in cases {
            let context = egui::Context::default();
            crate::ui_typography::install(&context);
            context.enable_accesskit();
            let mut form = CalendarCreator::default();
            form.open();
            form.title = title.to_owned();
            let mut frame = || {
                context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(342.0, 420.0),
                        )),
                        ..Default::default()
                    },
                    |_ui| {
                        assert_eq!(form.show(&context, "UTC", can_create, true, true), None);
                    },
                )
            };
            // egui places a new Modal with an invisible sizing pass. Use the
            // next rendered frame when inspecting interactive accessibility.
            frame().textures_delta.clear();
            let mut output = frame();
            output.textures_delta.clear();
            let tree = output
                .platform_output
                .accesskit_update
                .expect("accesskit tree");
            let field = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == egui::accesskit::Role::TextInput)
                .map(|(_, node)| node)
                .expect("calendar name field");
            assert!(!field.labelled_by().is_empty(), "name is labelled");
            assert!(
                !field.is_disabled(),
                "draft remains editable before giving access"
            );
            let control = |label| {
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.label() == Some(label))
                    .map(|(_, node)| node)
            };
            let save = control("Создать").expect("visible save action");
            let cancel = control("Отмена").expect("visible cancel action");
            assert_eq!(save.is_disabled(), save_disabled);
            assert!(!cancel.is_disabled());
            for node in [field, save, cancel] {
                let bounds = node.bounds().expect("visible interactive bounds");
                assert!(bounds.x0 >= 0.0 && bounds.x1 <= 342.0, "{bounds:?}");
                assert!(bounds.y0 >= 0.0 && bounds.y1 <= 420.0, "{bounds:?}");
            }
            assert_eq!(
                control("Предоставить доступ Google").is_some(),
                expects_permission
            );
        }
    }

    #[test]
    fn title_autofocus_and_enter_create_only_when_ready_and_authorized() {
        for (can_create, ready) in [(true, true), (true, false), (false, true)] {
            let context = egui::Context::default();
            crate::ui_typography::install(&context);
            let mut form = CalendarCreator::default();
            form.open();
            let mut frame = |events| {
                let mut action = None;
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(342.0, 420.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |_| {
                        action = form.show(&context, "UTC", can_create, true, ready);
                    },
                );
                output.textures_delta.clear();
                action
            };
            let return_key = || egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: Some(egui::Key::Enter),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            assert!(frame(Vec::new()).is_none());
            assert!(
                frame(vec![return_key()]).is_none(),
                "blank calendar cannot save"
            );
            assert!(frame(vec![egui::Event::Text("Новый календарь".into())]).is_none());
            let result = frame(vec![return_key()]);
            let expected = (can_create && ready).then(|| {
                ProductIntent::SaveCalendar(CalendarDraft {
                    summary: "Новый календарь".into(),
                    time_zone: "UTC".into(),
                })
            });
            assert_eq!(result, expected);
            assert!(frame(vec![return_key()]).is_none());
        }
    }

    #[test]
    fn definitive_failure_keeps_title_for_correction() {
        let mut form = CalendarCreator::default();
        form.open();
        form.title = "Личное".to_owned();
        assert!(form.submit(true, "UTC").is_some());
        form.fail("Ошибка доступа");
        assert_eq!(form.title, "Личное");
        assert!(form.is_open());
        assert!(form.submit(true, "UTC").is_some());
    }
}
