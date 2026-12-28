#[cfg(target_vendor = "apple")]
mod notification_probe;

use g_calendar::visual_demo::{VisualDemoOptions, VisualSurface};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LaunchMode {
    Working { startup_check: bool },
    Demo,
    VisualDemo(VisualDemoOptions),
    DemoNativeLifecycle,
    AccountPreview,
}

fn launch_mode(arguments: impl IntoIterator<Item = std::ffi::OsString>) -> LaunchMode {
    let mut account_preview = false;
    let mut startup_check = false;
    let mut demo_native_lifecycle = false;
    let mut demo = false;
    let mut visual_demo = false;
    let mut visual = VisualDemoOptions::default();
    for argument in arguments {
        demo |= argument == "--demo";
        visual_demo |= matches!(
            argument.to_str(),
            Some("--visual-demo" | "--visual-narrow" | "--visual-dark")
        );
        visual.narrow |= argument == "--visual-narrow";
        visual.dark |= argument == "--visual-dark";
        if let Some(screen) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--visual-screen="))
        {
            visual_demo = true;
            if let Some(surface) = VisualSurface::from_arg(screen) {
                visual.surface = surface;
            }
        }
        account_preview |= argument == "--account-preview";
        startup_check |= argument == "--check-startup";
        demo_native_lifecycle |= argument == "--demo-native-lifecycle";
    }
    if visual_demo {
        LaunchMode::VisualDemo(visual)
    } else if demo {
        LaunchMode::Demo
    } else if demo_native_lifecycle {
        LaunchMode::DemoNativeLifecycle
    } else if account_preview {
        LaunchMode::AccountPreview
    } else {
        LaunchMode::Working { startup_check }
    }
}

/// Parse an explicit import path without reading it in synthetic launch modes.
fn oauth_config_path(arguments: &[std::ffi::OsString]) -> Result<Option<std::path::PathBuf>, ()> {
    let mut path = None;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let value = if argument == "--oauth-config" {
            let next = arguments.next().ok_or(())?;
            if next.is_empty() || next.to_string_lossy().starts_with("--") {
                return Err(());
            }
            Some(std::path::PathBuf::from(next))
        } else {
            argument
                .to_str()
                .and_then(|arg| arg.strip_prefix("--oauth-config="))
                .map(std::path::PathBuf::from)
        };
        if let Some(value) = value {
            if path.is_some() || !value.is_absolute() {
                return Err(());
            }
            path = Some(value);
        }
    }
    Ok(path)
}

#[cfg(target_vendor = "apple")]
struct DesktopShell {
    app: g_calendar::CalendarApp,
    menu: Option<g_calendar::macos_workspace_menu::NativeWorkspaceMenu>,
    keep_window_in_dock: bool,
    visual_capture: Option<g_calendar::visual_demo::VisualCapture>,
}

#[cfg(target_vendor = "apple")]
impl eframe::App for DesktopShell {
    fn persist_egui_memory(&self) -> bool {
        self.app.persist_egui_memory()
    }

    fn logic(&mut self, context: &eframe::egui::Context, frame: &mut eframe::Frame) {
        use eframe::egui::ViewportCommand;
        use objc2_app_kit::NSApplication;
        use objc2_foundation::MainThreadMarker;

        self.app.logic(context, frame);
        if self.keep_window_in_dock
            && context.input(|input| input.viewport().close_requested())
            && let Some(main_thread) = MainThreadMarker::new()
        {
            // Keep the existing root window and let macOS restore it using
            // the normal unhide action when the user selects its Dock icon.
            // AppKit Quit still uses Winit's applicationWillTerminate.
            context.send_viewport_cmd(ViewportCommand::CancelClose);
            let app = NSApplication::sharedApplication(main_thread);
            app.hide(None);
        }
    }

    fn ui(&mut self, root_ui: &mut eframe::egui::Ui, frame: &mut eframe::Frame) {
        use g_calendar::shortcut_preferences::WorkspaceShortcutAction;

        if let Some(menu) = &self.menu {
            for action in menu.pending_actions() {
                self.app.dispatch_native_workspace_action(action);
            }
        }
        self.app.ui(root_ui, frame);
        if let Some(capture) = &mut self.visual_capture {
            capture.after_ui(root_ui.ctx());
        }
        if let Some(menu) = &self.menu {
            for action in WorkspaceShortcutAction::ALL {
                menu.set_enabled(action, self.app.native_workspace_action_enabled(action));
            }
        }
    }
}

#[cfg(target_vendor = "apple")]
fn calendar_viewport(
    title: &str,
    capture_options: Option<VisualDemoOptions>,
) -> eframe::egui::ViewportBuilder {
    use eframe::egui;
    egui::ViewportBuilder::default()
        .with_title(title)
        // eframe otherwise replaces the macOS bundle icon at runtime. An
        // explicit empty IconData preserves the signed .icns, including Retina sizes.
        .with_icon(egui::IconData::default())
        .with_title_shown(false)
        // Hide the native material, not the traffic lights. Otherwise
        // AppKit draws an opaque titlebar over the full-size Rust toolbar.
        .with_titlebar_shown(false)
        .with_titlebar_buttons_shown(true)
        .with_fullsize_content_view(true)
        .with_app_id("com.alexbeketov.gcalendar")
        .with_inner_size(capture_options.map_or([1340.0, 790.0], VisualDemoOptions::size))
        .with_min_inner_size([820.0, 560.0])
}

#[cfg(target_vendor = "apple")]
fn main() -> eframe::Result {
    use g_calendar::CalendarApp;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args
        .iter()
        .any(|arg| arg.to_string_lossy().starts_with("--keychain-self-test"))
    {
        #[cfg(debug_assertions)]
        if let [argument] = args.as_slice()
            && let Some(path) = argument
                .to_str()
                .and_then(|value| value.strip_prefix("--keychain-self-test="))
            && std::path::Path::new(path).is_absolute()
        {
            if g_calendar::google_credentials::run_keychain_self_test(std::path::Path::new(path))
                .is_ok()
            {
                return Ok(());
            }
            eprintln!("g-calendar synthetic Keychain probe failed");
            std::process::exit(1);
        }
        eprintln!(
            "g-calendar synthetic Keychain probe requires a debug build and one absolute output path"
        );
        std::process::exit(2);
    }
    match notification_probe::parse_args(&args) {
        Ok(None) => {}
        Ok(Some(stage)) => {
            if let Err(message) = notification_probe::run(stage) {
                eprintln!("NOTIFICATION_PROBE_ERROR {message}");
                std::process::exit(1);
            }
            return Ok(());
        }
        Err(message) => {
            eprintln!("NOTIFICATION_PROBE_ERROR {message}");
            std::process::exit(2);
        }
    }
    if args.iter().any(|arg| arg == "--check-updater") {
        if g_calendar::macos_updates::NativeUpdater::install().is_none() {
            eprintln!("UPDATER_STATUS unavailable");
            std::process::exit(1);
        }
        println!("UPDATER_STATUS available (not started)");
        return Ok(());
    }
    let mode = launch_mode(args.clone());
    let imported_oauth_configuration = match oauth_config_path(&args) {
        Ok(None) => None,
        Ok(Some(path))
            if mode
                == (LaunchMode::Working {
                    startup_check: false,
                }) =>
        {
            match g_calendar::google_oauth::GoogleOAuthClientConfiguration::imported_from_file(
                &path,
            ) {
                Ok(configuration) => Some(configuration),
                Err(_) => {
                    eprintln!("g-calendar: invalid OAuth configuration");
                    std::process::exit(2);
                }
            }
        }
        _ => {
            eprintln!(
                "g-calendar: OAuth configuration import requires a single absolute path and normal launch mode"
            );
            std::process::exit(2);
        }
    };
    let native_lifecycle = mode == LaunchMode::DemoNativeLifecycle;
    let capture_options = match mode {
        LaunchMode::VisualDemo(options) => Some(options),
        _ => None,
    };
    let title = if native_lifecycle {
        "Календарь · Проверка Dock"
    } else {
        "Календарь"
    };

    let options = eframe::NativeOptions {
        viewport: calendar_viewport(title, capture_options),
        persist_window: false,
        ..Default::default()
    };

    eframe::run_native(
        "g-calendar",
        options,
        Box::new(move |creation_context| {
            let app = match mode {
                LaunchMode::Working { startup_check } => CalendarApp::new_with_oauth_configuration(
                    creation_context,
                    startup_check,
                    imported_oauth_configuration,
                ),
                LaunchMode::Demo | LaunchMode::DemoNativeLifecycle => {
                    CalendarApp::new_demo(creation_context)
                }
                LaunchMode::AccountPreview => CalendarApp::new_account_preview(creation_context),
                LaunchMode::VisualDemo(options) => {
                    let mut app = CalendarApp::new_demo(creation_context);
                    app.select_visual_demo(options);
                    app
                }
            };
            let visual_capture = capture_options
                .map(g_calendar::visual_demo::VisualCapture::new)
                .transpose()?;
            let menu = if matches!(
                mode,
                LaunchMode::Working {
                    startup_check: false
                }
            ) {
                g_calendar::macos_workspace_menu::NativeWorkspaceMenu::install(
                    &creation_context.egui_ctx,
                )
            } else {
                None
            };
            if menu.is_some() || native_lifecycle || visual_capture.is_some() {
                return Ok(Box::new(DesktopShell {
                    app,
                    menu,
                    keep_window_in_dock: native_lifecycle
                        || mode
                            == (LaunchMode::Working {
                                startup_check: false,
                            }),
                    visual_capture,
                }));
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::{LaunchMode, launch_mode};
    use std::ffi::OsString;

    #[test]
    fn explicit_oauth_config_path_requires_one_absolute_file() {
        let parse = |arguments: &[&str]| {
            super::oauth_config_path(&arguments.iter().map(OsString::from).collect::<Vec<_>>())
        };
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(
            parse(&["--oauth-config=/tmp/example.json"]),
            Ok(Some("/tmp/example.json".into()))
        );
        assert_eq!(
            parse(&["--oauth-config", "/tmp/example.json"]),
            Ok(Some("/tmp/example.json".into()))
        );
        assert!(parse(&["--oauth-config"]).is_err());
        assert!(parse(&["--oauth-config=relative.json"]).is_err());
        assert!(parse(&["--oauth-config", "--demo"]).is_err());
        assert!(parse(&["--oauth-config=/tmp/a", "--oauth-config=/tmp/b"]).is_err());
    }

    #[test]
    fn capture_is_always_synthetic_even_with_account_flags() {
        let mode = launch_mode(
            [
                "--visual-demo",
                "--visual-screen=columns",
                "--visual-dark",
                "--visual-narrow",
                "--check-startup",
                "--account-preview",
            ]
            .into_iter()
            .map(OsString::from),
        );
        assert_eq!(
            mode,
            LaunchMode::VisualDemo(super::VisualDemoOptions {
                surface: super::VisualSurface::Columns,
                narrow: true,
                dark: true,
            })
        );
        assert_eq!(
            launch_mode(["--visual-screen=event-editor", "--account-preview"].map(OsString::from)),
            LaunchMode::VisualDemo(super::VisualDemoOptions {
                surface: super::VisualSurface::EventEditor,
                narrow: false,
                dark: false,
            })
        );
        assert_eq!(
            launch_mode(
                ["--visual-demo", "--visual-screen=bogus"]
                    .into_iter()
                    .map(OsString::from)
            ),
            LaunchMode::VisualDemo(super::VisualDemoOptions::default())
        );
    }

    #[test]
    fn normal_app_is_default_while_demo_and_read_only_require_explicit_flags() {
        let parse = |arguments: &[&str]| launch_mode(arguments.iter().map(OsString::from));
        assert_eq!(
            parse(&[]),
            LaunchMode::Working {
                startup_check: false
            }
        );
        assert_eq!(
            parse(&["--check-startup"]),
            LaunchMode::Working {
                startup_check: true
            }
        );
        assert_eq!(parse(&["--account-preview"]), LaunchMode::AccountPreview);
        assert_eq!(parse(&["--account-preview", "--demo"]), LaunchMode::Demo);
        assert_eq!(parse(&["--demo", "--account-preview"]), LaunchMode::Demo);
        assert_eq!(
            parse(&["--demo-native-lifecycle"]),
            LaunchMode::DemoNativeLifecycle
        );
        assert_eq!(
            parse(&[
                "--account-preview",
                "--demo-native-lifecycle",
                "--check-startup"
            ]),
            LaunchMode::DemoNativeLifecycle,
        );
        assert_eq!(
            parse(&["--demo-native-lifecycle", "--demo"]),
            LaunchMode::Demo
        );
    }
}

#[cfg(not(target_vendor = "apple"))]
fn main() {
    eprintln!("g-calendar currently supports macOS only");
}

#[cfg(all(test, target_vendor = "apple"))]
#[test]
fn dock_uses_the_macos_bundle_icon_instead_of_eframe_default() {
    // A missing icon option is not equivalent to explicit empty: eframe
    // interprets None as a request to install its own default artwork.
    let viewport = calendar_viewport("Календарь", None);
    assert_eq!(
        viewport.icon.as_deref(),
        Some(&eframe::egui::IconData::default())
    );
}
