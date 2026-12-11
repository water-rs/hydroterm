//! Configuration: `~/.config/hydroterm/config` in `key = value` form,
//! watched for mtime changes and hot-reloaded.
//!
//! Format rationale: `key = value` lines with `#` comments are trivially
//! hand-editable, error-tolerant per line, and map 1:1 onto config keys —
//! picked over TOML/JSON because a terminal config is a flat bag of
//! scalars plus repeated `keybind` lines, which TOML's `[[array]]` tables
//! make noisy.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use alacritty_terminal::vte::ansi::{CursorShape, Rgb};
use keyboard_types::{Code, Key, Modifiers, NamedKey};

use crate::keys::{AdjustSel, FileSink, TermAction};
use crate::theme::Theme;

mod keybind;
mod parse;
#[cfg(test)]
mod tests;
mod types;
mod watcher;

pub use keybind::*;
pub use parse::ACTION_NAMES;
pub use types::*;
pub use watcher::*;
use waterui::color::ColorScheme;
use waterui::color::ColorScheme::Dark;
use waterui::color::ColorScheme::Light;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub font_size: f32,
    /// Comma-joined fallback chain: the first `font-family` line is the
    /// primary, each repeat appends (Ghostty repeatable key). Empty = auto-
    /// resolve `TermFonts`'s built-in monospace preference list.
    pub font_family: String,
    /// Whether any `font-family` line has been seen this parse — drives
    /// repeat-append (parse-time only; not serialized).
    #[doc(hidden)]
    pub font_family_set: bool,
    /// `font-family-bold` / `font-family-italic` /
    /// `font-family-bold-italic` — style-specific family overrides
    /// (Ghostty); unset falls back to `font-family`.
    pub font_family_bold: Option<String>,
    pub font_family_italic: Option<String>,
    pub font_family_bold_italic: Option<String>,
    /// Named style of the primary family applied to regular text
    /// (Ghostty `font-style` — e.g. `Italic`, `Bold Italic`, `Light`).
    pub font_style: Option<String>,
    /// `font-style-bold`/`font-style-italic`/`font-style-bold-italic` —
    /// named styles that replace the fixed variant mapping for SGR
    /// bold/italic runs (e.g. `font-style-bold = Light` draws bold
    /// text in the family's Light face).
    pub font_style_bold: Option<String>,
    pub font_style_italic: Option<String>,
    pub font_style_bold_italic: Option<String>,
    /// `font-variation`/`font-variation-bold`/`font-variation-italic`/
    /// `font-variation-bold-italic` — OpenType variable-font axis settings
    /// per face, Ghostty `tag=value` comma syntax (e.g. `wght=700,wdth=85`).
    /// Each applies only to its face; unset faces get no variations.
    pub font_variation: Option<String>,
    pub font_variation_bold: Option<String>,
    pub font_variation_italic: Option<String>,
    pub font_variation_bold_italic: Option<String>,
    /// Allow fontique's synthesis for missing faces (Ghostty
    /// `font-synthetic`): `(embolden, oblique)`; `None` = both allowed
    /// (default). Each `font-synthetic = bold|italic|bold-italic` line
    /// ORs into the allow set; any line starts the set empty.
    pub font_synthetic: Option<(bool, bool)>,
    /// Per-codepoint family overrides (Ghostty `font-codepoint-map`):
    /// `U+AAAA[-U+BBBB]=Family Name` repeated; first match wins.
    pub font_codepoint_map: Vec<(u32, u32, String)>,
    /// `font-thicken` — overdraw every glyph run to darken strokes
    /// (Ghostty `font-thicken`, default false).
    pub font_thicken: bool,
    /// `font-thicken-strength` — 0-255 thicken amount (Ghostty: 0 is
    /// the lightest thickening, not off; inert unless `font-thicken`).
    pub font_thicken_strength: u8,
    pub scrollback: usize,
    /// Resolved at load; `Auto` consults the desktop once per (re)load.
    pub theme: ThemeRef,
    /// Where a finished selection is copied (Ghostty `copy-on-select`).
    pub copy_on_select: CopyOnSelect,
    /// `selection-clear-on-typing` — a keypress that produces PTY data
    /// (or an IME composition starting) drops the selection (Ghostty
    /// default true).
    pub selection_clear_on_typing: bool,
    /// `shell-integration` — which shell gets the injected hooks.
    pub shell_integration: ShellIntegration,
    /// `shell-integration-features` — the integration extras (cursor,
    /// sudo, title); each can be turned off with `no-<feature>`.
    pub shell_features: ShellFeatures,
    /// Hide the quick terminal when its window loses focus
    /// (Ghostty `quick-terminal-autohide`; default false on Linux,
    /// matching the reference's OS-dependent default).
    pub quick_terminal_autohide: bool,
    /// `quick-terminal-position` — drop-down dock edge (top default).
    pub quick_terminal_position: QuickTermPosition,
    /// `quick-terminal-screen` — which display the drop-down docks on
    /// (Ghostty): `main` = the screen of this app's focused window,
    /// `mouse` = the screen under the pointer, `macos-menu-bar` = the
    /// primary screen (macOS: the one carrying the menu bar).
    /// Backed by `Window::placement`'s monitor selector
    /// (water-rs/waterui#1302); off macOS `macos-menu-bar` is `primary`.
    pub quick_terminal_screen: QuickTerminalScreen,
    /// `quick-terminal-keyboard-interactivity` — how the drop-down
    /// takes keyboard focus (Ghostty): `none` never takes focus,
    /// `on-demand` takes it on click, `exclusive` grabs it on show.
    /// Ghostty's default is platform-dependent: `none` on Linux
    /// (there is no OS-level grab), `on-demand` on macOS.
    pub quick_terminal_keyboard_interactivity: QuickTerminalKeyboardInteractivity,
    /// `quick-terminal-size = <primary>[,<secondary>]` — primary axis
    /// (height for top/bottom, width for left/right, orientation for
    /// center); secondary axis is maximized for edge-docked positions
    /// unless a second value is given.
    pub quick_terminal_size: Option<(QuickTermSize, Option<QuickTermSize>)>,
    /// `quick-terminal-animation-duration` — seconds the drop-down's
    /// slide-in/out animation runs (Ghostty default 0.2; `= 0` disables).
    /// Edge-docked positions slide in from the dock edge; `center` mounts
    /// instantly (there is no edge to slide from).
    pub quick_terminal_animation_duration: f32,
    /// `clipboard-trim` — trim whitespace at the ends of copied text.
    pub clipboard_trim: bool,
    /// `notify-on-command-finish-action` — how a command-finish event
    /// reports: `bell` = the bell features (default on), `notify` =
    /// the freedesktop notify-send hop (default off). Comma list,
    /// `no-` prefixes negate.
    pub notify_on_command_finish_bell: bool,
    pub notify_on_command_finish_notify: bool,
    /// `notify-on-command-finish` — raise the 🔔 notification when a
    /// command completes (Ghostty; requires OSC 133 marks).
    pub notify_on_command_finish: NotifyWhen,
    /// `notify-on-command-finish-after` — minimum command duration
    /// before it notifies (seconds; Ghostty default 5).
    pub notify_on_command_finish_after: f64,
    /// `bell-features` `title` arm — prepend 🔔 to the window/tab
    /// title when the bell rings or a notification fires (Ghostty's
    /// `title` feature). Default on.
    pub bell_title: bool,
    pub cursor_shape: CursorShape,
    /// Ghostty `cursor-style-blink`: `None` (unset) honors the program's
    /// DECSCUSR blink flag; `Some` forces blink on or off regardless.
    pub cursor_blink: Option<bool>,
    /// Shell program override; `None` = `$SHELL` with integration.
    pub shell: Option<String>,
    /// `command` — program for every new surface (Ghostty semantics:
    /// `direct:` splits verbatim argv, `shell:`/bare go through
    /// `sh -c`). `-e` maps to `initial-command`, not this.
    pub command: Option<Vec<String>>,
    /// `initial-command` — program for the first surface only
    /// (Ghostty `initial-command`); `-e`/`--` lands here.
    pub initial_command: Option<Vec<String>>,
    /// `osc-color-report-format` — component width in OSC 4/10/11/12
    /// report replies.
    pub osc_color_report_format: OscColorReportFormat,
    /// `keybind = <chord>=<action>` entries; `None` action = disabled.
    pub keybinds: Vec<(KeybindTrigger, Option<TermAction>)>,
    /// Set by `keybind = clear`: the built-in chord table
    /// (`action_chord`/`tab_chord`) no longer applies — only binds
    /// listed in the file (Ghostty `keybind = clear` semantics).
    pub keybinds_cleared: bool,
    /// Ring the X11 keyboard bell on `\a` — the `bell-features` `system`
    /// arm (in addition to the visual flash).
    pub audible_bell: bool,
    /// `bell-features` `audio` arm — play `bell_audio_path` on `\a`;
    /// with no path set nothing plays (Ghostty has no fallback sound).
    /// Default off.
    pub bell_audio: bool,
    /// Ghostty `bell-audio-path` — audio file the `audio` bell feature
    /// plays; `~/` expands to the home directory.
    pub bell_audio_path: Option<String>,
    /// Ghostty `bell-audio-volume` — playback volume 0..=1, default 0.5.
    pub bell_audio_volume: f64,
    /// `bell-features` `attention` arm — the tab's 🔔 notification badge on
    /// `TermEvent::Bell`/OSC 9 (Ghostty's request-attention feature; the
    /// badge is our attention channel). Default on; `no-attention` (or an
    /// empty `bell-features =`) turns it off.
    pub bell_attention: bool,
    /// `bell-features` `border` arm — draw a border ring around the
    /// alerted pane until it is re-focused or receives input (Ghostty's
    /// `border` feature). Default off.
    pub bell_border: bool,
    /// Window/transparency: alpha of the terminal's own background fill,
    /// 0.0 (invisible) ..= 1.0 (opaque). The winit window is created
    /// transparent when this starts below 1.0 — raising it live works;
    /// dropping it on an opaque-start window just darkens.
    pub background_opacity: f32,
    /// Request compositor blur behind translucent windows. Radius is unsupported.
    pub background_blur: bool,
    /// `background-opacity-cells` — when true the `background-opacity`
    /// alpha also applies to cells with an explicit (non-default)
    /// background color; false keeps cell backgrounds opaque over a
    /// translucent base (Ghostty `background-opacity-cells`).
    pub background_opacity_cells: bool,
    /// Guard multi-line clipboard pastes behind a confirmation overlay
    /// (Ghostty `clipboard-paste-protection`). Bracketed-paste-armed
    /// programs skip the guard — wrapped text can't execute mid-paste.
    pub paste_protection: bool,
    /// Hide the pointer while typing; it returns on the next move
    /// (Ghostty `mouse-hide-while-typing`). X11 only — XFixes HideCursor.
    pub mouse_hide_typing: bool,
    /// `mouse-shift-capture` — while a program reports the mouse
    /// (DECSET 1000/1002/1006), whether Shift reaches the program or
    /// bypasses reporting so click/drag selects terminal text
    /// (Ghostty `mouse-shift-capture`, default `false` = bypass).
    pub mouse_shift_capture: MouseShiftCapture,
    /// `mouse-reporting` — false means pointer events are never
    /// reported to the program even if it asks (Ghostty
    /// `mouse-reporting`, default true; `toggle_mouse_reporting`
    /// is the runtime form).
    pub mouse_reporting: bool,
    /// `clipboard-codepoint-map` — per-copy codepoint rewrites,
    /// `U+AAAA[-U+BBBB]=U+XXXX` or `=literal text` (repeatable,
    /// first matching range wins).
    pub clipboard_codepoint_map: Vec<(u32, u32, String)>,
    /// `clipboard-read` — policy for program clipboard reads via
    /// OSC 52 `?` requests (Ghostty `clipboard-read`, default ask).
    pub clipboard_read: ClipboardRead,
    /// `cursor-invert-fg-bg` — the block cursor swaps the cell's
    /// fg/bg so the glyph under it stays readable (Ghostty default on).
    pub cursor_invert_fg_bg: bool,
    /// `cursor-click-to-move` — a click on the cursor's row emits
    /// left/right arrow sequences repositioning the input cursor
    /// (Ghostty `cursor-click-to-move`, default off).
    pub cursor_click_to_move: bool,
    /// Blank space around the cell grid in points (Ghostty
    /// `window-padding-x` / `window-padding-y`); live-reloaded.
    pub window_padding_x: f32,
    pub window_padding_y: f32,
    /// `window-padding-balance` — center the cell grid inside the
    /// frame, splitting leftover space evenly between the two edges
    /// (Ghostty `window-padding-balance`, default false = leftover
    /// sits on the right/bottom).
    pub window_padding_balance: bool,
    /// `window-padding-color` — what the padding area is painted with
    /// (Ghostty `window-padding-color`, default `background`).
    pub window_padding_color: WindowPaddingColor,
    /// `middle-click-action` — what a middle click does (Ghostty,
    /// default `primary-paste`).
    pub middle_click_action: MiddleClickAction,
    /// `right-click-action` — secondary-click behaviour on a pane
    /// (Ghostty `right-click-action`, default `context-menu`).
    pub right_click_action: RightClickAction,
    /// `$TERM` the PTY advertises (Ghostty `term`).
    pub term: String,
    /// Whether programs may write the clipboard through OSC 52
    /// (Ghostty `clipboard-write` allow/deny).
    pub osc52_write: bool,
    /// `clipboard-write-limit-bytes` — maximum bytes a single
    /// program-initiated clipboard write may carry (Ghostty default
    /// 64 MiB). Ghostty applies the cap to the kitty OSC 5522
    /// protocol; our only program-write path is OSC 52, so the cap
    /// lands there: an over-limit write is discarded whole (kitty's
    /// EFBIG semantics — no partial clipboard state).
    pub clipboard_write_limit: usize,
    /// `bold-color` — bold-text color override (Ghostty 1.2, replacing
    /// the deprecated `bold-is-bright`, which maps `true`→`bright`,
    /// `false`→unset). Default `bright`.
    pub bold_color: BoldColor,
    /// `faint-opacity` — opacity of faint (SGR 2) text, 0.0..=1.0
    /// (Ghostty default 0.5): blends the resolved fg toward the
    /// background.
    pub faint_opacity: f32,
    /// `font-shaping-break` — Ghostty 1.2 `FontShapingBreak` packed
    /// struct; the only member today is `cursor`: break shaping runs
    /// under the cursor so a ligature can never span the cursor cell.
    /// Default on (Ghostty's `cursor: bool = true`).
    pub font_shaping_break: bool,
    /// Initial working directory when no OSC 7 cwd was reported
    /// (Ghostty `working-directory`); `~` expands at load.
    pub working_directory: Option<PathBuf>,
    /// Alpha applied to a pane that is not the focused split
    /// (Ghostty `unfocused-split-opacity`), clamped to 0.0..=1.0.
    pub unfocused_split_opacity: f32,
    /// When to show the cols×rows badge while a pane resizes
    /// (Ghostty `resize-overlay`, default `after-first`).
    pub resize_overlay: ResizeOverlay,
    /// Where in the pane the badge sits
    /// (Ghostty `resize-overlay-position`, default `center`).
    pub resize_overlay_position: ResizeOverlayPosition,
    /// How long the badge stays after the last size change, in
    /// milliseconds (Ghostty `resize-overlay-duration`, default 750).
    pub resize_overlay_ms: u64,
    /// Pointer entering a pane records it as the focused split
    /// (Ghostty `focus-follows-mouse`). App-level record only —
    /// GUI key focus still needs a press until hydrolysis#126.
    pub focus_follows_mouse: bool,
    /// Theme color overrides (Ghostty `foreground` / `background` /
    /// `cursor-color` / `selection-foreground` / `palette = N=#rgb`);
    /// applied on top of the resolved theme, live-reloaded.
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub cursor_color: Option<CellColor>,
    /// Selection text color — `selection-foreground` sets the ink; when unset
    /// the selected cell's own background becomes the ink (inverted).
    pub selection_color: Option<Rgb>,
    /// `palette = 1=#ff0000` — indexed 0-255 slot overrides.
    pub palette_overrides: Vec<(u8, Rgb)>,
    /// `window-titlebar-background`/`window-titlebar-foreground` —
    /// titlebar colors (Ghostty GTK keys). Our chrome is the WaterUI
    /// tab strip, so the pair tints that band and its labels instead.
    pub titlebar_background: Option<Rgb>,
    pub titlebar_foreground: Option<Rgb>,
    /// `key-remap` — `from=to` modifier remaps, repeatable (Ghostty).
    /// Generic names (`ctrl`/`alt`/`shift`/`super`, aliases
    /// `cmd`/`command`/`opt`/`option`/`control`) cover both sides;
    /// sided `left_x`/`right_x` hit one key. Stored flattened:
    /// `(physical modifier code, replacement Modifiers bit)`.
    pub key_remap: Vec<(Code, Modifiers)>,
    /// `vt-window-resize-allowed` — programs may resize the window
    /// with `CSI 8 ; rows ; cols t` (Ghostty, default false: a remote
    /// program must not change the window size uninvited).
    pub vt_window_resize_allowed: bool,
    /// `command-palette-entry` — custom rows appended to the command
    /// palette (Ghostty, repeat key).
    pub palette_entries: Vec<PaletteEntryCfg>,
    /// Wheel scroll speed multiplier (Ghostty `mouse-scroll-multiplier`).
    pub mouse_scroll_multiplier: f32,
    /// Ask before closing a pane/tab whose PTY foreground is a program
    /// other than the shell (Ghostty `confirm-close-surface`).
    pub confirm_close: ConfirmCloseSurface,
    /// Initial window content size in points; 0 = framework default.
    /// Applied once at launch (Ghostty `window-width`/`window-height`).
    pub window_width: f32,
    pub window_height: f32,
    /// Launch window position in points (Ghostty `window-position-x`/`y`);
    /// `None` = let the window manager choose. Applied once at launch.
    pub window_x: Option<f32>,
    pub window_y: Option<f32>,
    /// `link-url` — detect plain-text URLs on screen: Ctrl+hover
    /// underline + click-to-open + URL hints (Ghostty `link-url`,
    /// default true). `= false` disables all three paths.
    pub link_url: bool,
    /// `link-hover` — while the link modifier is held and the pointer
    /// is over a link, show the target URL in a status chip at the
    /// bottom-left of the pane (Ghostty `link-hover`, default true).
    /// `= false` disables the hover response entirely — no underline,
    /// no pointer cursor, no preview chip (click-to-open still follows
    /// `link-url`).
    pub link_hover: bool,
    /// `link-osc8` — OSC 8 hyperlinks are highlighted, previewed and
    /// openable (Ghostty, default true). Independent of `link-url`,
    /// which controls detected plain-text URLs only.
    pub link_osc8: bool,
    /// `link-previews` — which hovered links show their target in the
    /// status chip (Ghostty `link-previews`, default true): `true`
    /// previews both detected URLs and OSC8 links, `osc8` previews only
    /// OSC8 links (a detected URL's text may differ from its target),
    /// `false` never shows the chip.
    pub link_previews: LinkPreviews,
    /// Modifier that must be held for click-to-open-link (Ghostty
    /// `open-link-modifier`-style); default Super (Command) on macOS, Control
    /// elsewhere.
    pub open_link_modifier: LinkMod,
    /// `macos-option-as-alt` — whether macOS Option keys act as Alt for
    /// printable characters (`false`/`true`/`left`/`right`, default `false`).
    pub macos_option_as_alt: MacosOptionAsAlt,
    /// Multi-click (word/line select) timing window in milliseconds.
    pub click_interval: u64,
    /// Invert the selected cells' foreground/background (Ghostty
    /// `selection-invert-fg-bg`) — always swaps, even when
    /// `selection-foreground`/`selection-background` are configured.
    pub selection_invert: bool,
    /// Restore the last window geometry on launch and save it as the
    /// window moves/resizes (Ghostty `window-save-state`).
    pub window_save_state: bool,
    /// Launch every window fullscreen (Ghostty `fullscreen`).
    pub window_fullscreen: bool,
    /// Launch the first window maximized (Ghostty `maximize`).
    pub maximize: bool,
    /// Launch the process without its window — it stays resident and
    /// opens windows on demand (Ghostty `initial-window`, default
    /// true). With `false` the declared window mounts `Closed`, the
    /// runner reaps it, and `StayResident` keeps the process alive.
    pub initial_window: bool,
    /// Report cell-sized resize increments to the WM so interactive
    /// resizes snap to the grid (Ghostty `window-step-resize`, default
    /// true).
    pub window_step_resize: bool,
    /// Keep the surface open after a `command`/`-e` child exits
    /// (Ghostty `wait-after-command`, default false). Interactive
    /// shells always close their tab on exit.
    pub wait_after_command: bool,
    /// Child runtime in milliseconds below which a non-zero exit is
    /// abnormal — the surface then holds open with an error notice
    /// instead of closing silently (Ghostty
    /// `abnormal-command-exit-runtime`, default 250).
    pub abnormal_command_exit_runtime: u64,
    /// Whether programs may surface desktop notifications via OSC 9/777
    /// (Ghostty `desktop-notifications`, default true). Gates only the
    /// freedesktop notify-send hop; in-app badges still apply.
    pub desktop_notifications: bool,
    /// `progress-style` — whether OSC 9;4 progress sequences show the
    /// per-pane progress bar (Ghostty `progress-style`, default true).
    /// `= false` makes OSC 9;4 a silent no-op.
    pub progress_style: bool,
    /// Quit the app when the last tab/surface closes (Ghostty
    /// `quit-after-last-window-closed`, default true on Linux).
    pub quit_after_last_window_closed: bool,
    /// Seconds the process stays up after the last surface closes
    /// before quitting (Ghostty `quit-after-last-window-closed-delay`;
    /// a surface spawned inside the delay cancels it). `None` = exit
    /// immediately.
    pub quit_after_last_window_closed_delay: Option<f64>,
    /// Glyph color under the block cursor (Ghostty `cursor-text`);
    /// `None` = the inverted cell color.
    pub cursor_text: Option<CellColor>,
    /// `split-divider-color` — pane separator color; `None` = theme
    /// Border token.
    pub split_divider_color: Option<Rgb>,
    /// `selection-background` — selection highlight fill (Ghostty
    /// `selection-background`); `None` = the selected cell's own
    /// foreground (the reference default: swap fg/bg).
    pub selection_background: Option<Rgb>,
    /// `unfocused-split-fill` — background color painted under an
    /// unfocused split's cells (Ghostty `unfocused-split-fill`).
    pub unfocused_split_fill: Option<Rgb>,
    /// `title` — initial window/tab title; programs can still override
    /// it via OSC 0/1/2 (Ghostty `title`).
    pub title: Option<String>,
    /// `scroll-to-bottom` items (Ghostty): `keystroke` snaps to the
    /// live edge when a key writes bytes to the PTY (default on);
    /// `output` snaps on new program output while scrolled (default
    /// off — the reference documents the item but has not wired it;
    /// ours is implemented).
    pub scroll_bottom_keystroke: bool,
    pub scroll_bottom_output: bool,
    /// Alpha of the block cursor fill (Ghostty `cursor-opacity`, 0–1).
    pub cursor_opacity: f32,
    /// `env = NAME=VALUE` lines injected into spawned shells' environment.
    pub env: Vec<(String, String)>,
    /// Extra spacing per cell: `adjust-cell-width`/`adjust-cell-height`
    /// accept `N%` (of the measured cell) or `Npx` (absolute points).
    pub cell_width_adjust: CellAdjust,
    pub cell_height_adjust: CellAdjust,
    /// Cursor thickness multiplier for beam/underline shapes, percent
    /// (Ghostty `adjust-cursor-thickness`); 0 = the framework default.
    pub adjust_cursor_thickness: u16,
    /// Cursor height multiplier for beam/underline shapes, percent
    /// (Ghostty `adjust-cursor-height`); 0 = the framework default
    /// (underline 3pt at 100%, beam fills the cell).
    pub adjust_cursor_height: u16,
    /// Underline offset in points from the font's own position and a
    /// thickness multiplier percent (Ghostty `adjust-underline-position`
    /// / `adjust-underline-thickness`); 0 keeps the font values.
    pub adjust_underline_position: i16,
    pub adjust_underline_thickness: u16,
    /// Strikethrough offset/thickness, same shape as the underline pair
    /// (Ghostty `adjust-strikethrough-position` / `-thickness`).
    pub adjust_strikethrough_position: i16,
    pub adjust_strikethrough_thickness: u16,
    /// `window-subtitle` — fixed text appended to the window title after
    /// a separator; the OSC-driven part still leads (Ghostty
    /// `window-subtitle`).
    pub window_subtitle: Option<String>,
    /// `grapheme-width-method` — `legacy` skips the ZWJ-cluster join so
    /// each scalar keeps its own cells; `unicode` (default) folds the
    /// cluster into its head scalar's cells.
    pub grapheme_width_method: GraphemeWidthMethod,
    /// `adjust-font-baseline`: shifts the text baseline, measured as the
    /// distance from the cell bottom (`Npx` or `N%` of that distance).
    /// Positive values move the baseline up (Ghostty semantics).
    pub font_baseline_adjust: CellAdjust,
    /// OpenType feature toggles (kitty `font_features` / Ghostty
    /// `font-feature`): `-tag` disables (e.g. `-calt` kills ligatures),
    /// `+tag`/`tag`/`tag=N` sets a value. Repeatable.
    pub font_features: Vec<String>,
    /// Minimum WCAG contrast ratio between cell foreground and background
    /// (Ghostty `minimum-contrast`); 1.0 = off (no enforcement).
    pub minimum_contrast: f32,
    /// Color scheme of the window chrome — tab strip, dialogs, buttons
    /// (Ghostty `window-theme`): `auto` picks light/dark from the
    /// *terminal background* luminance (the reference's `auto`),
    /// `system` follows the desktop color scheme, `light`/`dark` pin the
    /// Material scheme, `ghostty` seeds the whole M3 chrome from the
    /// terminal background at launch. The terminal palette stays on
    /// `theme =`.
    pub window_theme: WindowTheme,
    /// `window-title-font-family` — family used for the tab-strip
    /// titles (Ghostty's titlebar font; ours drives the WaterUI chips).
    pub window_title_font_family: Option<String>,
    /// `class` — the desktop identity (X11 `WM_CLASS`, Wayland `app_id`)
    /// every window groups under (Ghostty `class`; default =
    /// `com.mitchellh.ghostty`). Empty `class=` resets to the compiled
    /// `WATERUI_APP_ID`/executable name.
    pub app_class: Option<String>,
    /// `x11-instance-name` — the X11 `WM_CLASS` *instance* part (`res_name`),
    /// set independently of `class` (`res_class`) so WM rules written
    /// `instance = …` match (Ghostty `x11-instance-name`). `None` = the
    /// class name fills the slot.
    pub x11_instance_name: Option<String>,
    /// Window decorations (Ghostty `window-decoration`): `false`/`none`
    /// maps the window borderless (title bar + frame removed).
    pub window_decoration: bool,
    /// `window-vsync` (Ghostty, default `true`): `true` synchronizes
    /// presentation to display refresh (`PresentMode::DisplaySynchronized`),
    /// `false` selects uncapped presentation (`PresentMode::Unsynchronized`).
    pub window_vsync: bool,
    /// `window-colorspace` (Ghostty `srgb|display-p3`, default `srgb`).
    pub window_colorspace: WindowColorspace,
    /// `window-icon` — custom PNG window icon path (`None` = default).
    pub window_icon: Option<PathBuf>,
    /// `custom-shader` — ordered list of WGSL or Shadertoy GLSL shader paths.
    pub custom_shader: Vec<PathBuf>,
    /// `custom-shader-animation` (`true` = while focused, `false`, `always`).
    pub custom_shader_animation: CustomShaderAnimation,
    /// Background image drawn under the grid (Ghostty `background-image`):
    /// path (with `~` expansion); `None` = off.
    pub background_image: Option<PathBuf>,
    /// Opacity of `background-image` (0–1, Ghostty `background-image-opacity`).
    pub background_image_opacity: f32,
    /// Fit of `background-image` inside the surface rect (Ghostty
    /// `background-image-fit`): contain/cover/stretch/none
    /// (Ghostty's four values; `none` = native size, positioned).
    pub background_image_fit: BgFit,
    /// Repeat `background-image` instead of stretching one copy
    /// (Ghostty `background-image-repeat`).
    pub background_image_repeat: bool,
    /// Anchor of `background-image` when it does not cover the surface
    /// (Ghostty `background-image-position`, default center).
    pub background_image_position: BgPos,
    /// `window-new-tab-position = end|current` — where a new tab is
    /// inserted in the strip (Ghostty `window-new-tab-position`).
    pub new_tab_position: NewTabPosition,
    /// New window inherits the focused surface's OSC 7 working
    /// directory (Ghostty `window-inherit-working-directory`,
    /// default true). A new window is a fresh `AppState`, so the
    /// inherit lands as an override on its `working-directory`.
    pub inherit_working_directory: bool,
    /// New tab inherits the focused surface's OSC 7 working
    /// directory (Ghostty `tab-inherit-working-directory`,
    /// default true).
    pub tab_inherit_working_directory: bool,
    /// New split inherits the split-off pane's OSC 7 working
    /// directory (Ghostty `split-inherit-working-directory`,
    /// default true).
    pub split_inherit_working_directory: bool,
    /// New tab/window/pane inherits the focused surface's live font
    /// size instead of the config value (Ghostty
    /// `window-inherit-font-size`, default true).
    pub inherit_font_size: bool,
    /// Snap the viewport to the cursor when an interaction that can move
    /// it lands while scrolled back — paste, IME commit, program-input
    /// keys (Ghostty folds this into input snapping; ours gates the
    /// non-key-bytes paths; `scroll-to-bottom = keystroke` covers key bytes).
    pub scroll_to_cursor: bool,
    /// `tab-bar-min-tabs` — hide the tab strip while fewer than this many
    /// tabs exist (Ghostty `window-show-tab-bar = auto` ⇔ 2). Default 2
    /// = auto (show only when 2+ tabs exist).
    pub tab_bar_min_tabs: usize,
    /// `word-select-chars` — characters that terminate a word for
    /// double-click selection (alacritty `semantic_escape_chars`
    /// semantics; literal `\t`/`\n` in the file expand to tab/newline).
    pub word_select_chars: String,
    /// `visual-bell` — flash the pane surface on BEL (default true).
    /// `audible-bell` rings the X11 keyboard bell; both independent.
    pub visual_bell: bool,
    /// `visual-bell-color` — the bell flash overlay color (Ghostty);
    /// `None` = the theme foreground.
    pub visual_bell_color: Option<Rgb>,
    /// `open-link-with` — program run to open links. `{}` in an argument
    /// is replaced by the URL; otherwise the URL is appended as the
    /// last argument. Unset → `xdg-open`.
    pub open_link_with: Option<String>,
    /// `link` — extra clickable patterns (Ghostty's proposed
    /// `link = <regex>`); a matched span underlines on the
    /// `open-link-modifier` hover and opens through `open-link-with`.
    pub link_patterns: Vec<regex::Regex>,
    /// `enquiry-response` — reply bytes for a primary DA query
    /// (`CSI c`), C escapes decoded (`\e`, `\xNN`, `\n`). Empty/unset
    /// keeps the built-in `\x1b[?6c` (alacritty's VT102 answer).
    pub enquiry_response: Option<String>,
    /// `clipboard-paste-bracketed-safe` — when false, pasted text keeps
    /// its escape bytes verbatim (Ghostty's paranoia-off mode; default
    /// true strips them so a paste cannot escape the bracket).
    pub paste_bracketed_safe: bool,
    /// `image-storage-limit` — byte cap on the kitty graphics payload
    /// store (Ghostty, default 320 MB).
    pub image_storage_limit: usize,
    /// `config-file` — include paths recorded while expanding the config
    /// (repeat key; cycles and missing files warn instead of failing).
    pub config_files: Vec<PathBuf>,
    /// `app-notifications` — in-app toast toggles; the reference gates
    /// `clipboard-copy` and `config-reload` notifications this way
    /// (`no-<name>` disables; repeat key).
    pub app_notify_clipboard_copy: bool,
    pub app_notify_config_reload: bool,
    /// `selection-clear-on-copy` — clear the selection after an explicit
    /// `copy_to_clipboard`; `copy-on-select` never clears it.
    pub selection_clear_on_copy: bool,
    /// `undo-timeout` — ms a closed-surface undo entry stays restorable
    /// (Ghostty default 5s; `0` disables undo entirely).
    pub undo_timeout_ms: u64,
    /// `title-report` — answer `CSI 21 t` with `OSC l <title> ST`;
    /// default off (the reference treats it as an information leak).
    pub title_report: bool,
    /// `vt-kam-allowed` — let `CSI 2 h` (ANSI KAM) lock the keyboard.
    /// Ghostty default false: the request is refused and typing keeps
    /// reaching the program.
    pub vt_kam_allowed: bool,
    /// `search-foreground` / `search-background` (candidate matches).
    pub search_foreground: Option<CellColor>,
    pub search_background: Option<CellColor>,
    /// `search-selected-foreground` / `search-selected-background`
    /// (the focused match).
    pub search_selected_foreground: Option<CellColor>,
    pub search_selected_background: Option<CellColor>,
    /// `split-preserve-zoom` — `navigation` moves the zoom to the
    /// split `goto_split` focuses instead of unzooming; every layout
    /// change (split/close/resize/equalize) still unzooms (Ghostty
    /// 1.3 `navigation`; `no-navigation` disables, default).
    pub split_preserve_zoom_navigation: bool,
    /// `config-default-files` — when false, stop loading the remaining
    /// default locations (`$XDG_CONFIG_DIRS` then `$XDG_CONFIG_HOME`;
    /// a `--config` path already stands alone).
    pub config_default_files: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            font_size: 13.0,
            font_family: String::new(),
            font_family_set: false,
            font_family_bold: None,
            font_family_italic: None,
            font_family_bold_italic: None,
            font_style: None,
            font_style_bold: None,
            font_style_italic: None,
            font_style_bold_italic: None,
            font_variation: None,
            font_variation_bold: None,
            font_variation_italic: None,
            font_variation_bold_italic: None,
            font_synthetic: None,
            font_codepoint_map: Vec::new(),
            font_thicken: false,
            font_thicken_strength: 255,
            scrollback: 10_000,
            osc_color_report_format: OscColorReportFormat::Bits16,
            initial_command: None,
            quick_terminal_autohide: false,
            theme: ThemeRef::Named("hydroterm-dark".into()),
            copy_on_select: CopyOnSelect::Primary,
            selection_clear_on_typing: true,
            shell_integration: ShellIntegration::Detect,
            shell_features: ShellFeatures {
                cursor: true,
                sudo: true,
                title: true,
            },
            quick_terminal_position: QuickTermPosition::Top,
            quick_terminal_screen: QuickTerminalScreen::Main,
            // Ghostty defaults `quick-terminal-keyboard-interactivity`
            // to `none` off macOS (no OS-level exclusive grab exists
            // outside it) and `on-demand` on macOS.
            quick_terminal_keyboard_interactivity: if cfg!(target_os = "macos") {
                QuickTerminalKeyboardInteractivity::OnDemand
            } else {
                QuickTerminalKeyboardInteractivity::None
            },
            quick_terminal_size: None,
            quick_terminal_animation_duration: 0.2,
            clipboard_trim: true,
            bell_title: true,
            grapheme_width_method: GraphemeWidthMethod::Unicode,
            cursor_shape: CursorShape::Block,
            cursor_blink: None,
            shell: None,
            command: None,
            keybinds: Vec::new(),
            keybinds_cleared: false,
            // `bell-features` defaults (Ghostty): `attention` and `title`
            // on, `system`/`audio`/`border` off.
            audible_bell: false,
            bell_audio: false,
            bell_audio_path: None,
            bell_audio_volume: 0.5,
            bell_attention: true,
            bell_border: false,
            background_opacity: 1.0,
            background_blur: false,
            background_opacity_cells: false,
            paste_protection: true,
            mouse_hide_typing: true,
            mouse_shift_capture: MouseShiftCapture::False,
            mouse_reporting: true,
            clipboard_codepoint_map: Vec::new(),
            notify_on_command_finish: NotifyWhen::No,
            notify_on_command_finish_after: 5.0,
            notify_on_command_finish_bell: true,
            notify_on_command_finish_notify: false,
            clipboard_read: ClipboardRead::Ask,
            cursor_invert_fg_bg: true,
            cursor_click_to_move: false,
            window_padding_x: 0.0,
            window_padding_y: 0.0,
            window_padding_balance: false,
            window_padding_color: WindowPaddingColor::Background,
            middle_click_action: MiddleClickAction::PrimaryPaste,
            right_click_action: RightClickAction::ContextMenu,
            term: "xterm-256color".to_string(),
            osc52_write: true,
            clipboard_write_limit: 64 * 1024 * 1024,
            titlebar_background: None,
            titlebar_foreground: None,
            key_remap: Vec::new(),
            vt_window_resize_allowed: false,
            bold_color: BoldColor::Bright,
            faint_opacity: 0.5,
            font_shaping_break: true,
            working_directory: None,
            unfocused_split_opacity: 1.0,
            resize_overlay: ResizeOverlay::AfterFirst,
            resize_overlay_position: ResizeOverlayPosition::Center,
            resize_overlay_ms: 750,
            focus_follows_mouse: false,
            foreground: None,
            background: None,
            cursor_color: None,
            selection_color: None,
            palette_overrides: Vec::new(),
            palette_entries: Vec::new(),
            mouse_scroll_multiplier: 1.0,
            confirm_close: ConfirmCloseSurface::True,
            window_width: 0.0,
            window_height: 0.0,
            window_x: None,
            window_y: None,
            open_link_modifier: if cfg!(target_os = "macos") {
                LinkMod::Super
            } else {
                LinkMod::Ctrl
            },
            macos_option_as_alt: MacosOptionAsAlt::False,
            click_interval: 400,
            selection_invert: false,
            window_save_state: false,
            window_fullscreen: false,
            maximize: false,
            initial_window: true,
            window_step_resize: true,
            wait_after_command: false,
            abnormal_command_exit_runtime: 250,
            desktop_notifications: true,
            progress_style: true,
            quit_after_last_window_closed: true,
            quit_after_last_window_closed_delay: None,
            split_divider_color: None,
            selection_background: None,
            unfocused_split_fill: None,
            title: None,
            cursor_text: None,
            scroll_bottom_keystroke: true,
            scroll_bottom_output: false,
            cursor_opacity: 1.0,
            env: Vec::new(),
            cell_width_adjust: CellAdjust::None,
            cell_height_adjust: CellAdjust::None,
            adjust_cursor_thickness: 0,
            adjust_cursor_height: 0,
            adjust_underline_position: 0,
            adjust_underline_thickness: 0,
            adjust_strikethrough_position: 0,
            adjust_strikethrough_thickness: 0,
            window_subtitle: None,
            font_baseline_adjust: CellAdjust::None,
            font_features: Vec::new(),
            minimum_contrast: 1.0,
            window_theme: WindowTheme::Auto,
            window_title_font_family: None,
            app_class: None,
            x11_instance_name: None,
            window_decoration: true,
            window_vsync: true,
            window_colorspace: WindowColorspace::Srgb,
            window_icon: None,
            custom_shader: Vec::new(),
            custom_shader_animation: CustomShaderAnimation::Focused,
            background_image: None,
            background_image_opacity: 1.0,
            background_image_fit: BgFit::Contain,
            background_image_repeat: false,
            background_image_position: BgPos::Center,
            new_tab_position: NewTabPosition::End,
            inherit_working_directory: true,
            tab_inherit_working_directory: true,
            split_inherit_working_directory: true,
            inherit_font_size: true,
            scroll_to_cursor: true,
            tab_bar_min_tabs: 2,
            link_url: true,
            link_hover: true,
            link_osc8: true,
            link_previews: LinkPreviews::True,
            word_select_chars: alacritty_terminal::term::SEMANTIC_ESCAPE_CHARS.to_string(),
            visual_bell: true,
            visual_bell_color: None,
            open_link_with: None,
            link_patterns: Vec::new(),
            enquiry_response: None,
            app_notify_clipboard_copy: true,
            app_notify_config_reload: true,
            selection_clear_on_copy: false,
            undo_timeout_ms: 5000,
            title_report: false,
            vt_kam_allowed: false,
            search_foreground: None,
            search_background: None,
            search_selected_foreground: None,
            search_selected_background: None,
            split_preserve_zoom_navigation: false,
            config_default_files: true,
            paste_bracketed_safe: true,
            image_storage_limit: 320 * 1024 * 1024,
            config_files: Vec::new(),
        }
    }
}

/// The default config path: `$XDG_CONFIG_HOME/hydroterm/config`
/// (or `~/.config/hydroterm/config`).
pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("hydroterm/config")
}

/// `background-opacity-cells` mapping: the alpha applied to cells with
/// an explicit background (Ghostty — `background-opacity` reaches cell
/// backgrounds only when the flag is on; otherwise they stay opaque).
pub fn cell_bg_alpha(cells_on: bool, opacity: f32) -> f32 {
    if cells_on { opacity } else { 1.0 }
}

/// Template written when no config file exists yet.
pub(super) const TEMPLATE: &str = include_str!("template.conf");

impl AppConfig {
    /// Resolve the theme reference into a concrete theme using the ambient
    /// platform `ColorScheme` (`ColorScheme::Dark` when unspecified).
    pub fn resolve_theme(&self) -> Theme {
        self.resolve_theme_for_scheme(Dark)
    }

    /// Resolve the theme reference against `system_scheme`.
    pub fn resolve_theme_for_scheme(&self, system_scheme: ColorScheme) -> Theme {
        match &self.theme {
            ThemeRef::Auto => Theme::for_scheme(system_scheme),
            ThemeRef::Named(name) => Theme::by_name(name).unwrap_or_else(Theme::hydroterm_dark),
            ThemeRef::Pair { light, dark } => {
                let name = if system_scheme == Light { light } else { dark };
                Theme::by_name(name).unwrap_or_else(Theme::hydroterm_dark)
            }
        }
    }
}
