use super::*;

/// Which theme a `theme =` value resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeRef {
    /// Follow the desktop light/dark preference.
    Auto,
    /// A named theme from the catalog (e.g. `solarized-dark`).
    Named(String),
    /// `theme = light:<name>,dark:<name>` — a named theme per mode,
    /// resolved against the same desktop preference as `Auto`
    /// (Ghostty's light/dark theme pair).
    Pair { light: String, dark: String },
}

/// `copy-on-select` routing — where a finished selection lands
/// (Ghostty semantics: `true` = selection clipboard only,
/// `clipboard` = system clipboard AND selection, `false` = neither;
/// `primary`/`both`/`on`/`no`/`disabled` accepted as aliases).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOnSelect {
    Disabled,
    Primary,
    Both,
}

/// `cursor-color` / `cursor-text` / `search-*` color spec (Ghostty
/// `TerminalColor`): a direct color, or `cell-foreground` /
/// `cell-background` resolved against the cell's own colors at draw
/// time (available since the reference's 1.2.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellColor {
    Rgb(Rgb),
    CellForeground,
    CellBackground,
}

impl CellColor {
    /// Resolve against a cell's effective colors.
    pub fn resolve(self, cell_fg: Rgb, cell_bg: Rgb) -> Rgb {
        match self {
            Self::Rgb(c) => c,
            Self::CellForeground => cell_fg,
            Self::CellBackground => cell_bg,
        }
    }
}

/// `mouse-shift-capture` — under what circumstances Shift is reported to
/// the running program in mouse events (Ghostty). `False`/`Never` never
/// report it, `True` reports it only when the program has no mouse
/// capture, `Always` always reports it. When Shift is not captured, a
/// shifted press/drag bypasses the program's mouse reporting and does
/// the local selection instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseShiftCapture {
    False,
    True,
    Always,
    Never,
}

/// `shell-integration` — which spawned shell gets the auto-injected
/// OSC 133/7 hooks (`detect` = bash/zsh/fish, `none` disables).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellIntegration {
    None,
    Detect,
    Bash,
    Zsh,
    Fish,
}

/// `shell-integration-features` — which integration extras a supported
/// shell gets (Ghostty `cursor,sudo,title`; `no-` prefixes disable).
#[derive(Debug, Clone, Copy)]
pub struct ShellFeatures {
    /// Cursor style changes at the prompt (bar while editing).
    pub cursor: bool,
    /// `sudo` wrapper preserving the terminal's env under sudo.
    pub sudo: bool,
    /// Window/tab title driven by the prompt (`user@host:cwd`).
    pub title: bool,
}

/// `quick-terminal-position` — where the drop-down docks on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickTermPosition {
    Top,
    Bottom,
    Left,
    Right,
    Center,
}

/// `quick-terminal-screen` — the monitor the drop-down resolves
/// against (Ghostty `quick-terminal-screen`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuickTerminalScreen {
    /// The app's focused window's monitor (`main`).
    #[default]
    Main,
    /// The monitor under the pointer (`mouse`).
    Mouse,
    /// The primary monitor (`macos-menu-bar`).
    MacosMenuBar,
}

/// `quick-terminal-keyboard-interactivity` — the drop-down's focus
/// policy (Ghostty `quick-terminal-keyboard-interactivity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickTerminalKeyboardInteractivity {
    /// The window never takes keyboard focus (`none`).
    None,
    /// Showing does not focus; a click does (`on-demand`).
    OnDemand,
    /// Showing focuses the window (`exclusive`).
    Exclusive,
}

/// `quick-terminal-size` — one axis extent of the drop-down window:
/// a percentage of the screen (`50%`) or pixels (`300px`). A bare
/// number is a config error (Ghostty `quick-terminal-size`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QuickTermSize {
    Percent(f64),
    Px(f64),
}

/// `bold-color` — bold-text color override (Ghostty 1.2, replacing
/// `bold-is-bright`): `Bright` lifts every bold cell to the bright
/// palette slot; `Color` fixes the default-fg bold color AND lifts
/// bold palette colors to bright; `None` = no bold recoloring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BoldColor {
    None,
    Bright,
    Color(Rgb),
}

/// `grapheme-width-method` — whether a grapheme cluster occupies the
/// width of its cluster (unicode) or each scalar gets its own cells
/// (legacy). Ghostty `grapheme-width-method`, default `unicode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphemeWidthMethod {
    Unicode,
    Legacy,
}

/// `right-click-action` — what a secondary click does on a pane
/// (Ghostty `right-click-action`, default `context-menu`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightClickAction {
    /// Show the framework context menu (and extend a live selection
    /// under the pointer, xterm-style).
    ContextMenu,
    /// Copy the active selection to the clipboard.
    Copy,
    /// Paste the clipboard at the pointer.
    Paste,
    /// Copy the live selection; paste the clipboard when nothing is
    /// selected (Ghostty `copy-or-paste`).
    CopyOrPaste,
    /// Do nothing on a right click.
    Ignore,
}

/// `middle-click-action` — what a middle click does on a pane
/// (Ghostty `middle-click-action`, default `primary-paste`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiddleClickAction {
    /// Paste the PRIMARY selection.
    PrimaryPaste,
    /// Paste the regular clipboard.
    ClipboardPaste,
    /// Do nothing on a middle click.
    Ignore,
}

/// `confirm-close-surface` — when closing a pane/tab prompts
/// (Ghostty `confirm-close-surface`, default `true`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmCloseSurface {
    /// Never prompt — close immediately.
    False,
    /// Prompt only when a program other than the shell is running.
    True,
    /// Always prompt, even at an idle shell.
    Always,
}

/// `window-new-tab-position` — where a new tab lands in the strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewTabPosition {
    /// Append after the last tab (Ghostty default).
    End,
    /// Insert immediately after the selected tab.
    Current,
}

/// `notify-on-command-finish` — when a shell-integrated command
/// completes (OSC 133 `D`), whether to raise the 🔔 notification
/// (Ghostty). `unfocused` fires only when the session isn't the
/// focused pane of the selected tab (app-level approximation — OS
/// window focus isn't observable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyWhen {
    No,
    Unfocused,
    Always,
}

/// `window-padding-color` — how the space around the cell grid is
/// colored (Ghostty `window-padding-color`, default `background`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPaddingColor {
    /// Padding always takes the theme background.
    Background,
    /// Each padding cell extends the color of the cell next to it. On
    /// the primary screen, vertical extension is skipped when the
    /// nearest row has any default-background cells, is a prompt row,
    /// or contains a perfect-fit powerline glyph — the alternate
    /// screen extends unconditionally.
    Extend,
    /// Always extend, ignoring the primary-screen heuristics.
    ExtendAlways,
}

/// `resize-overlay` — when the cols×rows chip shows during a resize
/// (Ghostty 3-state enum; `true`/`false` parse as the deprecated
/// `always`/`never` spellings this repo accepted before the enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeOverlay {
    /// Never show the chip.
    Never,
    /// Show on every resize, including the first layout.
    Always,
    /// Skip the surface's initial-layout resize (Ghostty default).
    AfterFirst,
}

/// `resize-overlay-position` — where in the pane the chip sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeOverlayPosition {
    Center,
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// `osc-color-report-format` — component width in OSC 4/10/11/12
/// report replies (`none` suppresses the reply).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscColorReportFormat {
    /// No reply.
    None,
    /// `rgb:rr/gg/bb` (8-bit, unscaled).
    Bits8,
    /// `rgb:rrrr/gggg/bbbb` (16-bit, scaled — the default).
    Bits16,
}

/// `window-theme` values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WindowTheme {
    /// Pick light/dark from the terminal background luminance — the
    /// reference's `auto` ("based on terminal background").
    Auto,
    Light,
    Dark,
    /// Follow the OS/desktop color-scheme preference.
    System,
    /// Chrome takes the terminal palette — the M3 style is seeded
    /// from the terminal background at launch (reference `ghostty`).
    Ghostty,
}

/// `window-colorspace` values (Ghostty `srgb|display-p3`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WindowColorspace {
    #[default]
    Srgb,
    DisplayP3,
}

/// `custom-shader-animation` values (Ghostty `true|false|always`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CustomShaderAnimation {
    /// Animate shaders only while the pane is focused (default).
    #[default]
    Focused,
    /// Never animate custom shaders (`time` stays frozen).
    False,
    /// Animate custom shaders even while unfocused.
    Always,
}

/// `background-image-fit` values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BgFit {
    /// Scale to fit inside, preserve aspect (letterboxed).
    Contain,
    /// Scale to fill, preserve aspect (cropped).
    Cover,
    /// Scale to fill, distorting aspect.
    Stretch,
    /// Native size, positioned; `background-image-repeat` tiles it.
    None,
}

/// `link-previews` values (Ghostty `true|false|osc8`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LinkPreviews {
    /// Preview every hovered link's target.
    #[default]
    True,
    /// Preview only OSC8 hyperlinks.
    Osc8,
    /// Never show the link preview chip.
    False,
}

/// `background-image-position` anchors (Ghostty, default `center`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BgPos {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    /// `center` — the reference default.
    #[default]
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl BgPos {
    /// Anchor factors along each axis: 0.0 = leading edge, 0.5 = center,
    /// 1.0 = trailing edge.
    pub fn factors(self) -> (f64, f64) {
        match self {
            Self::TopLeft => (0.0, 0.0),
            Self::TopCenter => (0.5, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::CenterLeft => (0.0, 0.5),
            Self::Center => (0.5, 0.5),
            Self::CenterRight => (1.0, 0.5),
            Self::BottomLeft => (0.0, 1.0),
            Self::BottomCenter => (0.5, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }
}

/// Per-cell spacing adjustment: `N%` of the measured cell or `Npx`
/// absolute points (bare numbers read as percent, matching Ghostty).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum CellAdjust {
    /// No adjustment.
    #[default]
    None,
    /// Fraction of the measured cell extent (0.20 = +20%).
    Fraction(f32),
    /// Absolute points added to the cell extent.
    Points(f32),
}

impl CellAdjust {
    /// Apply the adjustment to a measured extent.
    pub fn apply(self, base: f32) -> f32 {
        match self {
            Self::None => base,
            Self::Fraction(p) => base * (1.0 + p),
            Self::Points(px) => base + px,
        }
    }
}

/// A `command-palette-entry` config row (Ghostty): the palette title,
/// the description shown in the chord slot, and the action string,
/// resolved through the same action table keybinds use.
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteEntryCfg {
    pub title: String,
    pub description: String,
    pub action: String,
}

/// Modifier required to open links with a click (`open-link-modifier`).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum LinkMod {
    /// Control key (default off macOS).
    #[default]
    Ctrl,
    Shift,
    Alt,
    /// The "super"/meta key (Command, default on macOS).
    Super,
}

impl std::str::FromStr for LinkMod {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ctrl" => Ok(Self::Ctrl),
            "shift" => Ok(Self::Shift),
            "alt" => Ok(Self::Alt),
            "super" => Ok(Self::Super),
            other => Err(format!("bad open-link-modifier {other:?}")),
        }
    }
}

/// `macos-option-as-alt` — whether macOS Option keys act as Alt (emitting
/// ESC-prefixed sequences instead of composing Unicode characters).
/// Ghostty `macos-option-as-alt`, default `false`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum MacosOptionAsAlt {
    /// Neither Option key acts as Alt; Option composes characters via AppKit.
    #[default]
    False,
    /// Both Option keys act as Alt.
    True,
    /// Only the left Option key acts as Alt; right Option composes characters.
    Left,
    /// Only the right Option key acts as Alt; left Option composes characters.
    Right,
}

impl MacosOptionAsAlt {
    /// Whether the currently held physical modifier `Code`s qualify Option as
    /// Alt under this policy.
    #[cfg(any(target_os = "macos", test))]
    pub fn matches_held(self, held_mod_codes: &std::collections::HashSet<Code>) -> bool {
        match self {
            Self::False => false,
            Self::True => true,
            Self::Left => held_mod_codes.contains(&Code::AltLeft),
            Self::Right => held_mod_codes.contains(&Code::AltRight),
        }
    }
}

/// Program clipboard-read policy (`clipboard-read`).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ClipboardRead {
    /// Reads are answered immediately.
    Allow,
    /// Reads wait on a confirm prompt (snackbar "Allow" or Enter).
    #[default]
    Ask,
    /// Reads are answered with empty text.
    Deny,
}
