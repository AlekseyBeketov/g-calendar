[Русская версия](README.ru.md)

# g-calendar

A native macOS app for Google Calendar and Google Tasks. Version 1 replaces the Swift application with Rust. Calendar and task views, system reminders and offline viewing are included. Requires an Apple Silicon Mac with macOS 13 or later.

## Install or update

- Existing users: open **Settings → Check for updates**. Sparkle verifies the signed update feed and archive. The app keeps the same name and bundle ID.
- First install: download the arm64 DMG from [GitHub Releases](https://github.com/AlekseyBeketov/g-calendar/releases/latest) and drag `g-calendar.app` to Applications. The package is ad-hoc signed, not notarized. macOS may require explicit approval for first launch. Do not disable Gatekeeper.
- To show reminders, allow notifications for **Календарь** when macOS asks, or enable them in **System Settings → Notifications**.

The previous source and release are available at [v0.2.1](https://github.com/AlekseyBeketov/g-calendar/releases/tag/v0.2.1).

## Build and test

Install the [Rust toolchain](https://rustup.rs/) and Apple Command Line Tools. Then:

```sh
./scripts/test.sh
./scripts/build-app.sh
./scripts/test-rust-e2e.sh --verify-bundle
open dist/g-calendar.app
```

The acceptance suite uses synthetic Google data and never modifies a real account. For packaging, see [Releasing](docs/RELEASING.md).
