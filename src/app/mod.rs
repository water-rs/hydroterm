//! Application state: sessions, tabs, split-pane trees, focus tracking,
//! and the actions surfaces trigger (new/close/cycle, splits, clipboard).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::SeqProbe;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::tty::Shell;
use alacritty_terminal::vte::ansi::{CursorStyle, Rgb};
use waterui::Identifiable;
use waterui::Url;
use waterui::accessibility::{AccessibilityRole, AccessibilityState};
use waterui::app::{Quit, QuitReply};
use waterui::color::Color;
use waterui::component::ShortcutKey;
use waterui::dialog::{Dialog, DialogAction};
use waterui::drag_drop::{Files, Transferable};
use waterui::form::picker::picker;
use waterui::hotkey::{GlobalShortcut, Hotkey, HotkeyKey, HotkeyModifiers};
use waterui::key::{Key, KeyHandling, KeyPress, Modifiers, NamedKey};
use waterui::layout::frame::Frame;
use waterui::layout::{Point, Rect, Size};
use waterui::log;
use waterui::prelude::*;
use waterui::reactive::collection::{BindingList, SignalCollection};
use waterui::reactive::impl_constant;
use waterui::reactive::zip::zip;
use waterui::shape::{RoundedRectangle, ShapeExt};
use waterui::snackbar::{Snackbar, SnackbarManager};
use waterui::state;
use waterui::task::{sleep, spawn_local};
use waterui::theme::ColorScheme;
use waterui::theme::color::{Border, Foreground, Scrim, Surface};
use waterui::widget::condition::when;
use waterui::window::{
    Activation, CloseReply, Monitor, MonitorSelector, PresentMode, UserAttention, Window,
    WindowBackground, WindowChannel, WindowColorRange, WindowColorSpace, WindowContent, WindowIcon,
    WindowLevel, WindowManager, WindowState, WindowStyle,
};
use waterui::{Binding, Signal, binding};
use waterui_text::FontCollection;
use waterui_text::font::{Body, Font};

use crate::config::{AppConfig, ConfigWatcher, WindowColorspace};
use crate::keys::TermAction;
use crate::palette::Palette;
use crate::shader::{SessionShaderParams, wrap_with_custom_shaders};
use crate::surface::{TermSurface, dump_grid_ansi};
use crate::terminal::Terminal;

/// Fixed height of the tab strip at every window size.
const TAB_STRIP_HEIGHT: f32 = 34.0;

/// Palette-derived colors for window chrome (tab strip, search bar, titlebar
/// safe-area bleed) so chrome always harmonizes with the terminal theme and
/// translucency rather than showing default Material purple accents.
#[derive(Clone, Debug)]
pub struct ChromePalette {
    /// Subtle tonal bar fill behind the tab strip and search bar.
    pub bar_bg: Color,
    /// Active tab pill fill.
    pub tab_active_bg: Color,
    /// Inactive tab hover fill.
    pub tab_hover_bg: Color,
    /// Active tab label color.
    pub tab_fg: Color,
    /// Inactive tab label color.
    pub tab_muted_fg: Color,
    /// Accent dot / highlight color from the terminal theme.
    pub accent: Color,
    /// 1pt hairline divider separating chrome from the terminal grid.
    pub border: Color,
    /// Titlebar safe-area fill matching the terminal background at live opacity.
    pub titlebar_bg: Color,
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Color {
    let ch = |x: u8, y: u8| {
        (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color::srgb(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

impl ChromePalette {
    pub(super) fn from_palette(palette: &Palette, config: &AppConfig, opacity: f32) -> Self {
        let bg = palette.background;
        let fg = palette.foreground;
        let dark =
            (0.2126 * f64::from(bg.r) + 0.7152 * f64::from(bg.g) + 0.722 * f64::from(bg.b)) < 127.5;
        let bar_base = config.titlebar_background.map_or_else(
            || {
                if dark {
                    mix_rgb(bg, fg, 0.05)
                } else {
                    mix_rgb(bg, Rgb { r: 0, g: 0, b: 0 }, 0.04)
                }
            },
            |c| Color::srgb(c.r, c.g, c.b),
        );
        let tab_active_bg = if dark {
            mix_rgb(bg, fg, 0.11).with_opacity(opacity.max(0.85))
        } else {
            Color::srgb(255, 255, 255).with_opacity(opacity.max(0.92))
        };
        let tab_fg = config.titlebar_foreground.map_or_else(
            || Color::srgb(fg.r, fg.g, fg.b),
            |c| Color::srgb(c.r, c.g, c.b),
        );
        let tab_muted_fg = config.titlebar_foreground.map_or_else(
            || mix_rgb(bg, fg, 0.56),
            |c| Color::srgb(c.r, c.g, c.b).with_opacity(0.65),
        );
        let titlebar_base = config.titlebar_background.map_or_else(
            || Color::srgb(bg.r, bg.g, bg.b),
            |c| Color::srgb(c.r, c.g, c.b),
        );
        Self {
            bar_bg: bar_base.with_opacity(opacity),
            tab_active_bg,
            tab_hover_bg: Color::srgb(fg.r, fg.g, fg.b).with_opacity(0.07),
            tab_fg,
            tab_muted_fg,
            accent: Color::srgb(palette.accent.r, palette.accent.g, palette.accent.b),
            border: Color::srgb(fg.r, fg.g, fg.b).with_opacity(if dark { 0.12 } else { 0.14 }),
            titlebar_bg: titlebar_base.with_opacity(opacity),
        }
    }
}

mod hotkey;
mod palette_ui;
mod session;
mod split;
#[cfg(test)]
mod tests;
mod views;
mod window;

pub use palette_ui::palette_matches;
pub use session::{CloseScope, ClosedPane, ClosedTab, MenuCtx, PaneSession, Session, TitleTarget};
pub use split::{PaneTab, SplitDir, SplitNode, auto_split_dir};
pub use views::AppWindowRoot;
pub(crate) use window::tab_strip_height;

use hotkey::*;
use palette_ui::*;
use session::*;
use split::*;
use window::*;

/// Everything tabs and surfaces share, behind one `Rc` — every
/// `AppState` clone of a window points at the same `AppShared`, and the
/// `Instance` registry holds only a `Weak` to it, so a window's registry
/// entry dies with its last `AppState` clone and is pruned on the next
/// sweep.
pub struct AppShared {
    /// Session list — panes index into it.
    pub(super) sessions: Rc<RefCell<Vec<Rc<Session>>>>,
    /// Tabs in display order; `selected` holds the active tab's id.
    /// A reactive collection so `ForEach` keeps each tab's view alive
    /// across membership changes — no subtree rebuild, no focus loss.
    pub(super) tabs: BindingList<PaneTab>,
    /// session id → owning tab id.
    pub(super) session_tab: Arc<Mutex<HashMap<u64, u64>>>,
    /// Selected tab id.
    pub selected: Binding<u64>,
    /// Current tab count — kept in sync at push/remove so the strip can
    /// gate on `tab-bar-min-tabs` reactively (NamiList itself is not a
    /// signal).
    pub tab_count: Binding<usize>,
    /// Live `keybind = global:chord=action` X11 grabs — each entry's
    /// flag stops its grab thread (dropping the connection releases
    /// the key). Config reloads diff this against the new keybinds.
    pub global_grabs: Rc<RefCell<Vec<GlobalGrab>>>,
    /// The `quick-terminal-position`/`quick-terminal-size` pair the
    /// cached quick app was built with — a changed value drops it.
    pub(super) applied_quick_geo: Rc<RefCell<QuickGeo>>,
    /// Live-applied `tab-bar-min-tabs` config value.
    pub tab_bar_min: Binding<usize>,
    /// `toggle_tab_bar` manual override: `Some(true)` forces the strip
    /// visible, `Some(false)` hides it; `None` follows `tab-bar-min-tabs`.
    pub tab_bar_forced: Binding<Option<bool>>,
    /// Previously-selected tab id for `last_tab` (0 = none).
    pub last_tab_id: Rc<std::cell::Cell<u64>>,
    /// `(tab_id, session_id)` of the pane holding embedded key focus —
    /// the single source `.focused` modifiers consume. `None` while no
    /// pane is focused (e.g. focus on the search field). Written back by
    /// hydrolysis when pointer focus moves between surfaces.
    pub focus_owner: Binding<Option<(u64, u64)>>,
    /// Window title binding.
    pub window_title: Binding<Str>,
    /// `window-titlebar-background`/`-foreground` — Ghostty's GTK
    /// titlebar tint pair; our chrome is the tab strip, so these tint
    /// the band and its labels. `None` keeps the theme look.
    pub titlebar_bg: Binding<Option<Rgb>>,
    pub titlebar_fg: Binding<Option<Rgb>>,
    /// Palette-derived reactive colors for window chrome (tab strip, search bar,
    /// titlebar safe-area bleed).
    pub chrome: Binding<ChromePalette>,
    /// Window state binding — normal/minimized/fullscreen/closed.
    /// Owned by us so keybinds can toggle fullscreen.
    pub window_state: Binding<WindowState>,
    /// Stacking level — `toggle_window_float_on_top` flips it between
    /// `Normal` and `AlwaysOnTop`; the runner applies it through
    /// `set_window_level` (waterui `Window::level`, #1315 wave).
    pub window_level: Binding<WindowLevel>,
    pub window_style: Binding<WindowStyle>,
    pub window_background: Binding<WindowBackground>,
    pub background_opacity: Binding<f32>,
    pub(super) background_opaque: Cell<bool>,
    /// Pending user-attention request — `bell-features = attention`
    /// sets `Some(Informational)`; the runner maps it to the WM's
    /// demands-attention hint and clears it on focus (closes the WM
    /// half of water-rs/waterui#1268).
    pub attention: Binding<Option<UserAttention>>,
    /// Current cell size in points — the first surface to lay out
    /// writes it; `window-step-resize` feeds it to the WM's
    /// resize-increments hint so interactive resizes snap to cells
    /// (the other half of water-rs/waterui#1268).
    pub cell_size: Binding<Size>,
    /// The main window's `frame` binding (hydrolysis writes live geometry
    /// back on Moved/Resize) — captured in `main` so the save-state poller
    /// can persist it.
    pub window_frame: Rc<RefCell<Option<Binding<Rect>>>>,
    /// `window-theme` mapped to the WaterUI color scheme — `hydroterm::app`
    /// installs this binding as the environment's `Theme::color_scheme`, so
    /// a config reload switches the chrome scheme live (cli#188 contract).
    pub window_scheme: Binding<ColorScheme>,
    /// `window-title-font-family` — optional family override for the tab
    /// chips (Ghostty's titlebar font key; our chrome is the strip).
    pub title_font_family: Binding<Option<Str>>,
    /// `window-icon` — custom window icon (`None` = platform default).
    pub window_icon: Binding<Option<WindowIcon>>,
    /// Monotonic counter bumped on config reload so reactive views
    /// (`SignalCollection` command palette) refresh cleanly.
    pub config_gen: Binding<u64>,
    /// Active `(custom-shader, custom-shader-animation)` pair — written only
    /// when shader configuration actually changes so non-shader reloads keep
    /// the mounted `Canvas` untouched.
    pub shader_cfg: Binding<(
        Vec<std::path::PathBuf>,
        crate::config::CustomShaderAnimation,
    )>,
    /// Config file state (parsed values + mtime watch).
    pub cfg: Rc<RefCell<ConfigWatcher>>,
    /// The active palette — swapped wholesale on theme reload.
    pub palette: Rc<RefCell<Palette>>,
    /// Command palette open (Ctrl+Shift+P).
    pub palette_open: Binding<bool>,
    /// Live palette query — bound to the WaterUI `TextField`.
    pub palette_query: Binding<Str>,
    /// Focus target of the palette's `TextField` (#1265).
    pub palette_field_focus: Binding<Option<()>>,
    /// Index of the highlighted palette row (Up/Down navigation).
    pub palette_sel: Binding<Option<usize>>,
    /// List scroll controller — `scroll_to(sel)` keeps the highlighted
    /// row visible while navigating.
    pub palette_scroll: ScrollController<usize>,

    /// Settings page open (Ctrl+Shift+,).
    pub settings_open: Binding<bool>,
    /// Settings edits — snapshotted from the config each time the page
    /// opens; `Apply` writes them back to the file (hot reload applies).
    pub set_font: Binding<i32>,
    pub set_theme: Binding<usize>,
    pub set_blink: Binding<bool>,
    /// Quick-terminal window state — `GlobalShortcut` (F12) flips it
    /// `Closed` ↔ `Normal` on the single-instance quick window declared on `App`.
    pub quick_state: Binding<WindowState>,
    /// The drop-down window's `frame` binding while it exists.
    pub(super) quick_frame: Rc<RefCell<Option<Binding<Rect>>>>,
    /// The monitor the drop-down was placed on.
    pub(super) quick_monitor: Rc<RefCell<Option<Monitor>>>,
    /// Lazily-created session set for the quick window — kept alive across
    /// show/hide cycles so the drop-down keeps its shell + scrollback.
    pub(super) quick_app: Rc<RefCell<Option<Rc<AppState>>>>,
    /// The global hotkey registration happens once per process.
    pub(super) quick_listener_started: Rc<AtomicBool>,
    /// Retained F12 `GlobalShortcut` handle + registration task.
    pub(super) quick_shortcut: Rc<RefCell<Option<GlobalShortcut>>>,
    /// Pending global-hotkey registration tasks kept alive until settled.
    pub(super) hotkey_tasks: Rc<RefCell<Vec<Box<dyn std::any::Any>>>>,
    /// Hotkey registration failed (taken or unsupported) — surface it once.
    pub quick_unavailable: Rc<RefCell<bool>>,
    /// Ghostty `undo` — the most recently closed tabs, newest last.
    pub(super) closed_stack: Rc<RefCell<Vec<ClosedTab>>>,
    /// `redo` — the tab id `undo_close` last restored.
    pub(super) last_restored: Rc<RefCell<Option<u64>>>,
    /// True after the first `spawn_session` — `command` is consumed as
    /// initial-surface-only and never re-applied by a hot reload.
    pub(super) initial_spawn: Rc<std::cell::Cell<bool>>,
    /// True for the drop-down's own AppState.
    pub(super) is_quick: std::cell::Cell<bool>,
    /// Weak handles to live terminals so ambient color-scheme changes can
    /// request frames.
    pub(super) theme_wakes: Arc<Mutex<Vec<std::sync::Weak<Terminal>>>>,
    pub(super) next_id: Arc<AtomicU64>,
    /// The process's window registry — shared by every `AppState`.
    pub(super) instance: Rc<Instance>,
}

/// Cloneable handle to one window's state — clones share the
/// `Rc<AppShared>`. The handle is what `.state(&app)` injection and
/// the registry's sweep targets pass around.
#[derive(Clone)]
#[state]
pub struct AppState {
    pub(super) shared: Rc<AppShared>,
}

impl std::ops::Deref for AppState {
    type Target = AppShared;
    fn deref(&self) -> &AppShared {
        &self.shared
    }
}

// `.state(&app)` injection rows read the state back through a plain
// `AppState` extractor parameter.

/// Bindings the drop-down inherits from its host window: the shared
/// `quick_state` `conditional_window` reads, and the `quick_frame`
/// cell the close slide animates through.
pub(super) type QuickHost = (Binding<WindowState>, Rc<RefCell<Option<Binding<Rect>>>>);

/// One hydroterm process's shared window registry — created once where
/// the app starts (`AppState::new`) and cloned into every `AppState`
/// through `Rc`: the main window, spawned windows, torn-off windows and
/// the drop-down all share the one `Instance`.
pub struct Instance {
    pub(super) windows: RefCell<Vec<std::rc::Weak<AppShared>>>,
    pub(super) quit_cancel: RefCell<Option<Rc<Cell<bool>>>>,
    pub(super) any_window_shown: std::cell::Cell<bool>,
    /// Typed multi-window manager connected to `App::window(channel)`.
    pub(super) window_manager: WindowManager<WindowContent<AppWindowRoot>>,
    /// Application `Quit` handle installed by the runner.
    pub(super) quit_handle: RefCell<Option<Quit>>,
    /// Ambient system `ColorScheme` tracked via `waterui::theme::current_color_scheme`.
    pub system_scheme: Binding<ColorScheme>,
    /// Retained watcher guard keeping `system_scheme` synchronized with the host.
    pub(super) scheme_guard: RefCell<Option<Box<dyn std::any::Any>>>,
    /// Shared process launch instant for shader timelines.
    pub boot_at: Instant,
    /// The window whose pane last held embedded focus — the menu-bar's
    /// dispatch target for window-scoped commands.
    #[cfg(target_os = "macos")]
    pub(super) frontmost: RefCell<Option<std::rc::Weak<AppShared>>>,
}

impl Instance {
    /// Create the instance registry along with the [`WindowChannel`] handed
    /// to [`waterui::app::App::window`].
    pub fn new_with_channel() -> (Rc<Self>, WindowChannel<WindowContent<AppWindowRoot>>) {
        let (window_manager, channel) = WindowManager::new();
        let instance = Rc::new(Self {
            windows: RefCell::new(Vec::new()),
            quit_cancel: RefCell::new(None),
            any_window_shown: std::cell::Cell::new(false),
            window_manager,
            quit_handle: RefCell::new(None),
            system_scheme: binding(ColorScheme::Dark),
            scheme_guard: RefCell::new(None),
            boot_at: Instant::now(),
            #[cfg(target_os = "macos")]
            frontmost: RefCell::new(None),
        });
        (instance, channel)
    }

    /// Create a standalone registry for unit tests without a live runner.
    #[cfg(test)]
    pub fn new() -> Rc<Self> {
        let (instance, _channel) = Self::new_with_channel();
        instance
    }

    /// Bind the ambient platform `ColorScheme` from `env` before `App`
    /// installs its own `Theme::color_scheme` override.
    pub fn bind_ambient_color_scheme(self: &Rc<Self>, env: &Environment) {
        let ambient = current_color_scheme(env);
        self.system_scheme.set(ambient.snapshot());
        let weak = Rc::downgrade(self);
        let guard = ambient.watch(move |ctx| {
            let next = ctx.into_value();
            if let Some(inst) = weak.upgrade() {
                inst.on_system_scheme_change(next);
            }
        });
        *self.scheme_guard.borrow_mut() = Some(Box::new(guard));
    }

    pub(super) fn on_system_scheme_change(&self, next: ColorScheme) {
        if self.system_scheme.snapshot() == next {
            return;
        }
        self.system_scheme.set(next);
        let live: Vec<AppState> = self
            .windows
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .map(|shared| AppState { shared })
            .collect();
        for app in live {
            app.refresh_for_system_scheme(next);
        }
    }

    pub fn install_quit_handle(&self, quit: Option<Quit>) {
        if let Some(q) = quit {
            *self.quit_handle.borrow_mut() = Some(q);
        }
    }

    /// Shutdown every session across all live windows (`App::on_terminate`).
    pub fn shutdown_all_sessions(&self) {
        for shared in self
            .windows
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
        {
            for s in shared.sessions.borrow().iter() {
                s.terminal.shutdown();
            }
        }
        if let Some(app) = self
            .windows
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .find_map(|s| s.quick_app.borrow().clone())
        {
            app.shutdown_sessions();
        }
    }

    /// Cancellable quit confirmation (`App::on_quit_request`): asks via the
    /// first busy window's [`Dialog`] when `confirm-close-surface` applies.
    pub async fn confirm_quit_request(&self) -> QuitReply {
        let live: Vec<AppState> = self
            .windows
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .map(|shared| AppState { shared })
            .collect();
        for app in live {
            if !app.is_quick.get()
                && app.window_state.snapshot() != WindowState::Closed
                && let Some(rx) = app.prompt_close_scope(CloseScope::Quit)
            {
                return if rx.recv().await.unwrap_or(false) {
                    QuitReply::Quit
                } else {
                    QuitReply::Cancel
                };
            }
        }
        QuitReply::Quit
    }

    /// Mark `shared`'s window as the menu dispatch target.
    #[cfg(target_os = "macos")]
    pub(super) fn mark_frontmost(&self, shared: &Rc<AppShared>) {
        *self.frontmost.borrow_mut() = Some(Rc::downgrade(shared));
    }

    /// The frontmost window's `AppState` — the last focus-marked entry
    /// that still upgrades, else the first live entry (a freshly
    /// spawned window before its first focus event).
    #[cfg(target_os = "macos")]
    pub(super) fn frontmost_state(&self) -> Option<AppState> {
        self.frontmost
            .borrow()
            .as_ref()
            .and_then(std::rc::Weak::upgrade)
            .or_else(|| {
                self.windows
                    .borrow()
                    .iter()
                    .find_map(std::rc::Weak::upgrade)
            })
            .map(|shared| AppState { shared })
    }

    /// Dispatch a menu-bar command: the frontmost live window takes
    /// window-scoped actions; windowless, they land on `root`'s
    /// app-level path — a New Tab with no window opens one (the macOS
    /// convention), Close/Copy/Paste no-op until a window exists.
    #[cfg(target_os = "macos")]
    pub(super) fn menu_dispatch(&self, action: TermAction, root: &AppState) {
        if let Some(state) = self.frontmost_state() {
            state.run_palette_action(action);
        } else {
            match action {
                TermAction::NewTab => root.new_window(),
                _ => root.run_palette_action(action),
            }
        }
    }

    /// Entries whose `Weak` still upgrades — windows with a live
    /// `AppState`.
    #[cfg(test)]
    pub(super) fn live_entries(&self) -> usize {
        self.windows
            .borrow()
            .iter()
            .filter(|w| w.upgrade().is_some())
            .count()
    }

    /// Raw registry length including un-pruned dead entries.
    #[cfg(test)]
    pub(super) fn entries_len(&self) -> usize {
        self.windows.borrow().len()
    }

    /// Arms the quit-delay timer if none is armed and returns the flag
    /// the UI-executor task checks on expiry; `None` while a delay is
    /// already running (first arm wins — the delay does not re-arm).
    pub(super) fn arm_quit_delay(&self) -> Option<Rc<Cell<bool>>> {
        let mut slot = self.quit_cancel.borrow_mut();
        if slot.is_some() {
            return None;
        }
        let cancel = Rc::new(Cell::new(false));
        *slot = Some(cancel.clone());
        Some(cancel)
    }

    /// Cancels an armed quit delay: `spawn_session` calls it for any
    /// surface arriving inside the delay window.
    pub(super) fn cancel_quit_delay(&self) {
        if let Some(cancel) = self.quit_cancel.borrow_mut().take() {
            cancel.set(true);
        }
    }
}

/// The armed quit-delay's decision when its timer lands: quit unless a
/// surface spawned during the delay cancelled the arm.
pub(super) fn quit_delay_expired(cancel: &Cell<bool>) -> bool {
    !cancel.get()
}

impl AppState {
    /// Record this window as the menu-bar dispatch target — the
    /// surface's focus handler calls it when the pane takes embedded
    /// focus (which is what window activation drives).
    #[cfg(target_os = "macos")]
    pub(crate) fn mark_frontmost(&self) {
        self.instance.mark_frontmost(&self.shared);
    }

    /// Menu-bar command entry — `Instance` routes it to the frontmost
    /// live window or, windowless, this state's own app-level path.
    #[cfg(target_os = "macos")]
    pub(crate) fn menu_dispatch(&self, action: TermAction) {
        self.instance.menu_dispatch(action, self);
    }

    /// Create with one running session.
    // Sessions never leave the UI thread (PTY events arrive through a channel
    // and are consumed in `render`), so the `Arc`s only need UI confinement,
    // not Send+Sync — `Binding` is not Send+Sync by design.
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new(
        config_path: Option<std::path::PathBuf>,
        command: Option<Vec<String>>,
        instance: Rc<Instance>,
    ) -> Self {
        Self::new_inner(config_path, command, true, instance, None)
    }

    /// `spawn_initial` = whether the state opens a first tab — a
    /// `detach_tab_to_window` state arrives with its moved tab and must
    /// not. `instance` is the process's shared window registry — every
    /// `AppState` clones the same `Rc`. `quick_host` hands the
    /// drop-down the host's shared bindings: autohide writes and the
    /// host's `conditional_window` read one `quick_state`, and the
    /// close slide animates through one `quick_frame` — carried in at
    /// construction because the registry's `Weak` rules out a later
    /// `Rc::get_mut` swap.
    pub(super) fn new_inner(
        config_path: Option<std::path::PathBuf>,
        command: Option<Vec<String>>,
        spawn_initial: bool,
        instance: Rc<Instance>,
        quick_host: Option<QuickHost>,
    ) -> Self {
        let mut watcher = ConfigWatcher::new(config_path);
        if command.is_some() {
            // `-e` is the CLI spelling of `initial-command` (first
            // surface only); it does not replace the `command` config,
            // which keeps applying to every later surface.
            watcher.config.initial_command = command;
        }
        for e in &watcher.errors {
            log::error!("hydroterm config: {e}");
        }
        let for_declared = quick_host.is_none();
        let closed_launch = for_declared && spawn_initial && !watcher.config.initial_window;
        let spawn_initial = spawn_initial && (!for_declared || watcher.config.initial_window);
        if !closed_launch && for_declared {
            instance.any_window_shown.set(true);
        }
        let sys_scheme = instance.system_scheme.snapshot();
        let resolved_theme = watcher.config.resolve_theme_for_scheme(sys_scheme);
        let mut palette = Palette::from_theme(&resolved_theme);
        palette.apply_overrides(&watcher.config);
        let config_dir = watcher.path.parent().map(std::path::Path::to_path_buf);
        let window_icon =
            load_window_icon(watcher.config.window_icon.as_deref(), config_dir.as_deref());
        let applied_quick_geo = (
            watcher.config.quick_terminal_position,
            watcher.config.quick_terminal_size,
        );
        let (quick_binding, quick_frame) = match quick_host {
            Some((q, f)) => (q, f),
            None => (binding(WindowState::Closed), Rc::new(RefCell::new(None))),
        };
        let state = Self {
            shared: Rc::new(AppShared {
                sessions: Rc::new(RefCell::new(Vec::new())),
                tabs: BindingList::new(),
                session_tab: Arc::new(Mutex::new(HashMap::new())),
                selected: binding(0_u64),
                tab_count: binding(0_usize),
                tab_bar_min: binding(watcher.config.tab_bar_min_tabs),
                tab_bar_forced: Binding::default(),
                last_tab_id: Rc::new(std::cell::Cell::new(0)),
                focus_owner: Binding::default(),
                window_title: binding({
                    let base = watcher
                        .config
                        .title
                        .clone()
                        .unwrap_or_else(|| "hydroterm".into());
                    match &watcher.config.window_subtitle {
                        Some(s) => Str::from(format!("{base} — {s}")),
                        None => Str::from(base.to_string()),
                    }
                }),
                window_state: binding(if closed_launch {
                    WindowState::Closed
                } else {
                    WindowState::Normal
                }),
                window_level: binding(WindowLevel::Normal),
                window_style: binding(if for_declared && watcher.config.window_decoration {
                    decorated_window_style()
                } else {
                    WindowStyle::Borderless
                }),
                window_background: binding(configured_window_background(
                    &watcher.config,
                    &palette,
                    watcher.config.background_opacity,
                )),
                background_opacity: binding(watcher.config.background_opacity),
                background_opaque: Cell::new(false),
                attention: Binding::default(),
                cell_size: binding(Size::new(9.0, 18.0)),
                titlebar_bg: binding(watcher.config.titlebar_background),
                titlebar_fg: binding(watcher.config.titlebar_foreground),
                chrome: binding(ChromePalette::from_palette(
                    &palette,
                    &watcher.config,
                    watcher.config.background_opacity,
                )),
                window_frame: Rc::new(RefCell::new(None)),
                window_scheme: binding(crate::theme::scheme_for(
                    &watcher.config.window_theme,
                    &resolved_theme.background,
                    sys_scheme,
                )),
                title_font_family: binding(
                    watcher
                        .config
                        .window_title_font_family
                        .clone()
                        .map(Str::from),
                ),
                window_icon: binding(window_icon),
                config_gen: binding(0_u64),
                shader_cfg: binding((
                    watcher.config.custom_shader.clone(),
                    watcher.config.custom_shader_animation,
                )),
                cfg: Rc::new(RefCell::new(watcher)),
                palette: Rc::new(RefCell::new(palette)),
                palette_open: binding(false),
                palette_query: binding(Str::from("")),
                palette_field_focus: Binding::default(),
                palette_sel: binding(Some(0)),
                palette_scroll: ScrollController::new(0),
                settings_open: binding(false),
                set_font: binding(13),
                set_theme: binding(0_usize),
                set_blink: binding(true),
                quick_state: quick_binding,
                quick_frame,
                quick_monitor: Rc::new(RefCell::new(None)),
                quick_app: Rc::new(RefCell::new(None)),
                global_grabs: Rc::new(RefCell::new(Vec::new())),
                applied_quick_geo: Rc::new(RefCell::new(applied_quick_geo)),
                quick_listener_started: Rc::new(AtomicBool::new(false)),
                quick_shortcut: Rc::new(RefCell::new(None)),
                hotkey_tasks: Rc::new(RefCell::new(Vec::new())),
                quick_unavailable: Rc::new(RefCell::new(false)),
                closed_stack: Rc::new(RefCell::new(Vec::new())),
                last_restored: Rc::new(RefCell::new(None)),
                initial_spawn: Rc::new(std::cell::Cell::new(false)),
                is_quick: std::cell::Cell::new(false),
                theme_wakes: Arc::new(Mutex::new(Vec::new())),
                next_id: Arc::new(AtomicU64::new(0)),
                instance,
            }),
        };
        if spawn_initial {
            state.open_first_tab();
        }
        state.cfg.borrow_mut().config.initial_command = None;
        state
            .instance
            .windows
            .borrow_mut()
            .push(Rc::downgrade(&state.shared));
        state
    }

    /// `hide_all_windows` — minimize every registered window.
    pub fn hide_all_windows(&self) {
        for shared in self
            .instance
            .windows
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
        {
            shared.window_state.set(WindowState::Minimized);
        }
    }

    /// `all:close_window` / `close_all_windows` (Ghostty): close every
    /// window of the instance — each one's `close_window` closes its
    /// tabs with `confirm-close` prompts where configured. Dead
    /// registry entries prune as they are met.
    pub fn close_all_windows(&self) {
        let sweep: Vec<AppState> = {
            let mut windows = self.instance.windows.borrow_mut();
            windows.retain(|w| w.upgrade().is_some());
            windows
                .iter()
                .filter_map(std::rc::Weak::upgrade)
                .map(|shared| AppState { shared })
                .collect()
        };
        for app in sweep {
            app.close_window();
        }
    }

    /// Register a live surface's frame-wake for the theme monitor.
    pub fn register_theme_wake(&self, terminal: &Arc<Terminal>) {
        self.theme_wakes
            .lock()
            .unwrap()
            .push(Arc::downgrade(terminal));
    }

    /// Refresh terminal palette and chrome scheme when the ambient platform
    /// `ColorScheme` (`waterui::theme::current_color_scheme`) changes.
    pub(super) fn refresh_for_system_scheme(&self, sys_scheme: ColorScheme) {
        let config = self.cfg.borrow().config.clone();
        let resolved_theme = config.resolve_theme_for_scheme(sys_scheme);
        let mut pal = Palette::from_theme(&resolved_theme);
        pal.apply_overrides(&config);
        *self.palette.borrow_mut() = pal;
        self.update_window_background(&config);
        self.window_scheme.set(crate::theme::scheme_for(
            &config.window_theme,
            &resolved_theme.background,
            sys_scheme,
        ));
        self.theme_wakes
            .lock()
            .unwrap()
            .retain(|w| match w.upgrade() {
                Some(t) => {
                    t.proxy.request_frame();
                    true
                }
                None => false,
            });
    }

    /// Re-read the config file when it changed; live-applies font size,
    /// theme and keybinds. Called from each surface's render loop.
    pub fn poll_config(&self) {
        let (config, errors) = {
            let mut w = self.cfg.borrow_mut();
            if !w.poll() {
                return;
            }
            (w.config.clone(), w.errors.clone())
        };
        for e in &errors {
            log::error!("hydroterm config: {e}");
        }
        self.apply_config(&config);
        self.reload_toast(&config);
    }

    /// `reload-config` action: re-read the file and apply it now —
    /// the same code path the mtime watcher uses.
    pub fn reload_config(&self) {
        let (config, errors) = {
            let mut w = self.cfg.borrow_mut();
            w.reload();
            (w.config.clone(), w.errors.clone())
        };
        for e in &errors {
            log::error!("hydroterm config: {e}");
        }
        self.apply_config(&config);
        self.reload_toast(&config);
    }

    /// `app-notifications = config-reload` — a toast on the focused pane
    /// after a reload (mtime watcher or the `reload_config` action).
    pub(super) fn reload_toast(&self, config: &AppConfig) {
        if !config.app_notify_config_reload {
            return;
        }
        if let Some(s) = self.focused_session()
            && let Some(manager) = s.snackbar.borrow().as_ref()
        {
            manager.show(Snackbar::new("Configuration reloaded"));
        }
    }

    /// Ghostty `goto_split`: focus the nth leaf of the selected tab.
    /// `usize::MAX` is the last leaf (`goto_split:bottom`).
    pub fn goto_split(&self, index: usize) {
        let tab_id = self.selected.snapshot();
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let tree: SplitNode = tab.tree.snapshot();
        // `.as_slice()` — nami's `Signal` blanket impl on `Vec` makes
        // `vec.get(i)` resolve to the 0-arg `Signal::get`.
        let leaves = tree.leaves();
        let index = if index == usize::MAX {
            leaves.len().saturating_sub(1)
        } else {
            index
        };
        if let Some(&sid) = leaves.as_slice().get(index) {
            self.focus_pane(sid);
        }
    }

    /// Live-apply a freshly parsed config — shared by `poll_config`
    /// (mtime watcher) and `reload_config` (the manual action).
    pub(super) fn apply_config(&self, config: &AppConfig) {
        let sys_scheme = self.instance.system_scheme.snapshot();
        let resolved_theme = config.resolve_theme_for_scheme(sys_scheme);
        let mut pal = Palette::from_theme(&resolved_theme);
        pal.apply_overrides(config);
        *self.palette.borrow_mut() = pal;
        self.update_window_background(config);
        self.tab_bar_min.set(config.tab_bar_min_tabs);
        self.tab_bar_forced.set(None);
        self.window_scheme.set(crate::theme::scheme_for(
            &config.window_theme,
            &resolved_theme.background,
            sys_scheme,
        ));
        self.title_font_family
            .set(config.window_title_font_family.clone().map(Str::from));
        self.titlebar_bg.set(config.titlebar_background);
        self.titlebar_fg.set(config.titlebar_foreground);
        let config_dir = self
            .cfg
            .borrow()
            .path
            .parent()
            .map(std::path::Path::to_path_buf);
        self.window_icon.set(load_window_icon(
            config.window_icon.as_deref(),
            config_dir.as_deref(),
        ));
        self.config_gen
            .set(self.config_gen.snapshot().wrapping_add(1));
        let next_shader_cfg = (config.custom_shader.clone(), config.custom_shader_animation);
        if self.shader_cfg.snapshot() != next_shader_cfg {
            self.shader_cfg.set(next_shader_cfg);
        }
        // `title` — a configured window title re-applies on reload
        // (Ghostty updates every window's title).
        if let Some(t) = &config.title {
            self.window_title.set(self.title_with_subtitle(t));
        }
        // `quick-terminal-position`/`quick-terminal-size` are
        // new-window options — a changed value drops the cached quick
        // app so the next `toggle_quick_terminal` rebuilds with it.
        {
            let geo = (config.quick_terminal_position, config.quick_terminal_size);
            if *self.applied_quick_geo.borrow() != geo {
                self.applied_quick_geo.replace(geo);
                *self.quick_app.borrow_mut() = None;
            }
        }
        // `global:` chords — release removed/changed grabs, grab new
        // ones (Ghostty re-grabs global binds on config reload).
        self.regrab_globals(config);
        for s in self.sessions.borrow().iter() {
            s.terminal.proxy.set_title_report(config.title_report);
            s.terminal.proxy.set_kam_allowed(config.vt_kam_allowed);
            s.terminal
                .proxy
                .set_window_resize_allowed(config.vt_window_resize_allowed);
            // `font-size` applies on reload — but only to terminals
            // that never took a zoom override (`increase_font_size`, …).
            if !s.font_size_override.get() {
                s.font_size.set(config.font_size);
            }
            s.font_family
                .set_from(Str::from(config.font_family.clone()));
            s.unfocused_opacity.set(config.unfocused_split_opacity);
            s.context_menu_enabled
                .set(config.right_click_action == crate::config::RightClickAction::ContextMenu);
            s.terminal
                .proxy
                .set_enquiry_response(config.enquiry_response.clone());
            // Live scrollback-limit / cursor-style change — `set_options`
            // is alacritty's own live-reconfigure path. Rebuild the Config
            // exactly as spawn does so kitty-keyboard survives intact.
            let cursor_style = CursorStyle {
                shape: config.cursor_shape,
                blinking: config.cursor_blink.unwrap_or(true),
            };
            if *s.scrollback.lock().unwrap() != config.scrollback
                || *s.cursor_style.lock().unwrap() != cursor_style
                || *s.word_chars.lock().unwrap() != config.word_select_chars
            {
                let mut term = s.terminal.term.lock();
                term.set_options(alacritty_terminal::term::Config {
                    osc52: alacritty_terminal::term::Osc52::CopyPaste,
                    scrolling_history: config.scrollback,
                    kitty_keyboard: s.kitty_keyboard,
                    default_cursor_style: cursor_style,
                    semantic_escape_chars: config.word_select_chars.clone(),
                    ..Default::default()
                });
                *s.scrollback.lock().unwrap() = config.scrollback;
                *s.cursor_style.lock().unwrap() = cursor_style;
                *s.word_chars.lock().unwrap() = config.word_select_chars.clone();
            }
        }
    }

    /// Mark the tab owning `session_id` as having unseen output — the
    /// tab strip dots it until the tab is selected again. Called from
    /// each surface's parser-wake (which fires on new output).
    pub fn note_activity(&self, session_id: u64) {
        let Some(&tab_id) = self.session_tab.lock().unwrap().get(&session_id) else {
            return;
        };
        if self.selected.snapshot() == tab_id {
            return;
        }
        if let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) {
            t.activity.set(true);
        }
    }

    /// Read-only access to the current config.
    pub fn config<R>(&self, f: impl FnOnce(&AppConfig) -> R) -> R {
        f(&self.cfg.borrow().config)
    }

    /// Every registered window is `Closed` (or already gone).
    /// `is_quick` entries never block the quit: hiding the drop-down
    /// is not a window close in the `quit-after-last-window-closed`
    /// sense (mirrors the `!is_quick` guard on the tab path).
    pub(super) fn all_windows_closed(&self) -> bool {
        self.instance
            .windows
            .borrow()
            .iter()
            .all(|w| match w.upgrade() {
                Some(s) => s.is_quick.get() || s.window_state.snapshot() == WindowState::Closed,
                None => true,
            })
    }

    /// Window-state write-back (`Window::state` is our binding — the
    /// runner writes `Closed` into it on `CloseRequested`, and our own
    /// actions write it too). Under `LastWindowPolicy::StayResident`
    /// — `initial-window = false`, `quit-after-last-window-closed =
    /// false` or the delay form — the runner never ends the loop, so
    /// the `quit-after-last-window-closed` semantics live here: once
    /// a real window was shown, every window closed applies the same
    /// exit the tab-close path does (delay timer or immediate).
    pub(super) fn on_window_state_change(&self) {
        if self.is_quick.get() {
            return;
        }
        if self.window_state.snapshot() != WindowState::Closed {
            self.instance.any_window_shown.set(true);
            return;
        }
        if !self.instance.any_window_shown.get()
            || !self.config(|c| c.quit_after_last_window_closed)
            || !self.all_windows_closed()
        {
            return;
        }
        self.exit_or_delay();
    }

    /// `quit-after-last-window-closed` tail, shared by the tab-close
    /// and the window-close paths: with
    /// `quit-after-last-window-closed-delay` the exit waits out the
    /// timer (a new surface anywhere cancels it at `spawn_session`),
    /// otherwise the process quits now.
    pub(super) fn exit_or_delay(&self) {
        match self.config(|c| c.quit_after_last_window_closed_delay) {
            Some(delay) => {
                if let Some(cancel) = self.instance.arm_quit_delay() {
                    let state = self.clone();
                    spawn_local(async move {
                        sleep(std::time::Duration::from_secs_f64(delay)).await;
                        if quit_delay_expired(cancel.as_ref()) {
                            state.quit();
                        }
                    })
                    .detach();
                }
            }
            None => self.quit(),
        }
    }

    /// Ask the framework to terminate via the installed [`Quit`] handle.
    pub fn quit(&self) {
        if let Some(quit) = self.instance.quit_handle.borrow().as_ref() {
            quit.request();
        }
    }

    /// Shut every session down — the `on_terminate` hook's body, run
    /// once by the runner before it tears the runtime down.
    pub fn shutdown_sessions(&self) {
        for s in self.sessions.borrow().iter() {
            s.terminal.shutdown();
        }
    }

    /// Look up one session.
    pub fn session(&self, id: u64) -> Option<Rc<Session>> {
        self.sessions.borrow().iter().find(|s| s.id == id).cloned()
    }

    /// Every live session — `keybind = all:` applies a per-surface
    /// action to each one.
    pub fn all_sessions(&self) -> Vec<Rc<Session>> {
        self.sessions.borrow().iter().cloned().collect()
    }

    pub(super) fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// The focused session of the selected tab, if any.
    pub fn focused_session(&self) -> Option<Rc<Session>> {
        let tab_id = self.selected.snapshot();
        let focused = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.focused.snapshot())?;
        self.session(focused)
    }

    /// A key press that bubbled out of a focused modal control (palette
    /// input, settings field, title prompt, search bar, a snackbar's
    /// button): the surface's `input` never sees keys a focused widget
    /// owns, so the bind table is checked here — Ghostty fires binds
    /// over overlays (`cancel` depends on it). A hit queues on the
    /// focused session's `pending_actions`, which its surface drains
    /// into `do_action` on the next frame — one dispatch path. Misses
    /// (and `unconsumed:`/`unbind` entries) bubble on to the window.
    pub fn dispatch_bind_press(&self, press: &KeyPress) -> KeyHandling {
        let Some(session) = self.focused_session() else {
            return KeyHandling::Ignored;
        };
        let tables: Vec<String> = session
            .key_tables
            .borrow()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        // `>` trigger sequences run over focused overlays too — the
        // same probe the surface input path uses, minus PTY encoding:
        // a broken sequence's bytes are the surface's job, so a Miss
        // here forwards to the focused surface's own input path (the
        // overlay no longer holds the key by then only when the caller
        // bubbles it — treats as Ignored).
        let mut cand = session.pending_seq.borrow().clone();
        cand.push(crate::config::SeqPress {
            key: press.key().clone(),
            code: press.code(),
            mods: press.modifiers(),
        });
        let probe = self.config(|c| c.seq_probe(&cand, &tables));
        if !matches!(probe, SeqProbe::Miss) || cand.len() > 1 {
            return self.seq_resolve_overlay(session, probe, cand);
        }
        let hit = self.config(|c| {
            c.lookup_keybind_tabled(press.key(), press.code(), press.modifiers(), &tables)
        });
        match hit {
            Some((trig, Some(action), _)) if !trig.unconsumed => {
                session.pending_actions.borrow_mut().push(action);
                session.terminal.proxy.request_frame();
                KeyHandling::Handled
            }
            _ => KeyHandling::Ignored,
        }
    }

    /// `>` sequence resolution for the overlay dispatch path: Continue
    /// stores the presses; Fire queues the action on the session
    /// (`end_key_sequence` flushes the prior prefix to the PTY
    /// directly); a broken sequence encodes the captured presses into
    /// the program, matching the surface's own `seq_flush`.
    pub(super) fn seq_resolve_overlay(
        &self,
        session: std::rc::Rc<Session>,
        probe: crate::config::SeqProbe,
        cand: Vec<crate::config::SeqPress>,
    ) -> KeyHandling {
        use crate::config::SeqProbe as P;
        match probe {
            P::Continue => {
                *session.pending_seq.borrow_mut() = cand;
                KeyHandling::Handled
            }
            P::Fire(_, action, hit_table) => {
                session.pending_seq.borrow_mut().clear();
                let Some(action) = action else {
                    return self.seq_flush_overlay(&session, &cand);
                };
                if matches!(action, TermAction::EndKeySequence) {
                    let mode = *session.terminal.term.lock().mode();
                    for p in &cand[..cand.len().saturating_sub(1)] {
                        self.write_seq_press(&session, p, mode);
                    }
                    return KeyHandling::Handled;
                }
                session.pending_actions.borrow_mut().push(action);
                session.terminal.proxy.request_frame();
                if let Some(name) = hit_table {
                    let pos = session
                        .key_tables
                        .borrow()
                        .iter()
                        .rposition(|(n, once)| *once && *n == name);
                    if let Some(pos) = pos {
                        session.key_tables.borrow_mut().remove(pos);
                    }
                }
                KeyHandling::Handled
            }
            P::Miss => self.seq_flush_overlay(&session, &cand),
        }
    }

    /// Broken sequence over an overlay: `catch_all = ignore` drops it
    /// silently; otherwise the captured presses encode to the PTY.
    pub(super) fn seq_flush_overlay(
        &self,
        session: &std::rc::Rc<Session>,
        cand: &[crate::config::SeqPress],
    ) -> KeyHandling {
        let tables: Vec<String> = session
            .key_tables
            .borrow()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        let ignored = cand.last().is_some_and(|p| {
            matches!(
                self.config(|c| c.lookup_catch_all(p.mods, &tables)),
                Some((_, Some(TermAction::Ignore), _))
            )
        });
        session.pending_seq.borrow_mut().clear();
        if ignored {
            return KeyHandling::Handled;
        }
        let mode = *session.terminal.term.lock().mode();
        for p in cand {
            self.write_seq_press(session, p, mode);
        }
        KeyHandling::Handled
    }

    /// Encode one captured sequence press to the PTY; a plain
    /// `Key::Character` writes its own text bytes (the TextInput that
    /// would carry them is suppressed while the sequence resolves).
    pub(super) fn write_seq_press(
        &self,
        session: &Session,
        p: &crate::config::SeqPress,
        mode: TermMode,
    ) {
        let option_as_alt = if cfg!(target_os = "macos") {
            matches!(
                self.config(|c| c.macos_option_as_alt),
                crate::config::MacosOptionAsAlt::True
            )
        } else {
            true
        };
        if let Some(b) = crate::keys::key_to_bytes(&p.key, p.code, p.mods, mode, option_as_alt) {
            session.terminal.write(b);
        } else if let Key::Character(text) = &p.key {
            session.terminal.write(text.as_bytes().to_vec());
        }
    }

    /// Re-grant embedded key focus to `session_id`'s pane after an
    /// overlay (title prompt, confirm/paste snackbar, palette, search
    /// field) unmounts. `.focused` only fires on a `focus_owner` change,
    /// so the widget that held focus unmounting leaves keys orphaned —
    /// poking None → back re-fires the grant.
    pub fn refocus(&self, session_id: u64) {
        let tab_id = self.session_tab.lock().unwrap().get(&session_id).copied();
        if let Some(tab_id) = tab_id {
            self.focus_owner.set(None);
            self.focus_owner.set(Some((tab_id, session_id)));
        }
    }

    /// Refocus the selected tab's focused pane — used by overlay tap
    /// handlers that must return embedded keys to the surface after a
    /// press landed off it (off-surface presses clear embedded focus).
    pub fn refocus_selected(&self) {
        let tab_id = self.selected.snapshot();
        if let Some(session_id) = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.focused.snapshot())
        {
            self.refocus(session_id);
        }
    }

    /// Grid dims the new pane will measure — the reference terminal sizes
    /// the PTY at spawn from the GUI's known pane size; doing the same
    /// makes the first `sync_size` a no-op, so no resize ioctl lands
    /// while the shell is still arming its SIGWINCH handler.
    pub(super) fn initial_grid_for(
        &self,
        pane_w: f32,
        pane_h: f32,
        cell: (f32, f32),
    ) -> (usize, usize, (u16, u16)) {
        let (wpx, wpy) = self.config(|c| (c.window_padding_x, c.window_padding_y));
        let pad_x = crate::scene::PADDING + wpx;
        let pad_y = crate::scene::PADDING + wpy;
        let cols = ((pane_w - pad_x * 2.0) / cell.0).floor().max(2.0) as usize;
        let lines = ((pane_h - pad_y * 2.0) / cell.1).floor().max(1.0) as usize;
        (cols, lines, (cell.0 as u16, cell.1 as u16))
    }

    /// A focused pane's measured size + cell metrics — the estimate for a
    /// new surface's grid. `None` before the first pane has laid out.
    pub(super) fn focused_grid_estimate(&self) -> Option<(usize, usize, (u16, u16))> {
        let s = self.focused_session()?;
        let (w, h) = s.pane_px.snapshot();
        let cell = s.cell_px.get();
        (w > 0.0 && cell.0 > 0.0).then(|| self.initial_grid_for(w, h, cell))
    }

    pub(super) fn spawn_session(
        &self,
        cwd: Option<std::path::PathBuf>,
        initial_size: Option<(usize, usize, (u16, u16))>,
    ) -> Rc<Session> {
        // A surface arriving inside `quit-after-last-window-closed-delay`
        // cancels the pending quit (covers tabs, splits, undo restores).
        self.instance.cancel_quit_delay();
        let id = self.alloc_id();
        let mut cfg = self.cfg.borrow().config.clone();
        // First surface: `initial-command` (`-e`) wins over `command`.
        // `command` applies to every new surface (Ghostty semantics), so
        // a config reload re-populating it is correct on later spawns.
        if self.initial_spawn.replace(true) {
            cfg.initial_command = None;
        }
        if let Some(initial) = cfg.initial_command.take() {
            cfg.command = Some(initial);
        }
        // `working-directory` fills in when no OSC 7 cwd was inherited.
        let cwd = cwd.or_else(|| cfg.working_directory.clone());
        let session = Rc::new(Session::spawn(
            id,
            cwd,
            &cfg,
            initial_size,
            self.instance.boot_at,
        ));
        // `window-inherit-font-size`: a spawned surface takes the
        // focused surface's live zoom instead of the config value —
        // and its override flag, so a config reload doesn't reset it.
        if cfg.inherit_font_size
            && let Some(focused) = self.focused_session()
        {
            session.font_size.set(focused.font_size.snapshot());
            session
                .font_size_override
                .set(focused.font_size_override.get());
        }
        self.sessions.borrow_mut().push(session.clone());
        session
    }

    /// Spawn the launch tab and seed the embedded-focus owner so
    /// `.focused` grants key focus to the first pane at mount — the
    /// launch dead-keys fix (#29). Called from `new_inner` and by
    /// `new_window` after `window-inherit-working-directory` seeds
    /// `working-directory`.
    pub(super) fn open_first_tab(&self) {
        let first_tab = self.new_tab();
        if let Some(t) = self.tabs.iter().find(|t| t.id == first_tab) {
            self.focus_owner
                .set(Some((first_tab, t.focused.snapshot())));
        }
    }

    /// Spawn a session, wrap it in a new tab, select it. Inherits the OSC 7
    /// cwd of the currently focused session when the shell reported one
    /// (`tab-inherit-working-directory`).
    pub fn new_tab(&self) -> u64 {
        let cwd = self
            .config(|c| c.tab_inherit_working_directory)
            .then(|| {
                self.focused_session()
                    .and_then(|s| s.cwd.lock().unwrap().clone())
            })
            .flatten();
        let session = self.spawn_session(cwd, self.focused_grid_estimate());
        self.adopt_tab(session)
    }

    /// A new tab running an explicit command instead of the shell —
    /// scrollback-in-editor uses it for `$EDITOR <file>`.
    pub fn new_tab_command(&self, cmd: Vec<String>) -> u64 {
        let mut cfg = self.cfg.borrow().config.clone();
        cfg.command = Some(cmd);
        let id = self.alloc_id();
        let session = Rc::new(Session::spawn(
            id,
            None,
            &cfg,
            self.focused_grid_estimate(),
            self.instance.boot_at,
        ));
        self.sessions.borrow_mut().push(session.clone());
        self.adopt_tab(session)
    }

    pub(super) fn adopt_tab(&self, session: Rc<Session>) -> u64 {
        let tab = PaneTab {
            id: self.alloc_id(),
            title: binding(session.title.snapshot()),
            tree: binding(SplitNode::Leaf(session.id)),
            focused: binding(session.id),
            zoomed: Binding::default(),
            activity: binding(false),
            title_override: Binding::default(),
            badge: binding(false),
        };
        self.session_tab.lock().unwrap().insert(session.id, tab.id);
        let tab_id = tab.id;
        // `window-new-tab-position = current` inserts right after the
        // selected tab instead of appending at the strip's end.
        match self.config(|c| c.new_tab_position) {
            crate::config::NewTabPosition::Current => {
                let sel = self.selected.snapshot();
                let at = self
                    .tabs
                    .iter()
                    .position(|t| t.id == sel)
                    .map(|i| i + 1)
                    .unwrap_or_else(|| self.tabs.len());
                self.tabs.clone().insert(at, tab);
            }
            crate::config::NewTabPosition::End => self.tabs.clone().push(tab),
        }
        self.tab_count.set(self.tabs.len());
        self.selected.set(tab_id);
        tab_id
    }

    /// Split the pane `target` of the selected tab in `dir`; the new pane
    /// inherits the target's cwd under `split-inherit-working-directory`.
    /// `before` puts the new pane ahead of the target (left/up split).
    pub fn split_pane(&self, dir: SplitDir, target: u64, before: bool) -> Option<u64> {
        let tab_id = self.selected.snapshot();
        let tab = self.tabs.iter().find(|t| t.id == tab_id)?;
        let cwd = self
            .config(|c| c.split_inherit_working_directory)
            .then(|| {
                self.session(target)
                    .and_then(|s| s.cwd.lock().unwrap().clone())
            })
            .flatten();
        // The new pane's slot: half the target's main-axis extent minus
        // the divider, full extent on the other axis — exact, from the
        // same math `SplitNode::split` seeds the shares with.
        let initial_size = self.session(target).and_then(|s| {
            let (w, h) = s.pane_px.snapshot();
            let cell = s.cell_px.get();
            if w <= 0.0 || cell.0 <= 0.0 {
                return None;
            }
            let (nw, nh) = match dir {
                SplitDir::Row => ((w - DIVIDER_PX) / 2.0, h),
                SplitDir::Column => (w, (h - DIVIDER_PX) / 2.0),
            };
            Some(self.initial_grid_for(nw, nh, cell))
        });
        let session = self.spawn_session(cwd, initial_size);
        let slot_px = self
            .session(target)
            .map(|s| {
                let px = s.pane_px.snapshot();
                match dir {
                    SplitDir::Row => px.0,
                    SplitDir::Column => px.1,
                }
            })
            .unwrap_or_default();
        let ok = tab
            .tree
            .with_mut(|tree| tree.split(dir, target, session.id, slot_px, before));
        if !ok {
            session.terminal.shutdown();
            self.sessions.borrow_mut().retain(|s| s.id != session.id);
            return None;
        }
        // A new split is a layout change — always unzooms, even under
        // `split-preserve-zoom = navigation` (which covers navigation
        // only, per the reference).
        tab.zoomed.set(None);
        self.session_tab.lock().unwrap().insert(session.id, tab_id);
        self.focus_pane(session.id);
        Some(session.id)
    }

    /// A pane took focus — record it and sync the tab title.
    pub fn focus_pane(&self, session_id: u64) {
        let Some(tab_id) = self.session_tab.lock().unwrap().get(&session_id).copied() else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.focused.snapshot() == session_id {
            return;
        }
        // `split-preserve-zoom`: focus moves while a pane is zoomed
        // either move the zoom along (`navigation`) or unzoom (default
        // — the reference unzooms on any focus change).
        if let Some(zoomed) = tab.zoomed.snapshot()
            && zoomed != session_id
        {
            if self.config(|c| c.split_preserve_zoom_navigation) {
                tab.zoomed.set(Some(session_id));
            } else {
                tab.zoomed.set(None);
            }
        }
        tab.focused.set(session_id);
        if self.selected.snapshot() == tab_id {
            self.focus_owner.set(Some((tab_id, session_id)));
        }
        if tab.title_override.snapshot().is_none()
            && let Some(s) = self.session(session_id)
        {
            tab.title.set(s.title.snapshot());
        }
    }

    /// `window-subtitle` — the fixed subtitle appended to the window
    /// title (`base — subtitle`); empty config leaves the title alone.
    pub fn title_with_subtitle(&self, base: &str) -> Str {
        match &self.cfg.borrow().config.window_subtitle {
            Some(s) => Str::from(format!("{base} — {s}")),
            None => Str::from(base.to_string()),
        }
    }

    /// Update a session's title; mirrors onto its tab and the window
    /// title when the session is focused in the selected tab. The
    /// window title keeps its 🔔 prefix while the session's attention
    /// badge is armed (the tab chip shows the badge, not the prefix).
    pub fn set_session_title(&self, session_id: u64, title: Str) {
        if let Some(s) = self.session(session_id) {
            s.title.set(title.clone());
        }
        if let Some(tab_id) = self.session_tab.lock().unwrap().get(&session_id).copied()
            && let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id)
            && tab.focused.snapshot() == session_id
        {
            if tab.title_override.snapshot().is_none() {
                tab.title.set(title.clone());
            }
            if self.selected.snapshot() == tab_id {
                let shown = self.bell_prefixed_title(session_id, &title);
                self.window_title.set(shown);
            }
        }
    }

    /// `bell-features` `title` — the 🔔 prefix applies to the WINDOW
    /// title only; the tab chip's attention state is its 🔔 badge (one
    /// mark per surface). While armed, later OSC title changes keep the
    /// prefix (applied here in `set_session_title`). Call after the
    /// session's `notify_badge` flag is already in its new state.
    pub fn bell_title(&self, session_id: u64) {
        let Some(&tab_id) = self.session_tab.lock().unwrap().get(&session_id) else {
            return;
        };
        if self.selected.snapshot() != tab_id {
            return;
        }
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.focused.snapshot() != session_id {
            return;
        }
        let Some(s) = self.session(session_id) else {
            return;
        };
        let base = s.base_title.lock().unwrap().clone();
        self.window_title
            .set(self.bell_prefixed_title(session_id, &base));
    }

    /// `title` with the 🔔 prefix when the session's badge is armed and
    /// `bell-features` `title` is on; plus the `window-subtitle` suffix.
    pub(super) fn bell_prefixed_title(&self, session_id: u64, title: &Str) -> Str {
        let armed = self
            .session(session_id)
            .is_some_and(|s| *s.notify_badge.lock().unwrap());
        let prefixed = if armed && self.config(|c| c.bell_title) {
            Str::from(format!("\u{1f514} {title}"))
        } else {
            title.clone()
        };
        self.title_with_subtitle(&prefixed)
    }

    /// Mirror a session's `notify_badge` onto its owning tab chip
    /// (`bell-features` `attention` renders as the chip's 🔔 indicator).
    pub fn tab_badge(&self, session_id: u64, on: bool) {
        if let Some(&tab_id) = self.session_tab.lock().unwrap().get(&session_id)
            && let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id)
        {
            tab.badge.set(on);
        }
    }

    /// `set_tab_title:text` / `prompt_tab_title` — a title on the
    /// session's owning tab that persists across pane-focus changes
    /// (Ghostty). `None` clears the override; the tab resyncs to the
    /// focused session's title.
    pub fn set_tab_title(&self, session_id: u64, title: Option<String>) {
        let Some(&tab_id) = self.session_tab.lock().unwrap().get(&session_id) else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        match title {
            Some(title) => {
                tab.title_override.set(Some(Str::from(title.clone())));
                tab.title.set_from(title);
            }
            None => {
                tab.title_override.set(None);
                if let Some(s) = self.session(tab.focused.snapshot()) {
                    tab.title.set(s.title.snapshot());
                }
            }
        }
    }

    /// The id of the tab owning `session_id`.
    pub fn tab_id_of(&self, session_id: u64) -> Option<u64> {
        self.session_tab.lock().unwrap().get(&session_id).copied()
    }

    /// The owning tab's current title for `session_id` (the
    /// `prompt_tab_title` seed).
    pub fn tab_title_of(&self, session_id: u64) -> Option<Str> {
        let tab_id = *self.session_tab.lock().unwrap().get(&session_id)?;
        self.tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.title.snapshot())
    }

    /// Cycle pane focus within the selected tab.
    pub fn cycle_pane(&self, dir: isize) {
        let tab_id = self.selected.snapshot();
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let leaves = tab.tree.snapshot().leaves();
        if leaves.len() < 2 {
            return;
        }
        let pos = leaves
            .iter()
            .position(|&s| s == tab.focused.snapshot())
            .unwrap_or(0) as isize;
        let next = (pos + dir).rem_euclid(leaves.len() as isize) as usize;
        self.focus_pane(leaves[next]);
    }

    /// Directional pane focus inside the selected tab (Ghostty's
    /// goto_split): the nearest leaf across the matching-axis split.
    /// `horizontal` = left/right, `forward` = right/down.
    pub fn focus_pane_dir(&self, horizontal: bool, forward: bool) {
        let tab_id = self.selected.snapshot();
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        if let Some(next) =
            tab.tree
                .snapshot()
                .neighbor(tab.focused.snapshot(), horizontal, forward)
        {
            self.focus_pane(next);
        }
    }

    /// Move the divider beside the focused pane by ~2 cells (48pt) in
    /// the chord's direction — the keyboard path for split resizing.
    /// The drag handle (`.gesture` on the divider) is the pointer path.
    /// `px` is the divider step in points (48 from the arrow chords,
    /// configurable through `keybind = resize_split:dir,px`).
    pub fn resize_pane_dir(&self, horizontal: bool, forward: bool, px: i32) {
        let tab_id = self.selected.snapshot();
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let delta = if forward { px as f32 } else { -px as f32 };
        let tree = tab.tree.snapshot();
        // `sizes` inside the tree is a shared `Binding` — `resize_focus`
        // already publishes the move; re-setting the tree would rebuild
        // every pane surface in the tab (wiping modal state).
        if tree.resize_focus(tab.focused.snapshot(), horizontal, delta)
            && tab.zoomed.snapshot().is_some()
        {
            // Layout change — unzoom (Ghostty: any layout op unzooms).
            tab.zoomed.set(None);
        }
    }

    /// Reset all splits in the selected tab to equal shares
    /// (Ghostty `equalize_splits`).
    pub fn equalize_splits(&self) {
        let tab_id = self.selected.snapshot();
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let tree = tab.tree.snapshot();
        // `equalize` writes the shared `sizes` bindings — no `tree.set`
        // (the unchanged tree re-publish would rebuild every pane).
        tree.equalize();
        // Layout change — unzoom (`split-preserve-zoom` covers
        // navigation only).
        if tab.zoomed.snapshot().is_some() {
            tab.zoomed.set(None);
        }
    }

    /// Move the selected tab `dir` slots (wraps at both ends).
    pub fn move_tab(&self, dir: isize) {
        let cur = self.selected.snapshot();
        let tabs = self.tabs.snapshot();
        let Some(i) = tabs.iter().position(|t| t.id == cur) else {
            return;
        };
        if tabs.len() < 2 {
            return;
        }
        let j = (i as isize + dir).rem_euclid(tabs.len() as isize) as usize;
        if i == j {
            return;
        }
        let tab = tabs[i].clone();
        let _ = self.tabs.clone().remove(i);
        self.tabs.clone().insert(j, tab);
    }

    /// Drag-reorder: move tab `id` into the slot `target` occupies
    /// (Chrome/kitty semantics — the dragged tab lands on the slot it
    /// was dropped over).
    pub fn move_tab_before(&self, id: u64, target: u64) {
        if id == target {
            return;
        }
        let tabs = self.tabs.snapshot();
        let (Some(from), Some(to)) = (
            tabs.iter().position(|t| t.id == id),
            tabs.iter().position(|t| t.id == target),
        ) else {
            return;
        };
        let tab = tabs[from].clone();
        let _ = self.tabs.clone().remove(from);
        self.tabs.clone().insert(to, tab);
        // The chip press that began the drag moved interaction focus off
        // the terminal surface; re-assert it on the selected tab's pane
        // (toggling the value so the watcher re-schedules a frame).
        let sel = self.selected.snapshot();
        if let Some(t) = self.tabs.iter().find(|t| t.id == sel) {
            let f = t.focused.snapshot();
            self.focus_owner.set(None);
            self.focus_owner.set(Some((sel, f)));
        }
    }

    /// Toggle pane zoom on the selected tab: the focused pane fills the
    /// whole tab; toggling again (or re-focusing then toggling) restores
    /// the split layout.
    pub fn toggle_pane_zoom(&self) {
        let tab_id = self.selected.snapshot();
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let focused = tab.focused.snapshot();
        tab.zoomed
            .with_mut(|z| *z = z.take().is_none().then_some(focused));
    }

    /// `confirm-close` gate on `close_pane`: when the pane's PTY has a
    /// program in its foreground process group, prompt via a modal [`Dialog`]
    /// first. An idle shell (or `confirm-close = false`) closes immediately.
    pub fn try_close_pane(&self, session_id: u64) {
        use crate::config::ConfirmCloseSurface as C;
        let mode = self.config(|c| c.confirm_close);
        let session = self.session(session_id);
        let pending = session.as_ref().map(|s| s.pending_close.clone());
        let prog = session.and_then(|s| s.terminal.foreground_program());
        let prompted = match (mode, pending) {
            (C::False, _) | (_, None) => None,
            (C::True, Some(pending)) => prog.map(|p| (Str::from(p), pending)),
            (C::Always, Some(pending)) => Some((
                prog.map(Str::from)
                    .unwrap_or_else(|| Str::from("a shell session")),
                pending,
            )),
        };
        if let Some((label, pending)) = prompted {
            if pending.snapshot().is_none() {
                pending.set(Some((label, CloseScope::Pane)));
            }
            return;
        }
        self.close_pane(session_id);
    }

    /// `confirm-close` gate on `close_tab`.
    pub fn try_close_tab(&self, tab_id: u64) {
        use crate::config::ConfirmCloseSurface as C;
        let mode = self.config(|c| c.confirm_close);
        let prompted = if mode == C::False {
            None
        } else if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
            let sessions = self.sessions.borrow();
            let busy = tab
                .tree
                .snapshot()
                .leaves()
                .iter()
                .filter_map(|sid| sessions.iter().find(|s| s.id == *sid))
                .find_map(|s| s.terminal.foreground_program());
            let focus = tab.focused.snapshot();
            let pending = sessions
                .iter()
                .find(|s| s.id == focus)
                .map(|s| s.pending_close.clone());
            match mode {
                C::Always => pending.map(|pending| {
                    (
                        busy.map_or_else(|| Str::from("this tab"), Str::from),
                        Some(pending),
                    )
                }),
                C::True => busy.map(|prog| (Str::from(prog), pending)),
                C::False => None,
            }
        } else {
            None
        };
        if let Some((label, Some(pending))) = prompted {
            if pending.snapshot().is_none() {
                pending.set(Some((label, CloseScope::Tab)));
            }
            return;
        }
        self.close_tab(tab_id);
    }

    /// Open a window-wide or app-wide close confirmation dialog on the focused
    /// session if `confirm-close-surface` requires one, returning the oneshot
    /// receiver resolved when the user confirms or cancels.
    pub(crate) fn prompt_close_scope(
        &self,
        scope: CloseScope,
    ) -> Option<async_channel::Receiver<bool>> {
        use crate::config::ConfirmCloseSurface as C;
        let mode = self.config(|c| c.confirm_close);
        if mode == C::False {
            return None;
        }
        let target_session = self
            .focused_session()
            .or_else(|| self.sessions.borrow().first().cloned())?;
        let busy = self
            .sessions
            .borrow()
            .iter()
            .find_map(|s| s.terminal.foreground_program());
        let label = match mode {
            C::False => return None,
            C::True => Str::from(busy?),
            C::Always => busy.map_or_else(|| Str::from("a shell session"), Str::from),
        };
        let (tx, rx) = async_channel::bounded::<bool>(1);
        *target_session.pending_close_reply.borrow_mut() = Some(tx);
        target_session.pending_close.set(Some((label, scope)));
        Some(rx)
    }

    /// `Window::on_close_request` handler: asks via [`Dialog`] before closing
    /// a window with active foreground child processes.
    pub async fn confirm_window_close_request(&self) -> CloseReply {
        if let Some(rx) = self.prompt_close_scope(CloseScope::Window) {
            if rx.recv().await.unwrap_or(false) {
                self.shutdown_sessions();
                CloseReply::Close
            } else {
                CloseReply::Cancel
            }
        } else {
            self.shutdown_sessions();
            CloseReply::Close
        }
    }

    /// User approved the `confirm-close` dialog.
    pub fn confirm_close(&self, session_id: u64) {
        let (decision, reply) = {
            let sessions = self.sessions.borrow();
            match sessions.iter().find(|s| s.id == session_id) {
                Some(s) => (
                    s.pending_close.snapshot().map(|(_, scope)| scope),
                    s.pending_close_reply.borrow_mut().take(),
                ),
                None => (None, None),
            }
        };
        let Some(scope) = decision else {
            return;
        };
        if let Some(s) = self.session(session_id) {
            s.pending_close.set(None);
        }
        if let Some(tx) = reply {
            let _ = tx.try_send(true);
        }
        match scope {
            CloseScope::Pane => self.close_pane(session_id),
            CloseScope::Tab => {
                if let Some(tab_id) = self.session_tab.lock().unwrap().get(&session_id).copied() {
                    self.close_tab(tab_id);
                }
            }
            CloseScope::Window | CloseScope::Quit => {}
        }
    }

    /// Clear a `confirm-close` dialog without closing (Cancel / Escape).
    pub fn cancel_close_prompt(&self, session_id: u64) {
        let sessions = self.sessions.borrow();
        if let Some(s) = sessions.iter().find(|s| s.id == session_id) {
            s.pending_close.set(None);
            if let Some(tx) = s.pending_close_reply.borrow_mut().take() {
                let _ = tx.try_send(false);
            }
        }
    }

    /// Close a pane; when it's the tab's last pane, close the tab.
    pub fn close_pane(&self, session_id: u64) {
        let Some(tab_id) = self.session_tab.lock().unwrap().get(&session_id).copied() else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        match tab.tree.snapshot().remove(session_id) {
            Some(new_tree) => {
                // `undo`: capture the pane's grid before killing it —
                // the restore opens it as a one-pane tab (a mid-tree
                // reinsert would resurrect a layout the user may have
                // changed since). `None` = last leaf: `close_tab`
                // captures the whole tab instead.
                self.capture_closed(vec![session_id], ClosedNode::Leaf(0), None);
                // A leaf left the layout — drop a zoom pointing at it
                // (unzoom on layout change; also fixes a dead zoomed
                // id leaving the tab blank).
                tab.zoomed.set(None);
                // Focus a remaining leaf when the closed pane had focus.
                if tab.focused.snapshot() == session_id
                    && let Some(next) = new_tree.leaves().first()
                {
                    self.focus_pane(*next);
                }
                tab.tree.set(new_tree);
            }
            None => return self.close_tab(tab_id),
        }
        self.kill_session(session_id);
        self.session_tab.lock().unwrap().remove(&session_id);
    }

    /// Kill a session's PTY and drop it from the registry.
    pub(super) fn kill_session(&self, session_id: u64) {
        let mut sessions = self.sessions.borrow_mut();
        if let Some(pos) = sessions.iter().position(|s| s.id == session_id) {
            sessions[pos].terminal.shutdown();
            sessions.remove(pos);
        }
    }

    /// Kill every session in a tab and drop the tab; selects a neighbor.
    pub fn close_tab(&self, tab_id: u64) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let tree = tab.tree.snapshot();
        let leaves = tree.leaves();
        // `undo` capture: the whole split shape + every pane's grid.
        let order: HashMap<u64, usize> =
            leaves.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        self.capture_closed(
            leaves.clone(),
            closed_node(&tree, &order),
            Some(tab.title.snapshot().as_str().to_string()),
        );
        for sid in &leaves {
            self.kill_session(*sid);
            self.session_tab.lock().unwrap().remove(sid);
        }
        let tabs = self.tabs.snapshot();
        if let Some(pos) = tabs.iter().position(|t| t.id == tab_id) {
            let _ = self.tabs.clone().remove(pos);
            self.tab_count.set(self.tabs.len());
            if self.selected.snapshot() == tab_id {
                let remaining = self.tabs.snapshot();
                let idx = pos.min(remaining.len().saturating_sub(1));
                if let Some(next) = remaining.as_slice().get(idx) {
                    self.selected.set(next.id);
                }
            }
        }
        // The shared window-close: every path that empties a window
        // (close_surface → close_pane, close_tab, close_window, the
        // last shell exiting) ends here. The window has no content left,
        // so it is `Closed` — the runner reaps `Closed` windows under
        // both policies, and `on_window_state_change` applies
        // `quit-after-last-window-closed` (+`-delay`) the same way the
        // OS close button does: exit only once every window is closed,
        // otherwise stay resident. An empty drop-down closes too —
        // `quick-terminal` revives it.
        if self.tabs.is_empty() {
            self.window_state.set(WindowState::Closed);
        }
    }

    /// `undo` capture — snapshot each pane's cwd + SGR grid dump and
    /// push the entry (cap 8). `ids` is leaf order; `title` names the
    /// restored tab.
    pub(in crate::app) fn capture_closed(
        &self,
        ids: Vec<u64>,
        tree: ClosedNode,
        title: Option<String>,
    ) {
        let sessions = self.sessions.borrow();
        let panes: Vec<ClosedPane> = ids
            .iter()
            .filter_map(|id| sessions.iter().find(|s| s.id == *id))
            .map(|s| ClosedPane {
                cwd: s.cwd.lock().unwrap().clone(),
                dump: dump_grid_ansi(s),
            })
            .collect();
        if panes.is_empty() {
            return;
        }
        let title = title
            .or_else(|| panes.first().map(|_| "Restored".to_string()))
            .unwrap_or_default();
        let mut stack = self.closed_stack.borrow_mut();
        stack.push(ClosedTab {
            title,
            panes,
            tree,
            closed_at: Instant::now(),
        });
        while stack.len() > 8 {
            stack.remove(0);
        }
    }

    /// Ghostty `undo` — reopen the most recently closed tab (or pane,
    /// restored as a one-pane tab) with its split shape, per-pane cwd,
    /// and scrollback replayed cell-faithfully into the new surfaces.
    pub fn undo_close(&self) {
        // `undo-timeout` — an entry expires on its own clock; new pushes
        // don't revive older ones. `0` disables undo outright.
        let timeout = Duration::from_millis(self.config(|c| c.undo_timeout_ms));
        let now = Instant::now();
        let closed = {
            let mut stack = self.closed_stack.borrow_mut();
            let mut entry = None;
            while let Some(top) = stack.pop() {
                if now.duration_since(top.closed_at) <= timeout {
                    entry = Some(top);
                    break;
                }
            }
            entry
        };
        let Some(closed) = closed else {
            return;
        };
        let size = self.focused_grid_estimate();
        let mut sessions: Vec<Rc<Session>> = Vec::with_capacity(closed.panes.len());
        for p in &closed.panes {
            let s = self.spawn_session(p.cwd.clone(), size);
            // Replay the old grid before the fresh shell's prompt lands
            // — the reader can't have produced output yet (the child is
            // still exec'ing), and the term lock serializes it anyway.
            s.terminal.inject_output(&p.dump);
            sessions.push(s);
        }
        let tree = restore_node(&closed.tree, &sessions);
        let focused = tree.leaves().first().copied().unwrap_or(0);
        let tab = PaneTab {
            id: self.alloc_id(),
            title: binding(Str::from(closed.title.clone())),
            tree: binding(tree),
            focused: binding(focused),
            zoomed: Binding::default(),
            activity: binding(false),
            title_override: Binding::default(),
            badge: binding(false),
        };
        for s in &sessions {
            self.session_tab.lock().unwrap().insert(s.id, tab.id);
        }
        let tab_id = tab.id;
        self.tabs.clone().push(tab);
        self.tab_count.set(self.tabs.len());
        self.selected.set(tab_id);
        *self.last_restored.borrow_mut() = Some(tab_id);
    }

    /// Ghostty `redo` — re-close the tab `undo` just restored. The
    /// close goes through `close_tab`, which pushes a fresh undo entry,
    /// so undo and redo ping-pong the same surface. No-op when the
    /// restored tab was closed or further undone since.
    pub fn redo_close(&self) {
        let Some(tab_id) = self.last_restored.borrow_mut().take() else {
            return;
        };
        if self.tabs.iter().any(|t| t.id == tab_id) {
            self.close_tab(tab_id);
        }
    }

    /// Select the tab at 1-based index `n`.
    pub fn select_tab(&self, n: usize) {
        let id = self.tabs.iter().nth(n.saturating_sub(1)).map(|t| t.id);
        if let Some(id) = id {
            self.selected.set(id);
        }
    }

    /// Jump back to the previously-selected tab (kitty `goto_tab -1` /
    /// tmux `last-window`). No-op until a second tab was selected once.
    pub fn select_last_tab(&self) {
        let prev = self.last_tab_id.get();
        if prev != 0 && self.tabs.iter().any(|t| t.id == prev) {
            self.selected.set(prev);
        }
    }

    /// `close_window`: close every tab in this window (each goes through
    /// `confirm-close` where configured). Empty tab list quits via
    /// `quit-after-last-window-closed`.
    pub fn close_window(&self) {
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        for id in ids {
            self.try_close_tab(id);
        }
    }

    /// Ghostty `close_all_tabs` — same sweep as `close_window`.
    pub fn close_all_tabs(&self) {
        self.close_window();
    }

    /// Ghostty `close_other_tabs` — close every tab but the selected
    /// one, `confirm-close` prompts where configured.
    pub fn close_other_tabs(&self) {
        let sel = self.selected.snapshot();
        let ids: Vec<u64> = self
            .tabs
            .iter()
            .filter(|t| t.id != sel)
            .map(|t| t.id)
            .collect();
        for id in ids {
            self.try_close_tab(id);
        }
    }

    /// `toggle_tab_bar`: force the strip on/off until the next toggle;
    /// `tab-bar-min-tabs` governs again once the override is unset
    /// (the toggle flips relative to the strip's current visibility).
    pub fn toggle_tab_bar(&self) {
        let cur = self
            .tab_bar_forced
            .snapshot()
            .unwrap_or_else(|| self.tab_count.snapshot() >= self.tab_bar_min.snapshot());
        self.tab_bar_forced.set(Some(!cur));
    }

    /// Cycle tabs by `dir` (+1/-1).
    pub fn cycle_tab(&self, dir: isize) {
        let tabs = self.tabs.snapshot();
        if tabs.is_empty() {
            return;
        }
        let cur = self.selected.snapshot();
        let pos = tabs.iter().position(|t| t.id == cur).unwrap_or(0) as isize;
        let next = (pos + dir).rem_euclid(tabs.len() as isize) as usize;
        self.selected.set(tabs[next].id);
    }
}
