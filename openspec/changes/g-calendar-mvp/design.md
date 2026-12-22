## Context

См. proposal и `docs/requirements.md`. Исходный репозиторий практически пуст; продуктовые и security ограничения зафиксированы в `docs/ACCEPTANCE_CONTRACT.md`. Локальный `gws` авторизован и прошёл CalendarList/TaskLists read-only smoke по предоставленной проверке, но приложение не должно читать его credential store. SwiftUI executable вручную собран, упакован в минимальный `.app`, запущен и закрыт из CLT. Текущий SwiftPM manifest compiler падает с undefined `PackageDescription.Package.__allocating_init(... swiftLanguageVersions ...)` даже на стандартном шаблоне; полноценный Xcode не выбран/не подтверждён. Это реальное build risk для coder, а не повод молча заявить SPM success.

## Goals / Non-Goals

**Goals:**
- Native application UI/lifecycle, direct Google REST API as the default connection, a required first-run Google account sign-in, local read-only Google integration and cache; week/day + task workflows; safe user-triggered writes validated with fixtures plus an owner-approved create/read-back smoke limited to synthetic objects; opt-in task and local-only timed Calendar event reminders.
- A reproducible app bundle build from the checked-in source and scripts, even if the active SwiftPM installation requires a documented direct-compiler fallback.
- A clear security boundary between UI operations, Google OAuth/Keychain credentials, direct API calls and the optional constrained gws process.

**Non-Goals:**
- Google parity, a web wrapper, paid/hosted services, background push receiver or credential migration.
- Production/personal-object mutations, invitations/email, notification permission prompts during automated tests, login helpers or public release signing. The separately authorized live acceptance may operate only on this run's own synthetic event/task, with exact GET before and after each mutation and private IDs; no unrelated resource or broad cleanup is in scope.
- Pending offline-write queue or claims that local task/event reminder times are Google-synced.

## Decisions

Current owner decision 2026-10-05: Pixel Paper is the approved visual foundation; only the Color Atlas compact task-list metadata layout is adopted. See `design/DESIGN.md` and the acceptance record in `docs/verification.md`. Rejected variants were removed. Implementation and fixture/computer-use testing have resumed, including final code plus visual spacing acceptance for modal and primary surfaces. Historical environment notes below are checkpoints, not current build/test verdicts.

1. **Native UI: SwiftUI first, small AppKit bridges.** This is a single-platform macOS product. Use `NavigationSplitView`, native toolbar/list/search and semantic/system appearance. AppKit is limited to gaps such as NSApplication activation or window behavior; no embedded browser. Tauri is deferred: Cargo/Rust is absent, and its WebView/JS-to-Rust stack adds no MVP benefit. Keep `docs/ui.md` as a visual contract, not an instruction to build a web app.

2. **Google adapter: REST by default; gws is optional.** A fresh install or unset transport preference selects direct Google Calendar and Tasks API access. The first-run screen gates the workspace until an explicit OAuth sign-in completes using the app's configured Desktop OAuth client, PKCE and validated loopback callback; refresh credentials are stored only in Keychain. Calendar/task reads begin only after sign-in, and no Google mutation occurs during onboarding. `gws` remains an explicit secondary choice in Settings and is never auto-installed or selected as a fallback. When selected, `GWSExecutableResolver` uses a user-configured path and safe standard candidates (including `$HOME/.local/bin/gws`); `ProcessRunner` uses a separate argument vector, timeout/output limits and allowlisted operations. The app does not read or export gws credentials or invoke auth-changing commands.

3. **Typed domain layer, pagination and last-good cache.** Convert gws JSON to app-owned event/task/calendar models. List pages must be fully traversed; repeated event expansion and timeZone are explicit query choices. API errors, process errors, malformed JSON, and partial pagination produce an error state, not an empty collection. Commit a new cached snapshot atomically only after all required pages succeed. On failure preserve prior cache and mark stale/error. No offline mutation queue. Logs contain operation category and safe error metadata only, never titles, email, raw requests or auth material.

5. **User-triggered writes with explicit boundaries.** UI edits remain drafts until Save. Real create/update/delete operations are only started from the corresponding user action; deletion requires confirmation. Read-only calendars expose no writes. Automated fixture tests inject a clearly-named fake `ProcessRunner` and assert exact command/argument construction. Separately, the owner has authorized a current-run-only synthetic event/task lifecycle through the actual app UI/adapter. Keep exact IDs in a private local ledger; GET that exact ID and validate its unique marker before each mutation, then GET it again and verify the result. Delete only exact objects created by this run. Personal objects are never touched. Event attendee/invite fields are not part of MVP. Recurring event instances are displayable but not editable until exact scope UI is implemented.

5. **Separate Google fields from local reminder extensions.** Google Tasks `due` maps to calendar date only. Store task reminder time, favorites, and a user's exact local time for one supported timed non-recurring Calendar event separately in app support data keyed by stable resource identity (`calendarID + eventID/occurrence`); never send local fields in Google JSON and never mirror Google reminder preferences as local defaults. Do not prune an event reminder merely because its event is outside the latest range query; require exact removal evidence or explicit user action. Cache and sidecars contain no credentials.

6. **Notification scheduler behind a protocol.** A `ReminderScheduling` boundary wraps `UNUserNotificationCenter`; the UI asks permission only after the user explicitly enables a reminder. Stable identifiers deduplicate. Task completion/deletion cancels its reminder; event reminder clear/cancel uses composite identity and exact removal evidence. Use full date components including seconds; reconcile after activation/wake without claiming delivery. Expose read-only authorization/pending/delivered counts. Unit tests use fake scheduler; OS banner visibility and Focus/sleep behavior are not automated-pass claims. Closing a window hides it; explicit Quit exits the process.

7. **Build strategy is an engineering gate.** First investigate the known SwiftPM manifest-link failure on the actual environment without installing tools or mutating global configuration. If a safe, checked-in `swift build`/`swift test` route is established, use it. Otherwise use a documented script with pinned assumptions that invokes existing `swiftc` and Apple SDK frameworks, assembles `dist/g-calendar.app` with stable bundle identifier and Info.plist, and runs a local focused fixture test executable. Record the true SwiftPM failures in `docs/verification.md`; do not call a fallback `swift build` or `swift test`. No signing, notarization, installer or login item.

8. **Isolated synthetic demo mode.** An explicit app argument selects only synthetic fixtures and a separate data directory; it MUST not invoke `gws`, load personal app cache, or request UserNotifications permission. This permits native GUI smoke and visual QA without showing personal Calendar/Tasks content.

## Risks / Trade-offs

- [SwiftPM/CLT incompatibility] → coder reproduces on this machine, searches only safe local alternatives; if unresolved, direct compiler script and transparent failed-SwiftPM evidence.
- [Google OAuth project/client not configured] → keep first-run workspace gated; do not request users to create OAuth projects or import configuration. The app's Desktop OAuth client configuration must be supplied and verified before first-run acceptance.
- [gws CLI changes or schema discovery/network failure] → pin/document tested version where possible, strict JSON/error parsing, compatibility fixtures, user-configurable executable, and stale cache.
- [GUI PATH/config mismatch] → absolute executable resolution, preserve current user HOME/config lookup, explicit settings validation without displaying credentials.
- [unauthorized writes] → prohibit production/personal mutations; allow only current-run synthetic event/task operations explicitly recorded in `docs/HUMAN_APPROVALS.md`, with exact GET before and after each mutation. Fixture tests remain the default for all other writes; read-only calendar enforcement and unsupported recurrence/invitations remain explicit.
- [Quota and network failure] → user-triggered/controlled refresh, local cache, respectful retry/backoff for transient errors; never claim permanent free API usage.
- [Task due-time mismatch] → date-only Google model and separate labelled local reminder store.
- [Notification delivery differs by settings/sleep] → request permission in context, show permission status, document OS limitations, label end-to-end banner delivery needs-human-verification.
- [Private data leaks through cache/logs/screenshots] → local-only cache path, no titles in default logs, synthetic or empty screenshot fixture, review tracked files before acceptance.

## Migration Plan

No existing application data is migrated. A fresh install or unset transport preference selects Google account access and shows a required sign-in screen until authorization is saved. Existing installs with a durable pending mutation retain their prior transport for exact recovery; other unset preferences migrate to Google. Successful authorization starts read-only synchronization and atomically seeds a cache; failures preserve any prior snapshot and provide retry. `gws` remains opt-in in Settings. Local reminder metadata is versioned separately. Upgrade errors preserve the last valid data and report a safe diagnostic. Rollback means quit and remove/replace only the newly-built `dist/g-calendar.app`; do not delete user cache automatically.

## Open Questions

- The owner has not enrolled in Apple Developer Program and does not plan to. DMG source-distribution design must therefore explain the unsigned first-open macOS warning without disabling Gatekeeper or claiming notarization.
- The owner supplied the app-owned public OAuth Client ID and it is bundled. Confirm Desktop client type and production consent-screen audience during live sign-in acceptance; end users do not create OAuth clients.
- Can the installed SwiftPM be repaired by a source-level manifest/build invocation, without changing system tool installation or configuration? Coder must test and decide based on exit status.
- Is direct `swiftc` adequate for both focused tests and repeatable app bundling while the SwiftPM defect persists? Must be demonstrated with actual commands.
- Exact minimum macOS deployment target and recurrence boundaries should follow successful SDK compile and fixture tests; no unsupported target should be hard-coded before validation.
- Synthetic Google write/read-back smoke is explicitly owner-authorized for this completion run but remains not-run until documented. Production writes, visible notification permission/banner, signing/notarization, and login behavior remain human approval/verification gates.


## Workspace improvements (2026-10-10)


Этап 1: добавить модель сочетаний, сохранение в UserDefaults, проверку конфликтов и сброс. Настройки редактируют все команды рабочего пространства; ⌘B меняет NavigationSplitViewVisibility через запрос модели. Фиксированные ⌘Q, Return/Escape и навигацию стрелками не переназначать. Проверить сохранение, конфликты и defaults.

Этап 2: редактор задачи получает отдельный переключатель и DatePicker локального напоминания. После read-back успешной записи сохранить напоминание для полученного task ID; сбой напоминания не повторяет Google запись. Задать Info.plist alert style и уникальное актуальное имя icon resource. Показать системный стиль и путь к настройкам. Не изменять глобальные настройки macOS.

Этап 3: новый сервис LoginItemSettings на SMAppService.mainApp. Настройки читают реальный статус enabled/requiresApproval/notRegistered/notFound, показывают ошибку и ссылку на системные настройки; demo не регистрирует автозапуск.

Этап 4: чистая сортировка writable first, затем локализованное имя и ID; контекст по умолчанию выбирает writable. Существующий явный выбор сохраняется пока присутствует, видимость календарей независима. Проверить пустой список и только read-only.

Этап 5: заменить только иконку раскрытия календарных задач на down/up; сохранить действие, счётчик и accessibility.

Этап 6: общий AppKit cursor rect для SwiftUI и нативных интерактивных контролов. Область совпадает с hit region, disabled исключаются, текстовые поля сохраняют I-beam. Проверить cleanup курсора; добавить правило в AGENTS.md и docs/ui.md.

Этап 7: nil selectedTaskListID означает все доски и является default. Сохранить nil после refresh и удаления выбранной доски. В sidebar и selector добавить Все доски. Колонки показываются только в этом scope и группируются по TaskList с устойчивыми составными task identity; фильтры применяются ко всем доскам. Конкретная доска всегда список. Задать явную ширину колонок и один вертикальный scroll внутри каждой колонки без перекрытия. Проверить фильтры, scope, сортировку, keyboard identities и узкое окно.

Этап 8: редактор всегда показывает Picker доски. Новый taskMove invocation с source tasklist/task и destinationTasklist, пустым body, авторизацией userSave. Проверить точное чтение целевой и отсутствие в исходной доске, сохранить ID и локальные metadata. Добавить поддержку demo, refresh scope, journal recovery. Проверить успешный перенос, неподтверждённый результат и recheck без повторной записи.


## Workspace follow-up implemented 2026-10-12

The owner requires local Graphify/tgrep caches in the repository root, ignored by Git. Explicit scripts/index-code.sh updates and validates them; retrieval remains separate. Graphify Swift AST is a navigation hint, not compiler proof. Automatic notifications and Google task-time transport remain a separate follow-up after the interface work; no computer-use is permitted for this implementation phase.

A local NSEvent monitor smooths only coarse wheel steps over 0.1 seconds using Foundation-only ScrollInterpolation; native precise input, momentum and Reduce Motion retain their behavior. Calendar clip-bound observers continue synchronizing the native axes, and keyboard task selection uses a short Reduce Motion-aware scrollTo animation.

TaskOrdering owns stable sorting, hierarchy-aware manual position order, date grouping and persisted workspace preferences. Same-board taskReorder has its own operation and empty tasks.move request with previous/parent, preflight exact reads and fully paginated sibling-order verification. Uncertain writes retain the existing durable read-only recovery. Explicit completed deletion uses a confirmed identity set and groups of at most four independent taskDelete operations, each with exact completed-state preflight and absence verification. Confirmed ancestors and descendants use separate groups. One journal lease persists the whole group before submission and retains every uncertain identity for read-only recovery after restart; uncertainty stops new groups without repeating writes. Reopened tasks are skipped. Verified local removals update the snapshot and cache once. tasks.clear is not used because it hides completed tasks rather than deleting the confirmed identities. Presentation changes use per-board modes and local boardOrder, reconcile live board IDs, and preserve keyboard identities.

TaskBoardRows is shared by list and columns. Date groups add heading gaps while retaining lazy row creation. TaskBoardHeader provides board dragging and menu alternatives; Add Task remains reachable for empty, filtered and collapsed boards. A separate newTaskBoardID targets the existing task editor without changing the workspace scope and is reset on dismissal. New view state uses StateObject/ObservableObject to avoid the installed CLT SDK's unavailable SwiftUIMacros.StateMacro plugin. The sidebar border is a noninteractive native separatorColor overlay.

## Automatic notification service (2026-10-13)

The owner requested automatic event scheduling independently of the unresolved Google Tasks precise-time transport. CalendarInfo preserves user defaultReminders; CalendarEvent preserves reminders/useDefault/overrides and current-user declined state. Optional fields preserve old-cache compatibility and unknown is distinct from disabled. Public Tasks due remains date-only and cannot supply task notification time.

AutomaticNotifications.swift has a pure Google popup planner, a separate complete catalogue/event reader with four bounded workers, and an actor schedule coordinator. The 30-day notification horizon reads 28 additional days of event starts to cover Google's largest advance offset. Each recurring occurrence/offset/account has a stable request ID. Unknown settings and per-calendar read failures preserve previous pending requests. OS add failure defers cleanup; unchanged requests are not rewritten. Exact deletion, in-flight add, shutdown and queued refresh are serialized to avoid resurrecting deleted notifications.

The model owns the process-lifetime timer, activation/wake/timezone subscriptions and refresh triggers; scheduling does not depend on an open window or workspace range. Switching/logout stops the old coordinator and removes its pending requests before restart. Global disable also removes owned requests whose JSON payload is corrupt, using raw namespace metadata. Cancellation preserves delivered history. Legacy metadata is archived before manual pending requests are retired. Editors no longer configure individual local reminder times; global permission/enable/status and Google reminder summaries replace them. True Google task time remains visibly unavailable until a transport passes independent read/write verification.

## Decision 2026-10-15: authenticated GitHub updates and setup preferences

Use pinned Sparkle 2.10.0 with a public EdDSA key in Info.plist and a private key in the maintainer's macOS Keychain (account g-calendar). The app's stable SUFeedURL points to appcast.xml in the latest ordinary GitHub Release; each signed update ZIP references an immutable version tag. Verify the signed feed and archive before extraction. The app remains ad-hoc signed without Hardened Runtime/Library Validation; EdDSA does not imply Apple notarization.

After Google authorization, present a short second setup step with independent automatic-update and launch-at-login options. Completion is persisted, Google reads start after completion, and unresolved mutation recovery takes precedence. Initialize Sparkle without starting it; only a normal completed setup may start the updater. Demo and diagnostic sessions never instantiate it. Settings retain both options and expose the app version and a manual update check. Defer an installation relaunch while a Google mutation or durable verification is unresolved.

Release tooling distinguishes local, unsigned-preview and future Developer ID paths. The local prepare-update helper creates versioned DMG/ZIP, signed appcast, manifest and checksums, verifies them and performs no GitHub mutation. A maintainer must explicitly publish all assets under the matching stable tag; pushing source or tagging alone is insufficient. SemVer/build changes and user-facing changes are maintained with set-version.sh and CHANGELOG.md. README.md is English with a leading link to README.ru.md; keep both synchronized.

## Full Rust rewrite follow-up (2026-12-09)

### Context and goals

The current product is a 58-file Swift macOS app with a 16-file automated test suite and many tested Google, calendar, task, cache, reminder, settings, and distribution behaviors. The migration is a behavior-preserving replacement, not a feature reset. macOS remains the only supported target for this work. The original implementation and its fixture cases are the reference until Rust reaches the same acceptance gates.

### Decisions

1. **All-Rust application UI: egui/eframe.** Use a Rust widget toolkit rather than Tauri because the owner requires the application and tests in Rust. `eframe` supplies the native event loop and window while `egui` supplies the rendered controls. Its documented `accesskit` feature is enabled by default; still verify the actual accessibility tree and VoiceOver behavior on macOS. Build the approved Pixel Paper appearance from the existing tokens and keep `docs/ui.md` as the visual and interaction contract. Custom-rendered controls will not inherit SwiftUI's appearance, keyboard behavior, or semantics automatically.
2. **Native macOS behavior behind a small Rust boundary.** Use Rust bindings to AppKit, Keychain, UserNotifications, ServiceManagement, and the existing Sparkle integration only where the product needs macOS services. Keep unsafe FFI out of domain and presentation rules, isolate it in the platform adapter, and document each unsafe block's safety conditions. Do not add a Swift shim to the shipped application.
3. **Rust domain and UI are testable without the network or macOS permissions.** Put models, date-only rules, projections, pagination, cache transactions, mutation verification, and state transitions behind typed interfaces. Automated tests use synthetic JSON and fake transports/schedulers; live Google write acceptance remains separately authorized and scoped by the existing contract.
4. **Migrate in gated vertical slices.** Port behavior and its fixture tests together. Keep the Swift source as a comparison reference until its corresponding Rust checks pass. Build the prototype before broad UI migration and prove window startup, app identity, keyboard access, accessibility nodes, and the current visual direction. If egui cannot meet the documented macOS accessibility and interaction gates, evaluate direct AppKit bindings from Rust before porting the remaining screens.
5. **Keep release tooling in shell.** Preserve the current release and packaging workflow and its safety checks. Adapt the build/test scripts only as necessary to compile Rust and assemble the same `.app`, icon, resources, update framework, and artifact paths. The scripts remain shell, not application code.
6. **Measure before claiming optimization.** Record the current Swift fixture/performance baseline and repeat the same workload on Rust optimized builds. Report UI latency, scroll work, process memory, and launch separately from Google/network time. No speed or memory improvement is presumed by the language choice.

### Agent workflow

Use separate, bounded agent tasks for source inventories, reference-repository research, and independently owned Rust modules. Each implementation task receives explicit file ownership and parity tests; integration, security-sensitive boundaries, the shared fixture contract, and final acceptance remain coordinated centrally. The supplied Arke, Mimvox, and Serein repositories are architecture references, not verified language-rewrite or agent-development case studies; do not copy code or claim they prove migration safety.

### Risks and gates

- **Custom UI differs from native SwiftUI.** Compare synthetic screens against the approved design at supported sizes/themes; inspect keyboard focus and the AccessKit tree. VoiceOver and visual acceptance remain explicit gates.
- **macOS framework bindings add unsafe and version-sensitive code.** Keep them behind a small adapter and test the pure Rust caller with fakes; build and run each system integration on macOS.
- **Feature loss during broad translation.** Maintain per-capability parity tasks and translate the existing synthetic scenarios before retiring Swift sources/tests.
- **Performance may not improve.** Use the same datasets, machine conditions, optimized build, and metrics for both implementations; report neutral or negative results accurately.
- **Packaging may need adaptation.** Keep packaging scripts and established bundle identity/resources, but update their build input from Swift compilation to the Rust binary and retain existing integrity and signing claims.

### Migration and rollback

Keep the current Swift app buildable while the Rust prototype and domain slices are incomplete. Switch the default local bundle to Rust only after the parity suite for a vertical slice passes. At final cutover, the app executable and test suite are Rust-only; remove Swift product/test sources from the active build. Rollback during migration is returning to the existing Swift target and scripts without deleting user data or changing Google credentials. Preserve all explicit-write and synthetic-demo restrictions throughout.
