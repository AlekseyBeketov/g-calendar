[English](README.md)

# g-calendar

Нативный календарь и задачи Google для macOS. Начиная с версии 1 приложение работает на Rust. Есть календарь, список и колонки задач, системные напоминания и просмотр локального кэша. Нужен Mac с Apple Silicon и macOS 13 или новее.

## Установка и обновление

- Если приложение уже стоит, откройте **Настройки → Проверить обновления**. Sparkle проверяет подписи ленты и архива. Имя и идентификатор приложения не изменились.
- Для первой установки скачайте arm64 DMG из [GitHub Releases](https://github.com/AlekseyBeketov/g-calendar/releases/latest) и перенесите `g-calendar.app` в «Программы». Пакет подписан ad-hoc, без нотарификации Apple. При первом запуске macOS может потребовать отдельного подтверждения. Не отключайте Gatekeeper.
- Для напоминаний разрешите уведомления приложения **Календарь** в системном запросе либо в **Системных настройках → Уведомления**.

Исходники и установщики предыдущей версии доступны в [v0.2.1](https://github.com/AlekseyBeketov/g-calendar/releases/tag/v0.2.1).

## Сборка

Установите [Rust](https://rustup.rs/) и Apple Command Line Tools. Затем:

```sh
./scripts/test.sh
./scripts/build-app.sh
./scripts/test-rust-e2e.sh --verify-bundle
open dist/g-calendar.app
```

Приёмочные тесты работают на синтетических данных и не записывают ничего в аккаунт Google. [Упаковка и выпуск](docs/RELEASING.md).
