//! A civil-date chooser that leaves the event's time and zone untouched.

use crate::domain::DateOnly;
use chrono::{Datelike, Months, NaiveDate};
use eframe::egui;

const MONTHS: [&str; 12] = [
    "Январь",
    "Февраль",
    "Март",
    "Апрель",
    "Май",
    "Июнь",
    "Июль",
    "Август",
    "Сентябрь",
    "Октябрь",
    "Ноябрь",
    "Декабрь",
];
const WEEKDAYS: [&str; 7] = ["ВС", "ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ"];

pub(crate) fn date_part(value: &str) -> Option<DateOnly> {
    let value = value.trim();
    let (date, _) = value.split_once(' ').unwrap_or((value, ""));
    DateOnly::parse(date).ok()
}

pub(crate) fn replacing_date(value: &str, date: DateOnly) -> String {
    let (_, time) = value.trim().split_once(' ').unwrap_or(("", ""));
    if time.is_empty() {
        date.to_string()
    } else {
        format!("{date} {time}")
    }
}

pub(crate) fn field(
    ui: &mut egui::Ui,
    field_label: &str,
    value: &mut String,
    today: DateOnly,
    first_weekday: u32,
) -> bool {
    let palette = crate::product_ui::UiPalette::for_theme(ui.ctx().theme());
    let label = ui.label(
        crate::ui_typography::text(crate::ui_typography::TextRole::Section, field_label)
            .color(palette.text_primary),
    );
    ui.horizontal_wrapped(|ui| {
        let picker_width = crate::ui_dialog::action_width(ui, "Выбрать дату");
        let field_width =
            (ui.available_width() - picker_width - ui.spacing().item_spacing.x).max(126.0);
        ui.add(crate::ui_dialog::text_field(value, palette).desired_width(field_width))
            .labelled_by(label.id);
        let button = crate::ui_dialog::button(ui, "Выбрать дату", true);
        button.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                button.enabled(),
                format!("Выбрать дату: {field_label}"),
            )
        });
        let state_id = button.id.with("month");
        let read_month = || {
            date_part(value)
                .unwrap_or(today)
                .as_naive_date()
                .with_day(1)
                .expect("first day exists")
        };
        let mut month = if button.clicked() {
            read_month()
        } else {
            ui.data(|data| data.get_temp::<NaiveDate>(state_id))
                .unwrap_or_else(read_month)
        };
        let mut selected = None;
        egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .gap(5.0)
            .frame(
                egui::Frame::new()
                    .fill(palette.surface)
                    .stroke(egui::Stroke::new(1.0, palette.divider))
                    .corner_radius(10)
                    .inner_margin(egui::Margin::same(8))
                    .shadow(egui::Shadow {
                        offset: [0, 3],
                        blur: 12,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(35),
                    }),
            )
            .show(|ui| {
                ui.horizontal(|ui| {
                    if ui.button("‹").on_hover_text("Предыдущий месяц").clicked() {
                        month = shift_month(month, false);
                    }
                    ui.label(format!(
                        "{} {}",
                        MONTHS[month.month0() as usize],
                        month.year()
                    ));
                    if ui.button("›").on_hover_text("Следующий месяц").clicked() {
                        month = shift_month(month, true);
                    }
                });
                let start = (first_weekday.clamp(1, 7) - 1) as usize;
                let leading = (month.weekday().num_days_from_sunday() as usize + 7 - start) % 7;
                let active = date_part(value);
                egui::Grid::new(state_id.with("date-grid"))
                    .num_columns(7)
                    .min_col_width(26.0)
                    .show(ui, |ui| {
                        for column in 0..7 {
                            ui.small(WEEKDAYS[(start + column) % 7]);
                        }
                        ui.end_row();
                        for slot in 0usize..42 {
                            let day = slot + 1;
                            if let Some(date) = day.checked_sub(leading).and_then(|day| {
                                DateOnly::from_ymd(month.year(), month.month(), day as u32)
                            }) {
                                let chosen = active == Some(date);
                                let ink = if chosen {
                                    palette.accent
                                } else {
                                    palette.text_primary
                                };
                                let control = egui::Button::selectable(
                                    chosen,
                                    crate::ui_typography::text(
                                        crate::ui_typography::TextRole::Body,
                                        date.day().to_string(),
                                    )
                                    .color(ink),
                                )
                                .min_size(egui::Vec2::splat(27.0));
                                let button = ui.add(if chosen {
                                    control
                                        .fill(palette.selection)
                                        .stroke(egui::Stroke::new(1.0, palette.accent))
                                } else {
                                    control
                                });
                                button.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::Role::Button,
                                        button.enabled(),
                                        chosen,
                                        date.to_string(),
                                    )
                                });
                                if button.clicked() {
                                    selected = Some(date);
                                    ui.close();
                                }
                            } else {
                                ui.label("");
                            }
                            if slot % 7 == 6 {
                                ui.end_row();
                            }
                        }
                    });
            });
        ui.data_mut(|data| data.insert_temp(state_id, month));
        if let Some(date) = selected {
            let replacement = replacing_date(value, date);
            if replacement != *value {
                *value = replacement;
                return true;
            }
        }
        false
    })
    .inner
}

fn shift_month(month: NaiveDate, forward: bool) -> NaiveDate {
    let candidate = if forward {
        month.checked_add_months(Months::new(1))
    } else {
        month.checked_sub_months(Months::new(1))
    };
    candidate
        .filter(|date| (1..=9999).contains(&date.year()))
        .unwrap_or(month)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_selection_preserves_the_typed_clock_and_all_day_shape() {
        let selection = DateOnly::parse("2026-03-08").unwrap();
        assert_eq!(
            replacing_date("2026-03-07 02:30", selection),
            "2026-03-08 02:30"
        );
        assert_eq!(replacing_date("2026-03-07", selection), "2026-03-08");
        assert_eq!(date_part("2026-03-07 02:30").unwrap().day(), 7);
        assert!(date_part("пусто").is_none());
    }
}
