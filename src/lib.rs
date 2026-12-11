//! hydroterm — a GPU terminal emulator on WaterUI's hydrolysis backend.
//!
//! Feature surface (Ghostty-aligned): alacritty_terminal VT emulation,
//! true-color/256 palette, bold/italic/dim/underline variants/strikeout/
//! inverse, ligatures + emoji/CJK fallback, scrollback + scrollbar, mouse
//! selection (click/drag/word/line/block), copy/paste with bracketed paste,
//! mouse reporting (X10/SGR/UTF-8 + wheel/drag), cursor styles + blink,
//! IME preedit, OSC title, tabs, font-size chords, alternate scroll,
//! OSC8 hyperlinks, bell, kitty keyboard protocol, in-surface search,
//! `key = value` config with hot reload, named themes, OSC 133 prompt
//! marks + jump, OSC 7 cwd inheritance, bash/zsh/fish shell integration.

// `#[allow]` targets water-rs/lints (dylint) lint names — unknown to stable
// rustc, which would warn on the attribute itself.
#![allow(unknown_lints)]

mod app;
mod boxdraw;
mod config;
mod fonts;
mod keys;
mod kitty;
mod mouse;
mod osctap;
mod palette;
mod scene;
mod shader;
mod surface;
mod terminal;
mod theme;

use crate::app::AppState;
use waterui::Plugin;
use waterui::app::AppPhase::Active;
use waterui::app::{App, AppMenuBar, LastWindowPolicy, Quit, Windows};
use waterui::log;
use waterui::prelude::*;
use waterui::theme::Theme;
use waterui::window::WindowState::{Fullscreen, Maximized};

#[derive(Debug, Default, PartialEq, Eq)]
struct CliArgs {
    config_path: Option<std::path::PathBuf>,
    command: Option<Vec<String>>,
    action: Option<String>,
}

fn parse_cli(mut args: impl Iterator<Item = String>) -> CliArgs {
    let mut parsed = CliArgs::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => parsed.config_path = args.next().map(std::path::PathBuf::from),
            "-e" | "--" => {
                let cmd: Vec<String> = args.by_ref().collect();
                if !cmd.is_empty() {
                    parsed.command = Some(cmd);
                }
                break;
            }
            _ if arg.starts_with('+') && parsed.action.is_none() => {
                parsed.action = Some(arg[1..].to_owned());
            }
            _ => {}
        }
    }
    parsed
}

/// `hydroterm [--config PATH] [-e|-- COMMAND...] [+ACTION]`
fn cli() -> (Option<std::path::PathBuf>, Option<Vec<String>>) {
    let parsed = parse_cli(std::env::args().skip(1));
    if let Some(action) = parsed.action {
        cli_action(&action, parsed.config_path.as_deref());
    }
    (parsed.config_path, parsed.command)
}

/// Ghostty-style `+action` one-shots — print and exit.
fn cli_action(name: &str, config_path: Option<&std::path::Path>) -> ! {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let code = match name {
        "list-themes" => {
            for t in crate::theme::THEMES {
                let _ = writeln!(out, "{t}");
            }
            0
        }
        "list-actions" => {
            for a in crate::config::ACTION_NAMES {
                let _ = writeln!(out, "{a}");
            }
            0
        }
        "show-config" => {
            let path = config_path
                .map(std::path::PathBuf::from)
                .unwrap_or_else(crate::config::default_path);
            let (cfg, errs) = crate::config::AppConfig::load(&path);
            let _ = writeln!(out, "# {}\n{cfg:#?}", path.display());
            for e in errs {
                log::error!("hydroterm config: {e}");
            }
            0
        }
        _ => {
            log::error!(
                "hydroterm: unknown action '+{name}' — have: +list-themes, +list-actions, +show-config"
            );
            1
        }
    };
    let _ = out.flush();
    std::process::exit(code);
}

/// The `App` every hydrolysis entry point builds: primary window, single-instance
/// quick-terminal window, and dynamic `WindowChannel` for additional windows.
pub fn app(env: Environment) -> App<impl Windows, impl AppMenuBar> {
    let mut env = env;
    let (config_path, command) = cli();
    let (instance, window_channel) = app::Instance::new_with_channel();
    // Observe the ambient desktop/OS color scheme BEFORE installing our own
    // `Theme::color_scheme` override on `env`.
    instance.bind_ambient_color_scheme(&env);
    instance.install_quit_handle(env.get::<Quit>().cloned());
    let state = AppState::new(config_path, command, instance.clone());
    Plugin::install(
        Theme::new().color_scheme(state.window_scheme.clone()),
        &mut env,
    );
    let window = AppState::build_terminal_window(&state);
    let quick_window = state.quick_window();
    if state.config(|c| c.window_fullscreen) {
        state.window_state.set(Fullscreen);
    }
    if state.config(|c| c.maximize && c.initial_window) {
        state.window_state.set(Maximized);
    }
    let policy = if !state.config(|c| c.initial_window)
        || !state.config(|c| c.quit_after_last_window_closed)
        || state.config(|c| c.quit_after_last_window_closed_delay.is_some())
    {
        LastWindowPolicy::StayResident
    } else {
        LastWindowPolicy::Quit
    };
    let quit_instance = instance.clone();
    let term_instance = instance;
    let phase_state = state.clone();
    let app = App::new(env)
        .window(window)
        .window(quick_window)
        .window(window_channel)
        .on_last_window_closed(policy)
        .state(&state)
        .on_phase_change(move |phase: AppPhase| {
            let st = phase_state.clone();
            async move {
                if phase == Active {
                    st.start_quick_listener();
                }
            }
        })
        .on_quit_request(move || {
            let inst = quit_instance.clone();
            async move { inst.confirm_quit_request().await }
        })
        .on_terminate(move || async move {
            term_instance.shutdown_all_sessions();
        });
    #[cfg(target_os = "macos")]
    let app = app.menu_bar(menus());
    app
}

/// The macOS menu bar — `App::menu_bar` resolves once; hydrolysis always
/// installs the standard App, Edit, and Window menus and appends the menus
/// declared here. Each shortcut comes from `keys::default_action_shortcut` so
/// menu equivalents stay in sync with `src/keys.rs`, and binding both `⌘W`
/// (`Close Pane`) and `⇧⌘W` (`Close Window`) avoids conflicting with the
/// standard `Window -> Close` chord. Dispatch mirrors the keybinds: the
/// frontmost window (the pane last focused) takes window-scoped commands, the
/// root state takes app-level ones — `menu_dispatch` makes New Window /
/// Toggle Quick Terminal / Quit work with zero windows.
#[cfg(target_os = "macos")]
fn menus() -> impl MenuBarView {
    use crate::keys::{TermAction, default_action_shortcut};
    let item = |label: &'static str, action: TermAction| -> MenuItem {
        let mut command = label.command().action({
            let action = action.clone();
            move |root: app::AppState| {
                root.menu_dispatch(action.clone());
            }
        });
        if let Some(shortcut) = default_action_shortcut(&action) {
            command = command.shortcut(shortcut);
        }
        command.into()
    };
    (
        Menu::new(
            "File",
            [
                item("New Window", TermAction::NewWindow),
                item("New Tab", TermAction::NewTab),
                MenuItem::Divider,
                item("Split Right", TermAction::SplitRight),
                item("Split Down", TermAction::SplitDown),
                MenuItem::Divider,
                item("Close Pane", TermAction::CloseSurface),
                item("Close Tab", TermAction::CloseTab),
                item("Close Window", TermAction::CloseWindow),
                MenuItem::Divider,
                item("Settings…", TermAction::Settings),
                item("Open Configuration", TermAction::OpenConfig),
                item("Reload Configuration", TermAction::ReloadConfig),
            ],
        ),
        Menu::new(
            "View",
            [
                item("Find…", TermAction::StartSearch),
                item("Clear Scrollback", TermAction::ClearScreen),
                MenuItem::Divider,
                item("Increase Font Size", TermAction::IncreaseFontSize(1)),
                item("Decrease Font Size", TermAction::DecreaseFontSize(1)),
                item("Reset Font Size", TermAction::FontReset),
                MenuItem::Divider,
                item("Command Palette…", TermAction::Palette),
                item("Toggle Quick Terminal", TermAction::ToggleQuickTerminal),
            ],
        ),
    )
}

/// Extract `--config PATH` from process arguments without executing one-shot
/// `+action` commands, so `material_style()` reads the same config as `app()`.
fn cli_config_path() -> Option<std::path::PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => return args.next().map(std::path::PathBuf::from),
            "-e" | "--" => break,
            _ => {}
        }
    }
    None
}

/// The M3 style for `run()`/`water run`: seeds Material 3 from the active
/// terminal theme so native overlays, text fields, toggles, and buttons
/// harmonize with the terminal palette instead of defaulting to lavender.
/// Reads `--config` when supplied so custom-config launches match immediately.
pub fn material_style() -> hydrolysis_m3::Material3 {
    let watcher = crate::config::ConfigWatcher::new(cli_config_path());
    let config = &watcher.config;
    let theme = config.resolve_theme();
    let seed = if matches!(config.window_theme, crate::config::WindowTheme::Ghostty) {
        theme.background
    } else {
        theme.accent
    };
    let argb = hydrolysis_m3::Argb(
        0xff << 24 | u32::from(seed.r) << 16 | u32::from(seed.g) << 8 | u32::from(seed.b),
    );
    let bg = theme.background;
    let dark = match config.window_theme {
        crate::config::WindowTheme::Light => false,
        crate::config::WindowTheme::Dark => true,
        crate::config::WindowTheme::Auto
        | crate::config::WindowTheme::Ghostty
        | crate::config::WindowTheme::System => {
            (0.2126 * f64::from(bg.r) + 0.7152 * f64::from(bg.g) + 0.0722 * f64::from(bg.b)) < 127.5
        }
    };
    hydrolysis_m3::Material3::with_seed_mode(
        argb,
        if dark {
            hydrolysis_m3::MaterialColorMode::Dark
        } else {
            hydrolysis_m3::MaterialColorMode::Light
        },
    )
}

/// The `hydroterm` binary's entry: identical to the generated backend's
/// `main` — `app(env)` carries the `window-theme` scheme in the
/// environment; `material_style()` picks the seed on both paths.
#[cfg(not(target_os = "android"))]
pub fn run() {
    hydrolysis::run(app, Environment::new(), material_style());
}

/// The Android entry: the APK host loads this library and registers the
/// app factory; hydrolysis drives it from `android_main`.
#[cfg(target_os = "android")]
pub fn run() {
    hydrolysis::android::register_app(|| {
        (
            app(Environment::new()),
            std::rc::Rc::new(material_style()) as std::rc::Rc<dyn hydrolysis::Style>,
        )
    });
}

#[cfg(all(test, target_os = "macos"))]
mod macos_menu_tests {
    use super::*;
    use crate::keys::action_chord;
    use keyboard_types::Modifiers;
    use waterui::component::menu::{ResolvedMenuItem, resolve_menu_bar_items};

    #[test]
    fn menus_omit_duplicate_edit_and_match_keybindings() {
        let env = Environment::new();
        let resolved = resolve_menu_bar_items::<_, AnyView>(&menus().into_menus(), &env).snapshot();
        let titles: Vec<String> = resolved
            .iter()
            .filter_map(|item| match item {
                ResolvedMenuItem::Menu(menu) => {
                    Some(menu.label().content().snapshot().to_plain().to_string())
                }
                _ => None,
            })
            .collect();
        assert_eq!(titles, vec!["File", "View"]);
        assert!(
            !titles.iter().any(|t| t == "Edit"),
            "Edit menu is already provided by Hydrolysis's standard macOS menu bar"
        );
        // Binding both Cmd+W (Close Pane) and Cmd+Shift+W (Close Window)
        // clears the chord on the standard Window -> Close item.
        assert_eq!(ResolvedMenuItem::close_window_chord(&resolved), None);

        for item in &resolved {
            let ResolvedMenuItem::Menu(menu) = item else {
                continue;
            };
            for child in menu.items().snapshot() {
                if let ResolvedMenuItem::Command(cmd) = child {
                    assert!(
                        cmd.allowed_in_macos_menu_bar(),
                        "menu command {} uses a reserved macOS chord",
                        cmd.label().content().snapshot().to_plain()
                    );
                    if let Some(shortcut) = cmd.shortcut() {
                        let raw = shortcut.modifiers();
                        let mut mods = Modifiers::empty();
                        if raw.control() {
                            mods |= Modifiers::CONTROL;
                        }
                        if raw.option() {
                            mods |= Modifiers::ALT;
                        }
                        if raw.shift() {
                            mods |= Modifiers::SHIFT;
                        }
                        if raw.command() {
                            mods |= Modifiers::META;
                        }
                        let key = shortcut.key().to_key();
                        let action = action_chord(&key, mods);
                        assert!(
                            !matches!(action, None | Some(crate::keys::TermAction::Ignore)),
                            "menu shortcut {shortcut} for {} is unbound in keys.rs",
                            cmd.label().content().snapshot().to_plain()
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parse_cli_action_is_order_independent() {
        let action_first = parse_cli(
            ["+show-config", "--config", "/tmp/custom.conf"]
                .into_iter()
                .map(str::to_owned),
        );
        let config_first = parse_cli(
            ["--config", "/tmp/custom.conf", "+show-config"]
                .into_iter()
                .map(str::to_owned),
        );
        let expected = CliArgs {
            config_path: Some(PathBuf::from("/tmp/custom.conf")),
            command: None,
            action: Some("show-config".to_owned()),
        };
        assert_eq!(action_first, expected);
        assert_eq!(config_first, expected);
    }

    #[test]
    fn parse_cli_command_passthrough_ignores_plus_args() {
        let parsed = parse_cli(
            ["--config", "/tmp/a.conf", "-e", "echo", "+show-config"]
                .into_iter()
                .map(str::to_owned),
        );
        assert_eq!(
            parsed,
            CliArgs {
                config_path: Some(PathBuf::from("/tmp/a.conf")),
                command: Some(vec!["echo".to_owned(), "+show-config".to_owned()]),
                action: None,
            }
        );

        let empty_cmd = parse_cli(["--"].into_iter().map(str::to_owned));
        assert_eq!(empty_cmd, CliArgs::default());
    }
}
