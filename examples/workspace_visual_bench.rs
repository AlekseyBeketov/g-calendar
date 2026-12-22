//! Offline visual acceptance + CPU frame baseline using the production Rust UI.
//! Times include egui layout and CPU tessellation only; no AppKit, GPU or VSync.

use chrono::{DateTime, Duration, TimeZone, Utc};
use eframe::egui::{self, Color32, Rect, Shape, epaint::ClippedShape};
use g_calendar::calendar_ranges::{CalendarDatePolicy, CalendarPresentationMode};
use g_calendar::domain::{CalendarEvent, CalendarInfo, DateOnly, GoogleTask, TaskList};
use g_calendar::product_ui::{
    ProductUiEnvironment, ProductUiState, ProductWorkspace, UiPalette, WorkspaceUiStatus,
};
use g_calendar::task_policy::TaskWorkspacePresentation;
use g_calendar::ui_icons::{Icon, paint_icon};
use g_calendar::ui_preferences::{AppearancePreference, CalendarWeekStart};
use g_calendar::workspace_snapshot::{CalendarRangeCoverage, WorkspaceSnapshot};
use serde_json::json;
use std::time::Instant;

const WARMUP: usize = 16;
const DEFAULT_SAMPLES: usize = 120;
const WEEKDAYS: [&str; 7] = ["ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ", "ВС"];
const BOARD_NAMES: [&str; 4] = ["Личный план", "Работа", "Проекты", "Поддержка"];

struct Scenario {
    name: &'static str,
    screen: Rect,
    workspace: ProductWorkspace,
    mode: CalendarPresentationMode,
    month_caption: &'static str,
    expected_month_cells: Option<usize>,
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut samples = DEFAULT_SAMPLES;
    let mut cpu_p95_budget = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--samples" => {
                samples = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|n| (20..=2000).contains(n))
                    .ok_or("--samples must be between 20 and 2000")?;
            }
            "--cpu-p95-budget-ms" => {
                cpu_p95_budget = Some(
                    args.next()
                        .and_then(|v| v.parse::<f64>().ok())
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .ok_or("--cpu-p95-budget-ms must be positive")?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "Usage: cargo run --release --example workspace_visual_bench -- [--samples 120] [--cpu-p95-budget-ms <optional machine-specific gate>]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown option: {arg}")),
        }
    }

    check_palette_contrast()?;
    check_icon_geometry()?;
    let now = Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap();
    let snapshot = dense_snapshot(now);
    println!(
        "scope=egui_layout+cpu_tessellation profile={} warmup={} samples={} events={} tasks={} boards={} pixels_per_point=2",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "optimized"
        },
        WARMUP,
        samples,
        snapshot.events.len(),
        snapshot.tasks.len(),
        snapshot.task_lists.len(),
    );
    let cases = [
        scenario(
            "week-dense",
            1440.0,
            ProductWorkspace::Calendar,
            CalendarPresentationMode::Week,
        ),
        scenario(
            "month-dense",
            1440.0,
            ProductWorkspace::Calendar,
            CalendarPresentationMode::Month,
        ),
        scenario(
            "month-narrow",
            820.0,
            ProductWorkspace::Calendar,
            CalendarPresentationMode::Month,
        ),
        scenario(
            "boards-dense",
            2048.0,
            ProductWorkspace::Tasks,
            CalendarPresentationMode::Week,
        ),
    ];
    for case in cases {
        let p95 = measure(&case, &snapshot, now, samples)?;
        if cpu_p95_budget.is_some_and(|budget| p95 > budget) {
            return Err(format!(
                "{} CPU p95 {:.3}ms exceeds the explicit budget",
                case.name, p95
            ));
        }
    }
    let may = Utc.with_ymd_and_hms(2027, 5, 12, 12, 0, 0).unwrap();
    let mut tall_month = scenario(
        "month-six-row",
        820.0,
        ProductWorkspace::Calendar,
        CalendarPresentationMode::Month,
    );
    tall_month.screen.max.y = 1250.0;
    tall_month.month_caption = "Май 2027";
    tall_month.expected_month_cells = Some(42);
    let p95 = measure(&tall_month, &dense_snapshot(may), may, samples)?;
    if cpu_p95_budget.is_some_and(|budget| p95 > budget) {
        return Err(format!(
            "{} CPU p95 {:.3}ms exceeds the explicit budget",
            tall_month.name, p95
        ));
    }
    println!(
        "Passed: fixture geometry and computed palette contrast. No display, animation/frame pacing, Swift comparison, account or network tested."
    );
    Ok(())
}

fn scenario(
    name: &'static str,
    width: f32,
    workspace: ProductWorkspace,
    mode: CalendarPresentationMode,
) -> Scenario {
    Scenario {
        name,
        screen: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 820.0)),
        workspace,
        mode,
        month_caption: "Декабрь 2026",
        expected_month_cells: None,
    }
}

fn dense_snapshot(now: DateTime<Utc>) -> WorkspaceSnapshot {
    let date = DateOnly::parse(&now.format("%Y-%m-%d").to_string()).unwrap();
    let long = "Ёлка: обсудить план работ, проверить заметки и согласовать следующий шаг";
    let mut snapshot = WorkspaceSnapshot::empty();
    snapshot.calendars = ["#245FC5", "#197856", "#7A4BC4", "#A63648"]
        .into_iter()
        .enumerate()
        .map(|(i, color)| CalendarInfo {
            id: format!("fixture-calendar-{i}"),
            title: format!("Календарь {}", i + 1),
            access_role: if i == 3 { "reader" } else { "owner" }.to_owned(),
            time_zone_id: Some("UTC".to_owned()),
            color_hex: Some(color.to_owned()),
            default_reminders: None,
        })
        .collect();
    snapshot.task_lists = BOARD_NAMES
        .into_iter()
        .enumerate()
        .map(|(i, name)| TaskList {
            id: format!("fixture-board-{i}"),
            title: name.to_owned(),
            updated: None,
        })
        .collect();
    let range = CalendarDatePolicy::range_containing(
        now,
        CalendarPresentationMode::Month,
        chrono_tz::UTC,
        2,
    )
    .expect("valid synthetic month");
    for (offset, midnight) in CalendarDatePolicy::days(&range)
        .unwrap()
        .into_iter()
        .enumerate()
    {
        let day = DateOnly::parse(&midnight.format("%Y-%m-%d").to_string()).unwrap();
        for i in 0..10 {
            let calendar = &snapshot.calendars[i % snapshot.calendars.len()].id;
            let (start, end) = if i == 0 {
                (
                    json!({"date": day.to_string()}),
                    json!({"date": day.checked_add_days(1).unwrap().to_string()}),
                )
            } else {
                // Multiple start times overlap deliberately, exercising time-grid lanes.
                let start = midnight + Duration::minutes(8 * 60 + (i as i64 - 1) * 55);
                let end = start + Duration::minutes(25 + (i as i64 % 3) * 35);
                (
                    json!({"dateTime": start.to_rfc3339()}),
                    json!({"dateTime": end.to_rfc3339()}),
                )
            };
            snapshot.events.push(
                CalendarEvent::decode_api(
                    &json!({
                        "id": format!("fixture-event-{offset}-{i}"),
                        "summary": format!("Встреча {i} · {long}"),
                        "start": start, "end": end,
                    }),
                    calendar,
                )
                .expect("valid synthetic event"),
            );
        }
    }
    for (board_index, board) in snapshot.task_lists.iter().enumerate() {
        for i in 0..100 {
            snapshot.tasks.push(GoogleTask {
                id: format!("fixture-task-{board_index}-{i}"),
                task_list_id: board.id.clone(),
                title: format!("Задача {i} · {long}"),
                notes: (i % 3 == 0).then(|| "Тестовая заметка".to_owned()),
                due: (i % 8 != 0).then(|| date.checked_add_days((i % 35) as i64 - 10).unwrap()),
                completed: i % 9 == 0,
                deleted: false,
                updated: None,
                position: Some(format!("{i:04}")),
                parent: None,
            });
        }
    }
    snapshot.calendar_coverage = Some(CalendarRangeCoverage::from_range(&range));
    snapshot.calendar_fetched_at = Some(now);
    snapshot.tasks_fetched_at = Some(now);
    snapshot.calendar_metadata_fetched_at = Some(now);
    snapshot.fetched_at = now;
    snapshot
}

fn measure(
    case: &Scenario,
    snapshot: &WorkspaceSnapshot,
    now: DateTime<Utc>,
    samples: usize,
) -> Result<f64, String> {
    let context = egui::Context::default();
    context.set_visuals(egui::Visuals::light());
    let mut state = ProductUiState::default();
    state.set_theme(egui::Theme::Light);
    state.select_workspace(case.workspace);
    state.set_calendar_mode(case.mode);
    state.set_task_presentation(TaskWorkspacePresentation::Columns);
    let environment = ProductUiEnvironment {
        now,
        time_zone: chrono_tz::UTC,
        first_weekday: 2,
        appearance: AppearancePreference::Light,
        calendar_week_start: CalendarWeekStart::Monday,
        palette: state.palette(),
        external_services_enabled: false,
    };
    let mut layout = Vec::with_capacity(samples);
    let mut tessellate = Vec::with_capacity(samples);
    let mut total = Vec::with_capacity(samples);
    let mut shapes = Vec::with_capacity(samples);
    let mut primitives = Vec::with_capacity(samples);
    for frame in 0..(WARMUP + samples) {
        let mut input = egui::RawInput {
            screen_rect: Some(case.screen),
            // Advance logical UI time deterministically, without sleeping or pacing.
            time: Some(frame as f64 / 60.0),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .expect("root viewport exists")
            .native_pixels_per_point = Some(2.0);
        let started = Instant::now();
        let mut output = context.run_ui(input, |ui| {
            std::hint::black_box(state.show(ui, snapshot, environment, WorkspaceUiStatus::Ready));
        });
        let laid_out = started.elapsed();
        let shape_count = output.shapes.len();
        // There is deliberately no GPU texture upload in this example.
        output.textures_delta.clear();
        // Check a separate warmup frame so visual assertions are not timed.
        if frame + 1 == WARMUP {
            check_geometry(case, &output.shapes)?;
        }
        let tessellation_start = Instant::now();
        let meshes = std::hint::black_box(
            context.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point),
        );
        let tessellated = tessellation_start.elapsed();
        if frame >= WARMUP {
            let layout_ms = laid_out.as_secs_f64() * 1000.0;
            let tessellation_ms = tessellated.as_secs_f64() * 1000.0;
            layout.push(layout_ms);
            tessellate.push(tessellation_ms);
            total.push(layout_ms + tessellation_ms);
            shapes.push(shape_count);
            primitives.push(meshes.len());
        }
    }
    let stats = |mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        (percentile(&values, 50), percentile(&values, 95))
    };
    let (layout_p50, layout_p95) = stats(layout);
    let (tess_p50, tess_p95) = stats(tessellate);
    let (total_p50, total_p95) = stats(total);
    shapes.sort_unstable();
    primitives.sort_unstable();
    println!(
        "{} {}×{}pt events={} layout_ms_p50/p95={:.3}/{:.3} tess_ms_p50/p95={:.3}/{:.3} total_ms_p50/p95={:.3}/{:.3} clipped_shapes_p50={} primitives_p50={}",
        case.name,
        case.screen.width(),
        case.screen.height(),
        snapshot.events.len(),
        layout_p50,
        layout_p95,
        tess_p50,
        tess_p95,
        total_p50,
        total_p95,
        percentile(&shapes, 50),
        percentile(&primitives, 50),
    );
    Ok(total_p95)
}

fn percentile<T: Copy>(values: &[T], percent: usize) -> T {
    values[(values.len() * percent).div_ceil(100) - 1]
}

fn check_geometry(case: &Scenario, shapes: &[ClippedShape]) -> Result<(), String> {
    let visible_text = |label: &str, x_min: f32| -> Result<Rect, String> {
        let mut candidates = Vec::new();
        for clipped in shapes {
            let clip = clipped.clip_rect.intersect(case.screen);
            let raw = text_bounds(&clipped.shape, label);
            for rect in raw {
                if rect.left() >= x_min && clip.expand(1.0).contains_rect(rect) {
                    return Ok(rect);
                }
                candidates.push((rect, clip));
            }
        }
        Err(format!(
            "{}: {label:?} not fully visible; text/clip={candidates:?}",
            case.name
        ))
    };
    match (case.workspace, case.mode) {
        (ProductWorkspace::Calendar, CalendarPresentationMode::Month) => {
            visible_text(case.month_caption, 220.0)?;
            let headings: Vec<_> = WEEKDAYS
                .into_iter()
                .map(|weekday| visible_text(weekday, 220.0))
                .collect::<Result<_, _>>()?;
            if headings.windows(2).any(|p| {
                p[0].right() >= p[1].left() || (p[0].center().y - p[1].center().y).abs() > 0.5
            }) {
                return Err(format!(
                    "{}: weekday headers overlap or are misaligned",
                    case.name
                ));
            }
            if let Some(expected) = case.expected_month_cells {
                let divider = UiPalette::for_theme(egui::Theme::Light).divider;
                let cells = shapes
                    .iter()
                    .filter(|clipped| {
                        if let Shape::Rect(cell) = &clipped.shape {
                            cell.stroke.color == divider
                                && cell.rect.width() < 130.0
                                && cell.rect.height() >= 60.0
                                && cell.rect.left() > 220.0
                                && clipped
                                    .clip_rect
                                    .intersect(case.screen)
                                    .contains(cell.rect.center())
                        } else {
                            false
                        }
                    })
                    .count();
                if cells != expected {
                    return Err(format!(
                        "{}: {cells} visible cell centers, expected {expected}",
                        case.name
                    ));
                }
            }
        }
        (ProductWorkspace::Tasks, _) => {
            // Exclude the duplicates in the sidebar. At this fixture width all
            // four first-frame headings should be present in their own columns.
            let mut headings: Vec<_> = BOARD_NAMES
                .into_iter()
                .map(|board| visible_text(board, 245.0))
                .collect::<Result<_, _>>()?;
            headings.sort_by(|left, right| left.left().total_cmp(&right.left()));
            if headings.windows(2).any(|p| {
                p[0].right() >= p[1].left() || (p[0].center().y - p[1].center().y).abs() > 0.5
            }) {
                return Err(format!(
                    "{}: board headings overlap or are misaligned",
                    case.name
                ));
            }
        }
        _ => {
            visible_text("09:00", 220.0)?;
            visible_text("10:00", 220.0)?;
        }
    }
    if shapes.len() < 100 {
        return Err(format!("{}: unexpectedly empty fixture frame", case.name));
    }
    Ok(())
}

fn text_bounds(shape: &Shape, label: &str) -> Vec<Rect> {
    match shape {
        Shape::Vec(shapes) => shapes.iter().flat_map(|s| text_bounds(s, label)).collect(),
        Shape::Text(text) if text.galley.text() == label => {
            vec![Rect::from_min_size(text.pos, text.galley.size())]
        }
        _ => Vec::new(),
    }
}

fn check_palette_contrast() -> Result<(), String> {
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let p = UiPalette::for_theme(theme);
        let pairs = [
            ("primary/surface", p.text_primary, p.surface),
            ("secondary/canvas", p.text_secondary, p.canvas),
            ("secondary/surface", p.text_secondary, p.surface),
            ("accent/surface", p.accent, p.surface),
            ("accent/selection", p.accent, p.selection),
            ("task/surface", p.task, p.surface),
            ("overdue/surface", p.overdue, p.surface),
        ];
        let mut min = f64::INFINITY;
        for (role, text, bg) in pairs {
            let contrast = contrast_ratio(text, bg);
            min = min.min(contrast);
            if contrast < 4.5 {
                return Err(format!(
                    "{theme:?}: {role} {contrast:.2}:1 below text gate 4.5:1"
                ));
            }
        }
        println!("palette={theme:?} checked_text_pairs=7 min_contrast={min:.2}:1");
    }
    Ok(())
}

fn check_icon_geometry() -> Result<(), String> {
    let icons = [
        Icon::Sidebar,
        Icon::Search,
        Icon::Refresh,
        Icon::Settings,
        Icon::Calendar,
        Icon::Tasks,
        Icon::ChevronLeft,
        Icon::ChevronRight,
        Icon::Star,
        Icon::More,
    ];
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(80.0, 80.0));
    let target = Rect::from_center_size(screen.center(), egui::Vec2::splat(30.0));
    let color = UiPalette::for_theme(egui::Theme::Light).text_secondary;
    for icon in icons {
        let context = egui::Context::default();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_icon(ui.painter(), target, icon, color),
        );
        output.textures_delta.clear();
        let mut count = 0;
        for clipped in &output.shapes {
            count += glyph_free_shapes(&clipped.shape, target)?;
        }
        if count == 0 {
            return Err(format!("{icon:?}: no vector marks were painted"));
        }
    }
    println!(
        "vector_icons_checked={} (no text glyphs; mark bounds remain inside each 30pt target)",
        icons.len()
    );
    Ok(())
}

fn glyph_free_shapes(shape: &Shape, target: Rect) -> Result<usize, String> {
    match shape {
        Shape::Noop => Ok(0),
        Shape::Text(_) => Err("icon output used a text glyph".to_owned()),
        Shape::Vec(shapes) => shapes.iter().try_fold(0, |sum, s| {
            glyph_free_shapes(s, target).map(|count| sum + count)
        }),
        _ => {
            let bounds = shape.visual_bounding_rect();
            if !bounds.is_finite() || !target.contains_rect(bounds) {
                return Err("icon marks exceed their assigned interaction target".to_owned());
            }
            Ok(1)
        }
    }
}

fn contrast_ratio(a: Color32, b: Color32) -> f64 {
    fn luminance(color: Color32) -> f64 {
        let linear = |value: u8| {
            let v = f64::from(value) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
    }
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}
