#!/bin/bash
# macOS acceptance smoke: real Rust controller and transport wiring against
# synthetic fixtures. No account login, OS permissions, or real Google writes.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERIFY_BUNDLE=0
REBUILD_BUNDLE=0
LAUNCH_DEMO=0
for arg in "$@"; do
  case "$arg" in
    --verify-bundle) VERIFY_BUNDLE=1 ;;
    --rebuild-bundle) REBUILD_BUNDLE=1; VERIFY_BUNDLE=1 ;;
    --launch-demo) LAUNCH_DEMO=1; VERIFY_BUNDLE=1 ;;
    -h|--help)
      cat <<'HELP'
Usage: scripts/test-rust-e2e.sh [--verify-bundle|--rebuild-bundle] [--launch-demo]
Default: run exact acceptance tests against fake Google, fixture or temporary
storage and egui's headless input. Does not launch app or access the account.
--verify-bundle   Check the already-built .app independently of test binaries.
--rebuild-bundle  Build the .app from this checkout, then verify it.
--launch-demo    Open the verified .app with --demo for manual visual checks.
HELP
      exit 0 ;;
    *) printf 'Unsupported option: %s\n' "$arg" >&2; exit 2 ;;
  esac
done

export LC_ALL=C
export CARGO_NET_OFFLINE=true
cd "$ROOT"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/g-calendar-rust-e2e.XXXXXXXX")"
trap 'rm -rf -- "$WORK"' EXIT

# Read Cargo's executable paths rather than risking a stale target/deps glob.
if ! cargo test --locked --offline --lib --bins --no-run --message-format=json >"$WORK/cargo.jsonl"; then
  /usr/bin/env python3 - "$WORK/cargo.jsonl" <<'PY' >&2
import json
import sys

with open(sys.argv[1], encoding="utf-8") as file:
    for line in file:
        message = json.loads(line)
        if message.get("reason") == "compiler-message":
            sys.stderr.write(message["message"].get("rendered") or "")
PY
  exit 1
fi
/usr/bin/env python3 - "$WORK/cargo.jsonl" >"$WORK/binaries" <<'PY'
import json
import os
import sys

expected = {"lib": "g_calendar", "bin": "g-calendar"}
executables = {}
with open(sys.argv[1], encoding="utf-8") as file:
    for line in file:
        message = json.loads(line)
        if (
            message.get("reason") != "compiler-artifact"
            or not message.get("executable")
            or not message.get("profile", {}).get("test")
        ):
            continue
        target = message["target"]
        for kind in set(target["kind"]) & set(expected):
            if target["name"] != expected[kind]:
                continue
            path = message["executable"]
            if kind in executables and executables[kind] != path:
                raise SystemExit(f"Multiple {kind} test executables")
            if not os.path.isfile(path) or not os.access(path, os.X_OK):
                raise SystemExit(f"Invalid {kind} test executable")
            executables[kind] = path
for kind in expected:
    if kind not in executables:
        raise SystemExit(f"Missing {kind} test executable")
    print(executables[kind])
PY
{
  IFS= read -r LIBTEST
  IFS= read -r BINTEST
} <"$WORK/binaries"

run_exact() {
  local test_bin="$1" group="$2" name
  shift 2
  [[ "$#" -gt 0 ]] || return 2
  # libtest normally succeeds even if no tests match. Check each expected
  # successful name, not merely the child exit status or a total count.
  printf '\n== %s ==\n' "$group"
  if ! "$test_bin" "$@" --exact --color never >"$WORK/out" 2>&1; then
    cat "$WORK/out" >&2
    return 1
  fi
  for name in "$@"; do
    if ! grep -Fxq "test $name ... ok" "$WORK/out"; then
      cat "$WORK/out" >&2
      printf 'Required test was not observed passing: %s\n' "$name" >&2
      return 1
    fi
  done
  cat "$WORK/out"
}

run_exact "$BINTEST" "Launch modes" \
  tests::normal_app_is_default_while_demo_and_read_only_require_explicit_flags \
  tests::capture_is_always_synthetic_even_with_account_flags

run_exact "$LIBTEST" "Saved-session compatibility and isolation (synthetic)" \
  google_credentials::tests::legacy_swift_keychain_service_and_accounts_match \
  google_credentials::tests::configuration_and_credentials_round_trip_swift_codable_keys_and_redact_secrets \
  google_credentials::tests::saved_swift_login_is_borrowed_without_persistence \
  google_credentials::tests::owned_login_wins_and_invalid_owned_login_does_not_fall_back \
  runtime_paths::tests::data_root_is_private_distinct_and_idempotent \
  runtime_paths::tests::bridge_refuses_a_symlink_to_swift_data \
  app::tests::read_account_preview_uses_legacy_login_and_does_not_write_it \
  app::tests::account_preview_result_updates_only_the_in_memory_workspace \
  app::tests::preview_navigation_does_not_invalidate_status_without_normal_credentials \
  google_transport_runtime::tests::account_preview_denies_an_authorized_calendar_mutation_before_any_http \
  app::tests::demo_mode_blocks_account_mutations_and_external_helpers \
  app::tests::visual_editor_fixture_is_local_to_demo_and_does_not_start_io

run_exact "$LIBTEST" "Calendar views and navigation (headless egui)" \
  product_ui::month_grid_tests::month_caption_uses_active_month_and_grid_keeps_civil_weekday_positions \
  product_ui::month_grid_tests::narrow_month_renders_seven_aligned_days_and_can_open_the_selected_date \
  product_ui::month_grid_tests::narrow_full_workspace_keeps_month_visible_after_expanding_many_undated_tasks \
  product_ui::month_grid_tests::compact_month_shows_today_and_last_week_before_scrolling \
  product_ui::month_grid_tests::changing_from_week_to_month_uses_the_month_range_in_the_same_frame \
  product_ui::tests::navigation_uses_local_day_week_and_month_policies \
  product_ui::tests::month_weekday_headers_follow_the_saved_week_start \
  product_ui::timeline_geometry_tests::positioned_read_only_event_remains_clickable_without_emitting_a_mutation

run_exact "$LIBTEST" "Calendar grid drafts: pointer input, correct date/time and no mutation" \
  product_ui::calendar_slot_tests::empty_day_and_week_click_open_local_rounded_drafts_without_a_write_intent \
  product_ui::calendar_slot_tests::primary_drag_releases_one_timed_move_and_preserves_duration_and_grab \
  product_ui::calendar_slot_tests::month_drag_moves_all_day_exclusive_bounds_and_keeps_timed_clock \
  product_ui::calendar_slot_tests::event_drag_never_commits_for_read_only_recurring_escape_overflow_or_wheel \
  product_ui::calendar_slot_tests::day_wheel_and_week_trackpad_scroll_both_ways_over_blank_and_event_slots \
  product_ui::calendar_slot_tests::narrow_week_trackpad_keeps_horizontal_and_vertical_axes_independent \
  product_ui::calendar_slot_tests::day_and_week_paint_each_calendar_color_on_the_same_events \
  product_ui::calendar_slot_tests::day_and_week_paint_distinct_event_overrides_within_one_calendar \
  product_ui::calendar_slot_tests::week_undated_strip_has_even_gaps_between_controls_and_weekday \
  product_ui::calendar_slot_tests::empty_month_click_opens_a_one_day_draft_and_date_heading_still_drills_down \
  product_ui::calendar_slot_tests::read_only_drag_scroll_and_existing_card_do_not_open_a_new_event \
  product_ui::calendar_slot_tests::grid_uses_elapsed_local_day_through_dst_and_does_not_save_repeated_wall_time

run_exact "$LIBTEST" "Centered editor: bounded scrolling, usable footer and safe cancellation" \
  ui_dialog::tests::tall_modal_is_centered_and_footer_is_clickable_in_small_window \
  ui_dialog::tests::escape_cancels_but_backdrop_does_not_discard_a_draft \
  ui_dialog::tests::narrow_modal_selector_opens_and_chooses_in_both_themes \
  ui_dialog::tests::delete_confirmation_paints_red_action_and_white_cancel_in_both_themes \
  product_ui::tests::modal_titles_receive_first_typing_and_return_submits_once \
  product_ui::tests::new_task_accepts_typing_without_a_click_and_can_choose_another_board \
  ui_date_picker::tests::date_selection_preserves_the_typed_clock_and_all_day_shape \
  product_ui::tests::event_start_date_adjusts_only_invalid_ends_and_preserves_duration

run_exact "$LIBTEST" "Workspace controls and layout (headless egui)" \
  product_ui::tests::compact_task_columns_scroll_and_respect_the_selected_board \
  product_ui::tests::task_date_filter_cells_use_pointing_hand_in_wide_and_compact_layouts \
  ui_controls::tests::floating_scrollbars_hide_at_rest_and_reappear_on_edge_hover_or_wheel \
  product_ui::tests::settings_body_scroll_keeps_header_and_footer_fixed_without_top_gap \
  product_ui::tests::disabled_prominent_action_paints_legible_ink_and_rejects_click \
  product_ui::tests::primary_task_action_and_provider_selection_use_their_shared_palette_roles \
  product_ui::tests::toolbar_refresh_emits_once_and_is_blocked_while_sync_or_write_is_in_flight \
  product_ui::tests::sidebar_header_keeps_sources_clickable_above_footer_in_narrow_viewport \
  product_ui::tests::calendar_grid_uses_action_or_default_cursor_without_changing_search_caret \
  product_ui::tests::compact_calendar_header_keeps_date_and_actions_on_one_line_and_sidebar_reopens \
  product_ui::tests::compact_search_preserves_text_cursor_and_clear_target \
  product_ui::tests::search_placeholder_and_entered_text_align_to_the_edit_field_center \
  product_ui::tests::divided_task_list_centers_title_and_buttons_between_rules \
  product_ui::tests::task_filter_and_dropdowns_use_shared_controls_and_emit_typed_changes \
  product_ui::tests::sidebar_source_headings_are_noninteractive_not_text_selection \
  product_ui::tests::sidebar_inline_task_list_actions_do_not_also_select_the_row \
  product_ui::tests::empty_task_search_does_not_render_empty_cards_in_either_layout \
  product_ui::tests::sign_out_sheet_requires_explicit_confirmation_without_removing_settings_state \
  product_ui::tests::event_creation_reports_a_blocked_verification_instead_of_an_offline_error \
  product_ui::tests::task_ellipsis_opens_actions_and_only_dragging_the_title_reorders \
  product_ui::tests::dragging_to_empty_board_moves_once_without_recoloring_the_boards \
  product_ui::tests::delete_from_task_menu_requires_confirmation_and_cancel_closes_in_place \
  ui_controls::tests::capsule_animates_inside_the_group_and_respects_disabled_animation \
  ui_controls::tests::native_feedback_selection_recolors_the_actual_glyphs_in_both_themes \
  ui_controls::tests::enabled_period_arrow_paints_blue_surface_and_glyph_but_disabled_one_is_inert \
  product_ui::tests::task_controls_keep_the_pointing_hand_even_inside_a_draggable_board \
  product_ui::tests::support_sheet_has_one_title_compact_qr_and_clickable_fixed_footer \
  ui_icons::tests::sync_arcs_are_opposed_and_arrows_follow_each_arc

run_exact "$LIBTEST" "Native menu routing contract (no AppKit window)" \
  macos_workspace_menu::tests::native_menu_tags_map_only_to_declared_workspace_actions \
  product_ui::tests::native_menu_uses_workspace_command_guards_for_signed_out_and_modal_ui

run_exact "$LIBTEST" "Events, tasks and boards: fixture CRUD, exact read-back and recovery" \
  google_mutations::tests::create_event_uses_explicit_auth_and_exact_read_back \
  app::tests::synthetic_app_executor_recovers_event_edit_and_updates_the_snapshot \
  app::tests::event_drag_patches_only_times_and_updates_after_exact_google_readback \
  google_mutations::tests::calendar_event_delete_accepts_exact_cancelled_tombstone \
  google_mutations::tests::calendar_event_delete_recovery_checks_exact_tombstone_without_repeating_delete \
  google_mutations::tests::delete_with_nonzero_exit_uses_one_exact_absence_read \
  google_mutations::tests::live_task_deletes_verify_bare_exact_tombstones \
  google_mutations::tests::pending_batch_recovery_requires_each_exact_absence_and_never_resubmits_delete \
  app::tests::gws_transport_session_routes_task_create_and_exact_verification \
  google_mutations::tests::task_patch_clear_due_is_explicit_null_and_completion_is_separate_auth \
  app::tests::synthetic_app_applies_task_reorder_and_cross_board_move_after_verification \
  app::tests::synthetic_app_executor_recovers_task_delete_and_reduces_the_snapshot \
  app::tests::synthetic_app_batch_delete_recovery_preserves_metadata_until_full_verification \
  app::tests::task_list_write_requires_exact_id_and_title_then_updates_snapshot \
  app::tests::synthetic_app_executor_recovers_task_list_delete_and_removes_its_tasks \
  google_mutations::tests::unresolved_patch_blocks_new_writes_and_recovery_only_reads

run_exact "$LIBTEST" "Calendar creation: explicit permission, exact read-back and no duplicate insert" \
  calendar_creator::tests::form_requires_permission_and_never_resubmits_while_verifying \
  app::tests::calendar_sidebar_save_intent_drives_app_gws_write_and_readback \
  app::tests::synthetic_app_creates_calendar_after_exact_readback \
  app::tests::synthetic_app_recovers_calendar_verification_without_second_insert

if [[ "$REBUILD_BUNDLE" == 1 ]]; then
  "$ROOT/scripts/build-app.sh"
fi
if [[ "$VERIFY_BUNDLE" == 1 ]]; then
  if [[ "$LAUNCH_DEMO" == 1 ]]; then
    "$ROOT/scripts/verify-release.sh" --app "$ROOT/dist/g-calendar.app" --mode preview
    /usr/bin/open -n -a "$ROOT/dist/g-calendar.app" --args --demo
  else
    "$ROOT/scripts/verify-release.sh" --app "$ROOT/dist/g-calendar.app" --mode preview
  fi
fi
printf '\nRUST_E2E_PASS (synthetic; live OAuth login, visual GUI and OS lifecycle are separate checks)\n'
