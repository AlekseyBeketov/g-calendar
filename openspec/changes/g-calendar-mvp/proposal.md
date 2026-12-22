## Why

Пользователь хочет native macOS-пространство для Google Calendar и Google Tasks, а не browser wrapper: быстро просматривать неделю, списки задач и синхронизацию в одном доступном интерфейсе. Сейчас подтверждена локальная авторизация `gws`, но отсутствует приложение; Google Tasks API не хранит время due, а SwiftPM в активной CLT среде имеет воспроизводимый manifest-link blocker, который надо честно исследовать.

## What Changes

- Создать SwiftUI/AppKit macOS application bundle с week/day calendar и task-oriented list, selectors, Today/Overdue/Search, Light/Dark/System.
- Подключить Google Calendar/Tasks через текущий `gws` executable как allowlisted subprocess, первоначально только read-only; читать календарные события, task lists и tasks с корректной pagination/error handling и last-known-good local cache.
- Реализовать безопасные event/task CRUD и completion flows с явным пользовательским действием в UI; automated tests используют fake process fixtures. Owner отдельно разрешил узкую synthetic live acceptance lifecycle через actual app UI/adapter только для объектов этого run, с exact GET до каждой мутации и после неё; production/personal objects не изменять. Read-only calendars остаются неизменяемыми.
- Добавить локальные reminders и native UserNotifications UX для Tasks и opt-in точного local time для одного timed non-recurring Calendar event; ни скрытых Google event copies, ни зеркалирования `event.reminders`.
- Добавить unit/integration fixtures, build/bundle/run scripts, privacy-safe real read-only smoke и `docs/verification.md`; зафиксировать точные limitations, включая SwiftPM environment blocker.
- Завершить owner-approved incremental product-quality follow-up: единые adaptive semantic tokens, строгую семантику task filters, list-first presentation с явными columns, collapsible undated region и actionable UI states.

## Capabilities

### New Capabilities
- `macos-app-lifecycle`: Native bundle identity, application lifecycle, build/package/run surface and permission-gated macOS notifications.
- `calendar-workspace`: Week/day views, calendar selectors/read-only affordances, event details and safe event-edit UI.
- `google-workspace-adapter`: Process-isolated gws execution, read/write allowlists, typed error handling, pagination and cache safety.
- `task-management`: Task-list selectors, list/column workflows, date-only Google due, task CRUD/completion and app-local extensions.
- `local-reminders`: Transparent local-only schedule metadata and UserNotifications planning/cancellation/reconciliation.

### Modified Capabilities

None.

## Impact

- New Swift sources, tests, scripts, resources and app bundle in `dist/`; repository-owned docs and repo-local OpenSpec change.
- Current local `gws` configuration is reused by subprocess; no token access/export, OAuth changes, hosted backend, paid key, public release, or Apple signing. Production/personal Google objects are never mutated. The owner has separately authorized a tightly-scoped live acceptance lifecycle using only this run's synthetic event/task objects through the actual app UI/adapter, with exact GET verification before and after every operation and IDs kept in a private ledger.
- CLI compatibility and currently broken SwiftPM manifest linking are explicit risks. If SPM cannot be repaired without changing/installing system tools, use a reproducible direct-`swiftc` path only if tests and bundle can be built and truthfully reported; never claim failing SwiftPM passed.


## Follow-up scope: 2026-10-10

Add configurable workspace shortcuts, inline local reminder time, persistent notification preference/current icon, login-at-system-start option, writable-first calendar ordering/default, intuitive disclosure, pointer hit regions, all-board task scope and board columns, and verified native task moves. Requirements and completion evidence are recorded in the capability specs and tasks.md; execution plans are local artifacts.

## Full Rust rewrite: 2026-12-09

The owner requested an end-to-end migration of the macOS application and its automated tests to Rust while preserving the product behavior and design. Use the existing capability specs, `docs/requirements.md`, `docs/ACCEPTANCE_CONTRACT.md`, and `docs/ui.md` as the parity contract. Choose `egui/eframe` for an all-Rust desktop UI, with narrowly scoped Rust bindings to macOS APIs where required. Keep build, release, and packaging scripts as shell scripts; they may be adjusted to compile and bundle the Rust application, but are not part of the language rewrite.

The Swift implementation remains a temporary behavioral reference until each Rust slice passes its fixture parity gate. The final application and automated tests must be Rust; the Rust app bundle must not depend on a Swift runtime. Do not remove or bypass product capabilities to make the migration appear complete.
