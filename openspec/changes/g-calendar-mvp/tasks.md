## 1. Tooling and Native App Shell

- [x] 1.1 Reproduce the active CLT SwiftPM manifest-link failure; try only safe local manifest/build options and record exact exit codes.
- [x] 1.2 Build a repeatable native app target; use SwiftPM only if it actually builds, otherwise add a direct-`swiftc` build/test script and accurately record SPM failure.
- [x] 1.3 Create stable bundle metadata, assemble `dist/g-calendar.app`, and verify actual launch/quit behavior without installing login items or signing for release.
- [x] 1.4 Add app settings for configured absolute gws executable and a non-secret setup/availability status.

## 2. Google Adapter and Safe Local Data

- [x] 2.1 Define calendar/event/task/list models with date-only Tasks due, timezone-aware Calendar timestamps and all-day exclusive end semantics.
- [x] 2.2 Implement a constrained Foundation.Process runner with executable URL, argument vector, timeout, bounded output and redacted error reporting; cover it with fake process fixtures.
- [x] 2.3 Implement allowlisted read operations for calendars/events and task lists/tasks, including explicit time range and every page.
- [x] 2.4 Add typed auth/network/quota/process/JSON errors and atomic last-known-good cache; prove a later-page failure cannot erase old data.
- [x] 2.5 Implement explicit UI-triggered mutation command paths for supported event/task/task-list operations; automated tests assert argument construction and confirmation boundaries only with fixtures.
- [x] 2.6 Run privacy-safe live read-only gws smoke for calendar/task-list metadata and counts only; record sanitized output/exit codes, never titles, email or identifiers.
- [x] 2.7 Add typed exact-resource GET/read-back for event/task mutations and a narrow actual-app workflow for this run's uniquely marked synthetic event/task; use a private ID ledger and exact GET before and after every authorized create/edit/complete/reopen/delete operation. Never touch unrelated objects.
- [x] 2.8 Refresh the Tasks domain independently after verified task mutations; preserve calendar data and coverage without cross-domain reads.

## 3. Calendar and Task Workflows

- [x] 3.1 Build SwiftUI navigation, calendar/task-list selectors, Today/Search/sync states and week/day calendar view matching `docs/ui.md`.
- [x] 3.2 Render timed/all-day events and visible tasks with read-only calendar affordances; disable recurring-instance mutations until exact scope UX is implemented.
- [x] 3.3 Build task list/column view with Today/Upcoming/Overdue/search and complete/uncomplete controls.
- [x] 3.4 Implement event/task draft create/edit/delete flows with cancel/save separation and confirmation for destructive actions; automated fixtures never issue live writes; separately authorized native synthetic acceptance is scoped by task 2.7.
- [x] 3.5 Validate timezone, daylight-saving boundaries, event overlap and all-day exclusive end behavior with deterministic fixtures.
- [x] 3.6 Replace the event list with a week/day time grid, overlap lanes, all-day region, date-only Tasks region, independent calendar visibility toggles, and explicit read-only/recurrence safeguards.
- [x] 3.7 Add responsive task-column fallback, actionable search clear/no-match, selected accessibility states, and inline mutation-failure feedback that preserves drafts.
- [x] 3.8 Add explicit synthetic-only demo/verification launch mode with separate storage and fixture adapter; prove it cannot read user cache or invoke gws.
- [x] 3.9 Define and implement an undated-task policy: show tasks without due date once in a separate, accessible timeless calendar region; do not assign a date or duplicate across week columns; include them in empty-state and filter/search behavior.
- [x] 3.10 Give the timed calendar one bounded, shared vertical scroll viewport and keep each day's date-only region at a consistent bounded height; verify long all-day/task rows remain reachable.
- [x] 3.11 Coalesce in-flight calendar range requests to the latest query, reject superseded UI results, and persist backward-compatible calendar range/timezone coverage in cache.
- [x] 3.12 Allocate week columns from available detail width with a readable minimum; keep narrow-window week navigation explicit and reversible.
- [x] 3.13 Share a single hour axis, pin day/date-only rows above the timed viewport, and anchor the initial scroll to 08:00.
- [x] 3.14 Refresh uncovered calendar ranges without reading Tasks API resources; preserve cached Tasks and report independent per-domain freshness.

## 4. Local Reminders and Notifications

- [x] 4.1 Store task reminder time/favorites separately in app-local metadata; omit them from Google API payloads and logs.
- [x] 4.2 Add explicit permission UX and scheduler-backed plan/cancel/reschedule/dedup/reconciliation behavior using UserNotifications.
- [x] 4.3 Cover permission denial, duplicate prevention, reschedule, task completion/deletion, remote removal/partial sync and wake/app-activation reconciliation with fake scheduler tests; expose actual-bundle authorization/pending/delivered status without prompting.
- [x] 4.4 Implement the specified opt-in local-only exact-time reminder for a specific timed, non-recurring Calendar event; do not mirror Google reminder fields or guess all-day/recurrence behavior. Verify composite identity, exact deletion evidence and seconds precision.

## 5. Verification and Handoff

- [x] 5.1 Verify loading/empty/offline/stale/error states, visible focus, keyboard actions, VoiceOver labels, light/dark/system and resizing.
- [x] 5.2 Run the current-source build and focused test commands plus the fixture integration suite with a compatible installed compiler/SDK; report environment blockers separately from source test failures.
- [x] 5.3 Launch the real built `.app` in isolated synthetic demo mode; verify GUI/process behavior. Computer-use testing and synthetic screenshots are owner-authorized; respect actual OS permission availability.
- [x] 5.4 Refresh `docs/verification.md` with current-source commands/exit codes, sanitized live acceptance results and human gates; update README and roadmap/status only where current behavior changed.
- [x] 5.5 Inspect sources, scripts and tracked/untracked state for accidental personal data, user-file deletion, or unsupported claims; do not publish releases; the owner separately authorized source checkpoint commit/push.

## 6. Product Quality Follow-up

- [x] 6.1 Make Today, Upcoming, Overdue and Without due use consistent local date-only predicates across task filters, groups and calendar visibility.
- [x] 6.2 Add a compact, accessible collapse/expand control for the single week-level undated-task region.
- [x] 6.3 Make list the default task presentation and expose columns as an explicit alternative with a readable narrow-width fallback.
- [x] 6.4 Complete shared semantic Material-inspired color/surface/state roles across calendar, tasks, forms and status while preserving SF typography and System appearance default.
- [x] 6.5 Distinguish and provide contextual recovery for loading, empty, no-match, setup-required, offline, stale and failure states; preserve drafts and cache on errors.
- [x] 6.6 Complete native keyboard, visible focus, selected/accessibility states for primary navigation, calendar visibility and task controls.
- [x] 6.7 Measure fixed synthetic local interaction scenarios before choosing performance budgets; optimize only measured bottlenecks and record method/results.

## 7. Screenshot Audit and Interaction Reliability — 2026-10-05

Scope: the requirements below and `design/DESIGN.md`; acceptance: `docs/verification.md`. Implementation resumed by the owner on 2026-10-05; checkboxes require current evidence.

- [x] 7.1 Reproduce task-save read-back rejection with synthetic fixtures, including empty/omitted notes, due normalization, genuine field/identity mismatch, read failure and missing create-response ID; establish the cause before changing verification semantics.
- [x] 7.2 Model unresolved writes separately from pre-write rejection, retain known exact identity and draft across reopen/relaunch, provide read-only recheck, and prevent repeated INSERT for the same unresolved attempt across tasks/events/task lists; never accept an unverified write as success. Interprocess lease, exact attempt ownership, atomic UI review and stale-instance/separate-process regression fixtures now pass; current-bundle draft/recovery/busy UI acceptance passed on 2026-10-07.
- [x] 7.3 Align sidebar visible row and hit area across sections, task lists, workspace filters and calendar selection; verify icon/text/blank area/edges plus keyboard/AX activation and independent visibility checkbox, then audit equivalent controls throughout the app.
- [x] 7.4 Make calendar/task headers adapt without letter-by-letter labels, crowding or inaccessible actions; simplify duplicate filter controls while preserving access with sidebar hidden and retaining Week in narrow windows.
- [x] 7.5 Compact empty date-only calendar content with one shared bounded content-aware height, preserve overflow and pinned column alignment, and keep the shared hour axis visible during horizontal scrolling and verify time-axis clipping, seven-day horizontal reachability and initial/manual scroll behavior.
- [x] 7.6 Improve default task-list density and empty-group treatment; define stable chronological due order for dated views without rewriting Google/manual order or mixing completed/undated tasks.
- [x] 7.7 Make task/event/list forms fit content and viewport, preserve reachable footer and drafts/errors, clarify creation context and navigation selection symbols, and consolidate repetitive technical help across themes.
- [x] 7.8 Execute the synthetic cross-app interaction/layout/accessibility/state regression matrix, verify test-resource isolation and exact-ledger cleanup policy, and record results without personal screenshot data or unverified closure claims.
- [x] 7.9 Establish an optimized-build GUI baseline including cached launch, search, selection, week navigation, resize, scroll, forms, CPU and memory; distinguish CLI/network/read-back time, profile hotspots, then choose budgets and link evidence to task 6.7.

## 8. Approved Pixel Paper and Final Spacing Acceptance — 2026-10-05

- [x] 8.1 Record Pixel Paper as the approved identity with only Color Atlas task-row metadata, consolidate plans and remove rejected design artifacts.
- [x] 8.2 Implement aligned due/status/list/local metadata and selected-row treatment using the approved solid light-first Pixel Paper system; retain native System/Dark and supported semantics.
- [x] 8.3 Audit padding, alignment, content sizing and footer reachability in code and through computer use for all modal and primary surfaces after UI development; fix equivalent spacing defects and record evidence. Source audit and current-bundle visual/resize/theme acceptance completed on 2026-10-07, including overflow inset, decorative hit testing and short-window footer reachability.

Current evidence (2026-10-07): optimized current app run-54154 built and externally accepted; ordinary/optimized model suites 440 assertions, native UI suite 20 assertions, installer fixtures 26 scenarios. Complete matrix and spacing evidence: docs/verification.md; actual GUI timing limits/budgets: docs/GUI_PERFORMANCE.md. AX labels were inspected; full spoken VoiceOver walkthrough and human notification-banner observation are separate external checks, not claimed by this checklist.

## 9. Installation implementation and local acceptance

- [x] 9.1 Implement an explicit arm64/macOS 13+ source installer with verified bundle identity, destination lock, atomic upgrade/rollback and preservation of all app data; uninstall removes only the owned application bundle.
- [x] 9.2 Package a light Pixel Paper DMG with Applications shortcut plus versioned ZIP, manifest and final checksums; verify the image and its contents without claiming ad-hoc artifacts are notarized.
- [x] 9.3 Implement a pinned GitHub release installer with checksum, architecture/minOS, bundle ID and expected Developer ID Team ID verification before installation; provide the current-checkout one-command source workflow and an exact public installer SHA/digest pinning contract, with no Gatekeeper bypass or silent OAuth. A real public download command requires a separately approved signed release and is explicitly not claimed available today.
- [x] 9.4 Implement Developer ID/notarization/stapling/verification scripts and release documentation; final signed distribution acceptance requires owner-supplied credentials, license/release decision and a downloaded clean-machine launch. Do not publish releases implicitly.
- [x] 9.5 Run isolated installer fixtures for installs, repeat/upgrade/rollback, failure/recovery/concurrency, foreign/running bundles, archive safety, spaces/permissions, signature/checksum mismatch and data preservation; complete native DMG/setup/upgrade acceptance and accurately document external release gates.

## External distribution acceptance — explicitly outside local completion

Developer ID credentials, license/publication approval, real published installer SHA/tag and downloaded clean-Mac acceptance remain open. No public signed/notarized distribution has been claimed or published. This is the credential/release gate already required by task 9.4 and the app-installation specification; tasks 9.1–9.5 mark implemented scripts, fixtures and local-bundle acceptance. Full spoken VoiceOver and visible notification banner remain human checks. See docs/PENDING_DECISIONS.md and docs/RELEASING.md.


## 12. Workspace improvements (2026-10-10)

- [x] 12.1 Configurable shortcuts and Command-B sidebar toggle; verify, commit and push main.
- [x] 12.2 Inline local reminder time, current notification icon and alert preference; verify, commit and push main.
- [x] 12.3 Login at system start with real macOS status; verify, commit and push main.
- [x] 12.4 Writable-first calendar ordering and default selection; verify, commit and push main.
- [x] 12.5 Down/up calendar task disclosure; verify, commit and push main.
- [x] 12.6 Pointer cursor on full interactive hit regions and repository rule; verify, commit and push main.
- [x] 12.7 All boards by default and columns grouped by board; verify, commit and push main.
- [x] 12.8 Verified move to another board from task editor; verify, commit and push main.

## 13. Approved asynchronous optimization (2026-10-11)

- [x] 13.1 Apply read-back verified changes immediately; reject stale refresh results before persistence.
- [x] 13.2 Bound independent reads to four and reconcile affected lists/calendars without incomplete reminder pruning.
- [x] 13.3 Cache several calendar ranges and prefetch a neighboring week without replacing the current view.
- [x] 13.4 Reduce repeated calendar projections and unnecessary UI work; preserve native cursor and keyboard contracts.
- [x] 13.5 Verify synthetic invariants, rebuild the app and push the approved optimization commits to main.
- [x] 13.6 Implement Google REST/OAuth in a separate branch, prepare OpenResearch comparison, and verify before the owner's authorization gate.


## 14. Workspace improvements (2026-10-12)

- [x] 14.1 Local Graphify/tgrep indexes, ignored caches and repeatable refresh instructions.
- [x] 14.2 Consolidate duplicate Google task-time tracking under the canonical open acceptance in section 19.2; implementation remains unfinished.
- [x] 14.3 Responsive smooth scrolling with native precise input and Reduce Motion.
- [x] 14.4 Task sorting, manual ordering and board menus with verified completed-task deletion.
- [x] 14.5 Readable date groups in date sorting.
- [x] 14.6 Thin sidebar separator.
- [x] 14.7 Persistent board ordering in column presentation.
- [x] 14.8 Add task directly to a board from its header.
- [x] 14.9 Bounded parallel completed-task deletion with durable group recovery and one local snapshot update (2026-10-13); synthetic concurrency/recovery tests, invariant suite and app build passed.

Implement without computer-use. Each feature receives a separate verified commit; rebuild dist/g-calendar.app before handoff. Push to main when explicitly requested by the owner.

## 15. Unified task list (2026-10-13)

- [x] 15.1 Unified all-board list with global date/title sorting, board tags, full-width leading layout and matching keyboard order; verify, build and push main as explicitly requested.

## 16. Calendar views (2026-10-13)

- [x] 16.1 Month grid with complete visible weeks, compact events/tasks, overflow opening Day, month navigation and empty-month grid.
- [x] 16.2 Subtle timezone-aware today highlight in Day, Week and Month, including native-header invalidation at date rollover.
- [x] 16.3 Add optional author support to docs/FUTURE.md.
- [x] 16.4 Persist Monday/Sunday/system first-weekday preference; default to Monday in every timezone; apply to weekly/monthly ranges and prefetch. Synthetic persistence, DST and regional-setting checks passed.

## 17. Calendar order and task layout (2026-10-13)

- [x] 17.1 Show calendar modes as Day / Week / Month.
- [x] 17.2 Bound task-column scroll viewport inside the detail pane; regression test fails on the original source and passes 50 assertions after the fix, including first/last board reachability and width/presentation transitions.
- [x] 17.3 Two-row task actions: Create above, gear settings then presentation picker below; native geometry checks and app build passed.

## 18. Task row metadata and header actions (2026-10-13)

- [x] 18.1 Place board tags beside task titles while keeping due dates in a stable trailing position; put the labeled Settings action after the presentation selector; standardize icon-to-text spacing in task header actions; record a future app-wide spacing audit and rebuild the app. Strict OpenSpec validation passed and the current app bundle was rebuilt.

## 19. Automatic notifications (2026-10-13)

- [x] 19.1 Decode Google reminders, independently read complete future events, reconcile pending requests with stable IDs, retire manual controls safely, retain process-lifetime refresh, preserve delivered history and serialize delete/shutdown races. 967 assertions, strict OpenSpec and optimized app build passed.
- [ ] 19.2 Prove independent Google task scheduled-time read/write with exact identity/read-back; public due remains date-only and private OAuth access is unavailable to the checked project. Browser site permission still blocks the live web-session experiment.

## 20. Calendar freshness and notification details (2026-10-14)

- [x] 20.1 Recheck the visible calendar range periodically while the app runs and on activation, respecting the existing five-minute cache TTL and refresh coalescing; invariant coverage added in commit `b4d5924`.
- [x] 20.2 Brand notifications with the app display name «Календарь» and show event title, localized date/time and optional location; preserve old notification payload decoding and stable request identity. Commits `eb8d3a1` and `8531a9f`; the relevant Calendar and reminder specs were updated with the implementation.

## 21. Voluntary author support (2026-10-14)

- [x] 21.1 Add persistent settings-footer action and approved native support sheet with CloudTips first, Boosty second, QR and branding; omit registration copy.
- [x] 21.2 Verify exact QR payloads and selected-provider actions, render Light/Dark offscreen without computer use, rebuild for authorized main publication. Focused source/bundle checks passed 35 assertions, invariant suite 975, strict OpenSpec valid=true.

## 22. Google first-run connection and visual distribution (2026-10-15)

- [x] 22.1 Make direct Google API the fresh-install and unset-preference default; preserve explicit `gws` selections and block workspace data access until Google is connected. Fixture coverage passes as part of the 980-assertion invariant suite.
- [x] 22.2 Implement selected first-run screen #3 with progress, cancel and safe error states; keep calendar/task workspace gated until authorization is available.
- [x] 22.3 Bundle the supplied public OAuth Client ID without a client secret; keep refresh/access credentials out of the bundle. Owner confirmed live sign-in on 2026-10-15; production consent-screen audience remains a public-release prerequisite.
- [x] 22.4 Connect first-run action to the PKCE loopback sign-in; persist refresh credentials in Keychain and only then allow read-only synchronization. Owner confirmed Google login, the final preferences step and calendar access on 2026-10-15.
- [x] 22.5 Keep `gws` opt-in in Settings with a clear optional label, segmented connection selector and executable-path check; never auto-install it or silently fall back to it.
- [x] 22.6 Implement the owner-selected calendar header #4, task header #3 and Google onboarding #3; build the app bundle. Owner approved DMG artwork on 2026-10-15; the portable embedded background and native alias resolution are implemented and checked.
- [x] 22.7 Keep the unsigned distribution/release workflow accurate for an owner without Apple Developer Program enrollment; `AGENTS.md` and `docs/RELEASING.md` prohibit Gatekeeper bypass and false notarization claims.

## 23. Versioning, update strategy and notification icon (2026-10-15)

- [x] 23.1 Add a SemVer/build-number helper and document the release-time invocation without creating tags or publishing assets.
- [x] 23.2 Integrate Sparkle 2.10.0 for ad-hoc builds without Library Validation; authenticate the feed and archives using EdDSA. Framework loading, real archive signatures and tamper rejection pass; first-open Gatekeeper acceptance remains external.
- [x] 23.3 Require the icon named by `CFBundleIconFile` to be present in app bundles during release verification; rebuild and verify the packaged icon against the approved source. Remove only the 71 stale registered build backups, register the current bundle and confirm delivery of a synthetic notification; visual banner acceptance remains manual.
- [x] 23.4 Relaunch the rebuilt app and obtain owner confirmation that a fresh notification displays the approved icon. Build 4 was opened at the owner's request; the owner confirmed the new icon on 2026-10-15 after the user icon-cache refresh.

## 24. GitHub updates and final onboarding preferences (2026-10-15)

- [x] 24.1 Embed pinned Sparkle 2 with EdDSA archive verification and a stable GitHub-hosted appcast; keep private signing material outside the repository.
- [x] 24.2 Add an automatic-update setting and a manual Check for Updates action; suppress updater activity in synthetic/demo modes.
- [x] 24.3 Add a second onboarding step after Google sign-in with automatic-update and launch-at-login choices, preserving explicit user preferences.
- [x] 24.4 Provide version/change-history and release preparation commands that produce signed update assets without publishing a release implicitly.
- [x] 24.5 Make README English by default with a prominent Russian-instructions link and an equivalent Russian README.
- [x] 24.6 Verify implementation, rebuild and push each logical task to remote main: updater/setup `4d58c77`, bilingual instructions `6413412`. Invariants 989, task layout 106, installers 26; real signed update/archive and isolated updater startup checks pass. Built app and final local preview are ready; no GitHub Release/tag published.

## 25. Completion audit: local notification details (2026-10-15)

- [x] 25.1 Cover the real retained local scheduler's native request with a regression test; add localized reminder time, resource title and exact-time trigger metadata without restoring retired editors.
- [x] 25.2 Rebuild, regenerate and verify preview assets, commit and push the correction to main. Invariants: 998; signed ZIP/feed and readonly DMG checks pass. Visual banner acceptance remains explicit in 23.4.

## 26. Approved Finder artwork and human acceptance (2026-10-15)

- [x] 26.1 Record owner confirmation of Google login, both onboarding steps and calendar access.
- [x] 26.2 Embed the approved Retina blue-wave background and arrow; create Finder aliases on the actual image and verify native resolution again after compression/remount.
- [x] 26.3 Complete final build/package verification and push the DMG artwork change to main. Actual readonly-mount alias resolution and background metadata checks pass; app rebuilt. Notification icon acceptance is tracked separately in 26.4.
- [x] 26.4 Resolve the still-old visible notification icon and obtain fresh human confirmation. After a reversible current-user IconServices cache reset and service/UI restart, the owner confirmed the new icon on the latest build-4 test (2026-10-15).

- [x] 26.5 Builds 3/4: give icon artwork its own resource filename, renew only the current app registration, verify positive/negative bundle fixtures and request acceptance using a visibly build-labeled test banner. Visible icon acceptance is tracked in 26.4.

- [x] 26.6 Reproduce corrupt legacy ICNS sizes, rebuild them with the native encoder and guard all ten representations against the approved raster master.

## 27. Workspace follow-up (2026-10-17)

- [x] 27.1 Create secondary Google calendars with explicit Save, scope upgrade and exact read-back; inspect edit/delete API limitations.
- [x] 27.2 Reduce large task list and month-calendar scroll work with reproducible synthetic checks.
- [x] 27.3 Preserve event duration when changed start invalidates end; clarify validation text.
- [x] 27.4 Fix save hangs and add bounded local seven-day diagnostics with settings and cleanup.
- [x] 27.5 Match calendar search inset to task search.
- [x] 27.6 Produce five sidebar image concepts and keep them in local plans pending owner selection.


## 28. Selected sidebar: Quiet macOS (2026-10-17)

- [x] 28.1 Implement the owner-selected first sidebar concept for Calendar and Tasks: fixed navigation, compact scrolling sources, shared selection markers, independent calendar visibility and pinned account/settings status; verify native rendering, actions, resizing and rebuild the app. Offscreen sidebar: 183 assertions; invariant suite: 1145; task layout regression: 106; current-source app bundle rebuilt.


## 29. Google account photo (2026-10-17)

- [x] 29.1 Request optional OpenID Connect profile permission at explicit sign-in, load the active subject's name/photo in the background, preserve old credentials and system-avatar fallback, verify scope/security/thumbnail/UI fixtures, rebuild and push a separate main commit. Invariants: 1169; offscreen sidebar/avatar: 197; current-source app build and strict OpenSpec validation passed.

## 30. Large task collections and calendar responsiveness (2026-11-24)

- [x] 30.1 Evaluate fast-anything v0.8.7 at `1fdf12ef68defc80e2624c5c5bcd94be70c90641`. The repository-local package matches the reviewed files, installed with the owner's exception for SkillSpector's missing generated references. The upstream Python fixture passed 33/33 checks and the CLI restored the original source byte for byte after the benchmark. Swift is outside the CLI's supported languages.
- [x] 30.2 Reuse ordered task presentation across unrelated updates, keep stable task identities and lay out date headings and cards in one lazy stack. Check scope, search, filters, dates, sort order and keyboard behavior against synthetic fixtures.
- [x] 30.3 Render visible date-only calendar items lazily and reuse timestamp formatters at the Google boundary. Verify the calendar can show the final item by ID and that offsets, fractions, invalid timestamps and exact read-back semantics remain consistent.
- [x] 30.4 Verify the optimized build with offscreen task scrolling, keyboard selection and the last task in both list and column layouts. Run 1,466 model assertions, 992 native assertions, 123 task workspace assertions, 13 drag/drop assertions and 197 sidebar assertions. Rebuild `dist/g-calendar.app`. [Measurements and commands](../../../docs/ASYNC_OPTIMIZATION.md#синтетические-замеры-2026-11-24)

## 31. Rust migration foundation and prototype — 2026-12-09

- [x] 31.1 Record the current fixture baseline (1,466 assertions), map Calendar/Tasks/macOS service parity from source and tests, and document lessons and limits from Arke, Mimvox, and Serein.
- [x] 31.2 Add the Rust workspace and an egui/eframe macOS prototype with an isolated synthetic mode, approved visual tokens, and initial Rust tests. `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked --offline -- -D warnings`, and `cargo test --locked --offline` pass (2 prototype tests).
- [x] 31.2a Wire the synthetic Tasks pane to Rust task filters, case-insensitive search and in-memory completion toggles; add four UI-state tests. This is prototype behavior only; visual, keyboard and VoiceOver acceptance remains open in 31.4.
- [x] 31.3 Build the Rust `dist/g-calendar.app` using the existing shell packaging workflow; verify Info.plist, arm64 executable, embedded resources, and local signature. GUI startup/quit and AccessKit inspection remain in the feasibility gate.
- [ ] 31.4 Pass the feasibility gate for layout, appearance, keyboard navigation, VoiceOver-facing labels, and supported window widths before expanding the Rust UI.

## 32. Rust domain and projections

- [x] 32.1a Implement strict `DateOnly` parsing/serde and synthetic Calendar/Event/TaskList/GoogleTask API decoding, including date-only Tasks due, reminder validation, event identity, recurrence/status fields and all-day exclusive-end semantics. Timezone conversion and Swift cache-format compatibility are covered by the related range/snapshot fixtures.
- [x] 32.1b Add typed `WorkspaceSnapshot`, `CalendarRangeCoverage`, and `CalendarRangeCacheEntry` with Swift Codable camelCase/acronym keys, ISO-8601 dates, omitted optional fields, and legacy snapshots without range metadata; seven Rust fixtures pass.
- [x] 32.1 Port typed Calendar, Event, Task, TaskList, account, identity, date-only, timezone, recurrence, and permissions models with serialization compatibility fixtures. `CalendarAccessRole` preserves the raw Swift-compatible role while mapping unknown roles to read-only behavior.
- [x] 32.2a Port Task filters, overdue status, date groups, selected-list validation, duplicate-ID-safe board grouping, responsive board thresholds/widths, and Foundation-compatible localized search. Persisted ordering and pure keyboard policy are covered by 32.2e/g; native focus wiring remains a UI gate.
- [x] 32.2b Port calendar grid/card geometry, date-only and undated projections, timezone-aware day intervals, DST hour marks, all-day exclusive end and timed-event overlap lanes. Five Rust tests cover 23/25-hour days, midnight gaps, skipped-date normalization, cross-midnight clipping and dense overlaps; broader calendar navigation/projection remains open.
- [x] 32.2c Port Manual/Date/Title task ordering, iterative hierarchy traversal, stable sibling positions, move predecessor and shift availability, plus sparse date groups. Foundation `localizedStandardCompare` is used on macOS; synthetic coverage includes case, Cyrillic, diacritics, numeric titles, emoji and deterministic ties.
- [x] 32.2d Port day/week/month range generation, Monday/Sunday week starts, month-grid padding, local navigation and DST-safe day enumeration. Four tests cover leap/year boundary grids, 28/35/42-day months, month navigation, week starts and a 23-hour DST day; saved system week-start preference remains open.
- [x] 32.2e Port task-workspace preference model, legacy sort-mode migration, per-board/global sort settings, board-order reconciliation and move policy. Three tests cover defaults, round-trip and server additions; account-scoped durable storage remains open.
- [x] 32.2f Port shared calendar projection, event visibility/search and local date spans, date-only/list-scoped Tasks, undated-once rows, shared row height, content states and explicit projection cache invalidation. Foundation-compatible localized search covers task filters, undated tasks, events and projected tasks; synthetic tests cover DST/end-midnight, all-day exclusive end, and empty/unknown search states.
- [x] 32.2g Port pure task keyboard command mapping, collapsed-group/column visible rows, composite selection, boundary movement and refresh reconciliation. Three synthetic tests pass; wiring these commands to eframe/native focus remains in the UI feasibility workflow.
- [x] 32.2 Port task filters, sorting, board order, keyboard-selection policy, calendar projections, week/day/month ranges, DST behavior, overlap layout, and date-only/all-day rules with parity tests. Native keyboard focus and runtime acceptance remain in 31.4, 34.3, and 35.3.
- [x] 32.3a Port latest-wins/coalescing refresh policy, typed query and read summary, residual scope calculation, request identity, and foreground/speculative failure handoff; seven synthetic tests pass.
- [x] 32.3b Port bounded five-range cache, legacy single-range adapter, metadata/range TTL, active-range protection, targeted replacement, verified event mutation, and one-week prefetch policy; eight Rust tests pass.
- [x] 32.3c Add all-or-nothing page collection with strict item-object shape, Swift-compatible token handling, repeated-token detection and the 1,000-page bound; six Rust tests use existing page fixtures and synthetic failure cases.
- [x] 32.3d Port snapshot acceptance revision checks, stale-read rejection before merge/commit, verified-mutation invalidation, and async freshness guards; five tests cover accepted, stale, invalidated, and failed commits.
- [x] 32.3e Port typed verified snapshot reducers for task/event/calendar/list upserts, moves, deletes, composite identities, and cache-aware event mutations; four Rust tests pass.
- [x] 32.3 Port refresh coordination, bounded pagination, calendar range coverage, cache migration, stale-result rejection, and last-known-good snapshot reducers with synthetic failure tests.

## 33. Rust Google and durable-data boundaries

- [x] 33.1a Port the closed 20-operation Google REST request boundary with fixed Calendar/Tasks hosts, exact routes and methods, strict query/body allowlists, resource-segment encoding, literal `@me` route alias, explicit mutation-authorization markers, and synthetic malicious-input coverage; eight Rust tests pass.
- [x] 33.1b Port strict Google Desktop OAuth configuration, independent PKCE verifier/state generation, authorization URL/form encoding, loopback callback validation, authorization-code exchange, scope checks, userinfo subject binding, and cached refresh-token flow; 11 synthetic OAuth tests pass.
- [x] 33.1c Port Google HTTP runner retry, token-refresh, cancellation, deadline and sanitized-error policy behind fakeable HTTP/token interfaces; never retry a write. Focused runner tests: 13 passed.
- [x] 33.1d Implement the macOS streaming HTTP adapter with bounded response capture and redirect rejection, then synthetic adapter tests; 6 passed.
- [x] 33.1e Port account-scoped Google credential storage to macOS Keychain with secret-free diagnostics and fake-store fixtures; 9 synthetic credential tests pass.
- [x] 33.1f Connect the Rust product shell to bundled OAuth configuration, cancellable browser sign-in, account-scoped snapshot storage, Google Calendar/Tasks reads, and bounded parallel collection. The application code compiles with the Rust target and is covered by the current workspace build/test; GUI launch and account sign-in remain runtime/manual gates.
- [x] 33.1 Port direct Google REST and OAuth PKCE/callback validation, refresh coordination, account isolation, and Keychain access behind typed Rust interfaces; Google read collection service is also implemented with bounded all-or-nothing pagination and typed Calendar/Tasks decoders. Browser sign-in and sync are wired into the product shell in stages 34–35.
- [x] 33.2 Port optional `gws` execution with the existing allowlist, separate argument vector, bounded process execution, privacy-safe diagnostics, and fake-process tests. REST/GWS session routing now covers app reads, exact reads, mutations, recovery, local reminders, and notification reads; transport preferences apply after restart and refuse switching while any legacy or profile journal may be pending. A synthetic app test verifies task insert plus exact GET through the fake `gws` process and checks the fixed diagnostic schema.
- [x] 33.2a Implement the typed `gws` process boundary with fixed commands/argv, output and timeout limits, read cancellation, uncertain-write diagnostics, and 9 fake-process tests. Connecting it to selectable app transport settings remains open in 34.4.
- [x] 33.2b Adapt the typed `gws` executor to the shared Google request executor, preserve possibly-submitted write outcomes, classify unsubmitted transport failures, and add fake-process contract tests; app-wide transport selection and journal identity remain open.
- [x] 33.3 Port explicit event/task/list writes, exact read-back, cross-board moves/reorders, mutation journals, restart recovery, and demo isolation; test only with synthetic transports.
- [x] 33.3a Implement the isolated typed mutation service for event/task/list writes, exact read-back, cross-board moves/reorders, durable account journal, read-only recovery, and demo isolation; 12 synthetic tests pass.
- [x] 33.3b Connect task completion, task creation, and event creation to the service, account journal, snapshot reducer, and refresh cancellation. Creation forms preserve drafts across failed/uncertain outcomes; runtime acceptance remains open.
- [x] 33.3c Connect the remaining edit/delete/list/order mutation UI flows and prove recovery behavior through a synthetic application-level executor.
- [x] 33.3c1 Connect task and event edit/delete forms to typed writes, exact resource identity, account journal, read-back, and verified snapshot reducers. Synthetic app tests cover field/identity matching and composite deletion; GUI acceptance remains open.
- [x] 33.3c2 Connect task-list create/edit/delete UI through the account journal, exact read-back, read-only recovery, and composite list reducer. Confirmation is explicit for deletion, which also removes the list's cached tasks.
- [x] 33.3c3 Exercise task, event, and list recovery end to end through a synthetic application executor that drives app message/reducer transitions; synthetic transport tests cover uncertain task deletion, event edit, and list deletion, journal read-back, one-write behavior, and persisted snapshot reduction.
- [x] 33.3c4 Connect manual task reorder and cross-board move through the account journal, exact read-back, recovery routing, and snapshot reducer. App fixtures cover verified moves, ambiguous restart recovery, and a single write; local metadata migration keeps the source until reminder cancellation can be verified.
- [x] 33.4a Port thread-safe in-memory and atomic JSON snapshot stores, ISO-8601 compatibility, corrupt/missing cache behavior, and macOS Application Support location; four Rust tests pass.
- [x] 33.4 Port atomic cache and local task metadata/preferences with account scoping, legacy compatibility, and credential separation.
- [x] 33.4b Add account-scoped atomic task preferences and task metadata stores, preserve the old `UserDefaults` key and `local-task-metadata.json` format/path, and keep credentials in Keychain. Rust tests cover profile isolation, migration, corrupt/missing data, atomic writes, and redacted errors; favorite integration is complete and reminder scheduling remains open in 35.1.

## 34. Rust calendar and task workflows

- [x] 34.1a Connect the Rust workspace navigation, calendar/task selectors, search/filter controls, range navigation, sync states, and calendar visibility intents to the account snapshot. Full keyboard/VoiceOver, visual, and runtime acceptance remains open in 31.4 and 35.3.
- [ ] 34.1 Implement the calendar/task navigation shell, selectors, search and status states using the accepted Rust UI gate.
- [ ] 34.2 Port calendar day/week/month, event details and draft editors, read-only/recurrence safeguards, local date-only task regions, scrolling, and responsive layout.
- [x] 34.2a Add a Google-backed event creation form for writable calendars, timed/all-day values, calendar time zones, and inclusive all-day end dates; synthetic tests cover date conversion, DST gaps/ambiguity, and interval validation. Edit/delete were still open at this sub-slice and were wired later in 34.2b.
- [x] 34.2b Wire non-recurring writable event edit/delete through the Google mutation journal and exact read-back. The event editor preserves untouched location, uses exact identity and all-day exclusive-end semantics, and deletes through confirmed authorization; GUI verification remains open.
- [ ] 34.3 Port task list and column presentations, board/task sorting and ordering, search and filters, task drafts, completion, deletion, favorites, drag/drop, keyboard navigation, and recovery feedback.
- [x] 34.3a Connect task creation and completion controls to verified Google writes; task creation validates date-only due values and retains its draft through recovery. Synthetic UI/form, service, reducer, and full workspace tests pass; edit/delete were still open at this sub-slice and were wired later in 34.3b.
- [x] 34.3b Connect task edit/delete to verified writes, exact list/task identity, durable recovery, and the snapshot reducer. Notes and due-date clearing are explicit; deletion requires confirmation. Favorites, drag/drop, and keyboard wiring were open at this slice and are tracked below.
- [x] 34.3c Add task-list create/rename/confirmed-delete controls and connect them to verified Google writes, account journal, recovery, and snapshot reduction. Deleting a list removes its cached tasks; later UI slices address favorites, drag/drop, and keyboard wiring.
- [x] 34.3d Port the task metadata move-preparation rule: persist the merged destination first, prefer destination reminder time, OR the favorite flags, reject cross-profile moves, and retain the source until notification cancellation is verified. Synthetic tests cover value precedence, source retention, and cross-profile rejection.
- [x] 34.3e Connect task favorite display and toggle to the account-scoped local metadata store. Preserve reminder metadata, validate the composite task identity against the current snapshot, update UI only after persistence, and report persistence errors without changing Google payloads.
- [x] 34.3f Add egui drag/drop for task reorder-before and cross-board moves; validate composite identities against the current snapshot, route exact writes through journal/read-back/recovery/reducer, and preserve local metadata without sending it to Google. Synthetic UI and app tests cover drop behavior and ambiguous recovery.
- [x] 34.3g Port batch deletion of completed tasks with exact preflight, bounded parallel writes, durable grouped recovery, composite snapshot reduction, local reminder cleanup after verified deletion, explicit confirmation, and isolated demo behavior; synthetic service, app, reducer, and UI tests pass.
- [ ] 34.4 Port settings, onboarding, themes, shortcuts, support, diagnostics, and updater controls with isolated fixture behavior.
- [x] 34.4a Connect legacy-compatible appearance and week-start preferences to the settings UI, follow the system theme/week start, and show safe notification status details. Synthetic app/UI coverage verifies persistence, dynamic Light/Dark changes, copy parity and no permission prompt; full suite passes.
- [x] 34.4b Port typed workspace shortcut defaults, validation, conflict rules, legacy JSON compatibility and fixed-key UserDefaults bridge; settings UI and all nine runtime actions preserve text-field focus, exact modifiers, non-repeat behavior, and printable ASCII symbol mapping under synthetic tests.
- [x] 34.4c Add the closed-schema local diagnostics logger with bounded asynchronous writes, disable-generation invalidation, private file modes, rotation, retention, symlink-path rejection and selective clear; wire the legacy preference, launch and Google HTTP request logging, and settings toggle/open/clear controls. Synthetic tests verify payload privacy, OAuth exclusion, and asynchronous clear.
- [ ] 34.4d Port onboarding, support actions, and updater controls with isolated fixture behavior; synthetic/demo modes must not start update helpers or open account-backed services.
- [x] 34.4d1 Add an explicit `--demo` Rust launch path with a current synthetic calendar/task snapshot, in-memory-only stores, no account transport/credential/diagnostics initialization, and read-only UI. App tests verify the synthetic fixture and blocked Google-write/external-helper intents; owner bundle launch and visual acceptance remain in 31.4/35.3.
- [x] 34.4e Record mutation lifecycle outcomes after exact verification through a typed diagnostics observer; tests cover verified and uncertain writes without logging user payloads.

## 35. Rust macOS services and application lifecycle

- [x] 35.1 Port local notification scheduling, permission UX, automatic Google reminder reconciliation, account scoping, and demo/test scheduler isolation; event/task local reminders and user-facing notification status are implemented with synthetic coverage.
- [x] 35.1a Port account-scoped local event reminder persistence with the legacy Swift filename, composite event key, and Apple reference-date JSON coding; five synthetic store/compatibility tests pass. Notification scheduling remains open.
- [x] 35.1b Port deterministic Google popup reminder planning with the Swift stable-ID algorithm, exact seconds, timezone-aware display data, 30-day horizon, deduplicated popup offsets, and safe stale-removal planning. Nine synthetic planner/payload tests pass.
- [x] 35.1c Add a typed macOS UserNotifications boundary plus deterministic fake, explicit permission/status, exact-second non-repeating calendar triggers, profile-scoped metadata, and pending-only versus delivered cancellation semantics. Eight backend/reconciliation tests and strict Clippy pass.
- [x] 35.1d Connect the planner/backend to account-scoped app settings, bounded Google reads, lifecycle refresh, generation invalidation, and synthetic application orchestration tests. Legacy Swift UserDefaults settings are imported once; failed/incomplete reads preserve the old schedule, and stale generations cannot mutate a switched/disabled profile.
- [x] 35.1e Add the user-facing local Calendar Event reminder editor; keep it limited to timed, non-recurring writable events and preserve exact local time, composite identity, metadata-first save, cancel and account-switch behavior. Local-only edits use exact `EventGet` without a Google write; synthetic tests cover denial, scheduler failure, stale/incomplete reads, profile isolation, and deletion cleanup.
- [x] 35.1f Preserve foreground notification presentation (banner, list, sound) through the Rust macOS adapter. The strongly-retained native delegate returns exactly banner/list/sound presentation options; backend tests cover the option mapping.
- [x] 35.1g Add the user-facing local Task reminder editor and connect task reminder save, completion/deletion cancellation, metadata migration, account switching and restart reconciliation through the app. 35.1g1 and 35.1g2 are covered by synthetic app, metadata-store and mutation-recovery tests.
- [x] 35.1g1 Add Task reminder input and connect metadata-first save, exact local-only TaskGet, explicit permission, schedule/cancel, and generation-safe profile reconciliation; reminder-only edits must not mutate Google Tasks. Focused Rust tests cover exact GET without Google mutation, exact time/DST validation, permission denial, scheduler failure, disable, profile isolation, failed reads, and stale generations.
- [x] 35.1g2 Preserve Task reminder behavior on completion, confirmed deletion and cross-list move, including source/destination metadata precedence and restart recovery. Full synthetic suite: 304 Rust tests; Swift behavior oracle: 1,466 assertions.
- [x] 35.1h Port notification status details for alert/sound settings and foreground-delegate readiness into the user-facing settings UI, preserving Swift copy and excluding runtime identifiers. Settings status reads do not request permission.
- [x] 35.2a Port the macOS 13+ `SMAppService` main-app login-item adapter, including status/approval mapping, explicit register/unregister, System Settings navigation, demo isolation, and synthetic service tests. Runtime behavior in the owner-built signed bundle remains part of 31.4/35.3.
- [ ] 35.2 Port login item, application lifecycle, window behavior, native menus, and current Sparkle updater integration through Rust/macOS adapters.
- [ ] 35.3 Verify privacy, accessibility, keyboard focus, appearance, resizing, and all loading/empty/offline/stale/error/recovery states against the documented matrix.

## 36. Rust cutover and final parity

- [ ] 36.1 Translate all maintained Swift fixture-test intent and synthetic acceptance cases into Rust, including security and failure-recovery paths; Rust tests must run without live Google writes or macOS notification permission.
- [ ] 36.2 Compare the Rust optimized build with the same Swift synthetic workloads and report launch, UI latency, scroll work, and memory without presuming an improvement.
- [ ] 36.3 Adapt shell build/test/package scripts to make the Rust implementation the default while preserving their formats, artifact paths, bundle resources, and release safeguards.
- [ ] 36.4 Retire Swift application and test sources from active product/test targets only after every capability parity gate passes; confirm the bundle and test suite have no Swift dependency.
- [ ] 36.5 Run Rust formatting, Clippy, workspace tests, app bundle build and source/artifact review; refresh verification and provide `dist/g-calendar.app` for manual owner testing.
