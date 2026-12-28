# Changelog

User-facing changes are recorded here. Git tags use `vMAJOR.MINOR.PATCH`; each distributed build also has a strictly increasing build number.

## 1.1.0 — 2026-12-28

- Resize timed calendar events by dragging either edge, keeping the opposite edge fixed.
- Preserve manual task order within equal dates and correct task sorting and reordering in date-based views.
- Repair Google OAuth setup with explicit import of the same desktop client configuration and secure local macOS Keychain storage.
- Provide privacy-safe OAuth and Keychain failure diagnostics without logging credentials.

## 1.0.1 — 2026-12-22

- Restore the calendar’s own icon in the macOS Dock.

## 1.0.0 — 2026-12-22

- Replace the SwiftUI application with the new Rust desktop application.
- Use Google Calendar and Tasks in a redesigned calendar, list and columns workspace.
- Move calendar events directly on the grid in 15-minute steps; verify the change with Google.
- Preserve the existing Google sign-in and the application identity used for updates and notifications.
- Keep the 0.2.1 source and artifacts available for rollback.

## 0.2.1 — 2026-11-25

- Improve scrolling through large task lists and board columns.
- Load large date-only task lists in the calendar incrementally.
- Reduce repeated task preparation and speed up parsing Google timestamps.

## 0.2.0 — Unreleased

- Connect Google directly from a dedicated sign-in screen; Google Workspace CLI is optional.
- Choose automatic updates and launch at login in a short second setup step.
- Receive authenticated updates from GitHub Releases through Sparkle, with a manual update check in Settings.
- Use the redesigned calendar and task headers with prominent creation actions.
- Check the app's bundled icon during release preparation.
- Show the title and localized reminder date/time in retained local and diagnostic notifications.
- Read setup instructions in English or Russian.
- Install from a DMG with the approved blue-wave background, transfer arrow and native Finder icons.

No public binary release has been published by these changes. Source history before this version is available in Git.
