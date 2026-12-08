//! The `waterui::canvas::Canvas` host for a terminal session: input routing
//! (keyboard, IME, pointer, scroll), the PTY event drain, and resize
//! bookkeeping. Drawing records into `waterui::canvas::Cx` inside a reactive
//! `Cx::scope`; rendering itself belongs to the backend.
//!
//! The PTY parser runs on its own thread and posts wake-ups over a lock-free
//! `async_channel` drained on the main thread, incrementing `frame_tick` to
//! re-record the terminal scope without polling timers.
//!
//! # State ownership (water-rs/hydroterm#66)
//!
//! nami notifies watchers synchronously, so `frame_tick` written at the end
//! of input handling re-runs the draw scope *inside the input call*. The
//! pre-split layout kept the whole surface in one `Rc<RefCell<_>>` shared
//! by the input and draw closures, and that reentrancy panicked on the
//! still-live input borrow. `into_canvas` therefore splits the surface:
//!
//! - `DrawState` — fonts, the geometry write side, resize overlay, blink,
//!   bell visuals — owned by the draw closure behind a cell only it ever
//!   borrows; the draw pass never writes `frame_tick`, so the cell can
//!   never be reentered while borrowed.
//! - `InputState` — modifier/click/scroll bookkeeping — owned outright by
//!   the input closure as `Cell` fields, so no borrow of any kind is live
//!   when `bump_frame` runs.
//! - `SurfaceShared` — the handles plus the narrow interaction cells both
//!   sides touch (search, hints, preedit, hover, clipboard). Copiable bits
//!   ride plain `Cell`s; the `RefCell`s are read or written in short
//!   bursts that never span a signal write.
//! - `Geometry` — a `Cell`-copied snapshot of the draw side's grid
//!   metrics, the only geometry input and the IME-caret closure read.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::WindowSize;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{TermMode, viewport_to_point};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, Processor, Rgb};
use waterui::canvas::{Canvas, Cx, Extend, ImageSource, ImageStatus, PixelBuffer, PixelFormat};
use waterui::cursor::CursorStyle;
use waterui::graphics::input::{
    Code, Key, Modifiers, NamedKey, ScrollUnit, SurfaceInputEvent, SurfacePointerButton,
};
use waterui::layout::{Affine2, Point as UiPoint, Rect as UiRect, Size as UiSize};
use waterui::log;
use waterui::reactive::SignalExt as _;
use waterui::snackbar::Snackbar;
use waterui::task::{sleep, spawn_local};
use waterui::window::{UserAttention, WindowState};
use waterui::{Binding, Signal, Str, binding};
use waterui_text::FontCollection;

use crate::app::{AppState, Session};
use crate::config::{MouseShiftCapture, SeqPress, SeqProbe};
use crate::fonts::TermFonts;
use crate::keys::{FileSink, TermAction, action_chord, key_release_bytes, key_to_bytes, tab_chord};
use crate::mouse::{self, CellPos, MouseAction};
use crate::osctap::TapEvent;
use crate::palette::Palette;
use crate::scene::{self, CursorInfo, DrawContext, HintSpan, PADDING, ScrollInfo, cursor_info};
use crate::terminal::TermEvent;

/// Blink half-period for the cursor.
const BLINK_HALF: Duration = Duration::from_millis(530);

/// The blink state one rendered frame publishes to the clock watcher.
#[derive(Clone, Copy)]
struct BlinkSchedule {
    epoch: Instant,
    rendered_phase: u128,
}

/// When the next frame is needed, in the only form the frame timer may
/// read: copied values, never a borrow of draw, input, or shared state. nami
/// notifies the `frame_tick` scope synchronously, so a borrow held here would
/// be live when the write reentered the render closure.
#[derive(Clone, Copy)]
struct FrameSchedule {
    /// Bell, resize-overlay, or search animation needs a frame every
    /// `CONTINUOUS_FRAME`.
    continuous_animation: bool,
    /// Cursor blink needs a frame at each phase transition after the one
    /// rendered last.
    blink: Option<BlinkSchedule>,
}

/// The frame cadence of continuous animation (bell flash, resize overlay,
/// search) — the rate the `Cx::time()` ticks were meant to approximate.
/// Time-bounded work only: the schedule drops `continuous_animation` as soon
/// as the animation ends, and the timer stops being armed.
const CONTINUOUS_FRAME: Duration = Duration::from_millis(16);

impl FrameSchedule {
    /// When the next time-driven frame becomes due: the instant blink phase
    /// `rendered_phase + 1` begins, or one continuous-animation frame out —
    /// whichever is sooner. `None` when nothing time-driven is live, the
    /// idle state the terminal rests in.
    ///
    /// A blink deadline already in the past is returned as-is: the render
    /// was delayed beyond its phase transition, so the re-render is due
    /// immediately.
    fn next_frame_deadline(self, now: Instant) -> Option<Instant> {
        let blink = self.blink.map(|blink| {
            let millis = (blink.rendered_phase + 1) * BLINK_HALF.as_millis();
            blink.epoch + Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
        });
        let continuous = self.continuous_animation.then_some(now + CONTINUOUS_FRAME);
        [blink, continuous].into_iter().flatten().min()
    }
}

/// The deadline one rendered frame publishes to the frame timer: `Some`
/// when a time-driven frame becomes due then, `None` when nothing
/// time-driven is live and any armed timer must cancel.
type FrameDeadline = Option<Instant>;

/// The frame-timer driver task: each render publishes its deadline through
/// the channel, and the driver re-arms by cancellation — dropping the
/// pending sleeper's handle cancels it (the semantics `animate_frame`
/// relies on), so the newest deadline always governs exactly one sleeper.
/// When the sleeper fires it bumps `frame_tick`, re-recording the terminal
/// scope; that render publishes the next deadline and the loop continues.
///
/// The canvas's own clock cannot drive this: `Cx::time()` advances only
/// inside presented frames, so a correctly idle terminal — no frames
/// presented — never fires a watcher on it, and keeping it observed would
/// mean continuous display-rate rendering. The driver runs on the UI
/// executor, which the run loop pumps independent of frame presentation.
fn spawn_frame_timer(
    rx: async_channel::Receiver<FrameDeadline>,
    tick: &Binding<u64>,
) -> Box<dyn std::any::Any> {
    let tick = tick.clone();
    Box::new(spawn_local(async move {
        // Type-erased so the driver need not name the executor's task type;
        // dropping the box drops the handle, cancelling the sleeper.
        let mut sleeper: Option<Box<dyn std::any::Any>> = None;
        while let Ok(deadline) = rx.recv().await {
            drop(sleeper.take());
            if let Some(deadline) = deadline {
                let wait = deadline.saturating_duration_since(Instant::now());
                let tick = tick.clone();
                sleeper = Some(Box::new(spawn_local(async move {
                    sleep(wait).await;
                    tick.set(tick.snapshot().wrapping_add(1));
                })));
            }
        }
    }))
}

/// Cursor blink phase at `now`, the single phase function shared by the
/// render pass and the frame timer's deadline computation.
fn blink_phase_at(epoch: Instant, now: Instant) -> u128 {
    now.saturating_duration_since(epoch).as_millis() / BLINK_HALF.as_millis()
}

fn blink_on_phase(phase: u128) -> bool {
    phase.is_multiple_of(2)
}

/// Bell flash decay time.
const BELL_FLASH_SECS: f32 = 0.15;

/// Overlay alpha of a bell flash: a step flash at full strength for the
/// whole `BELL_FLASH_SECS` duration — kitty's `visual_bell` semantics,
/// clearly visible rather than a faint decaying hint.
const BELL_FLASH_ALPHA: f32 = 0.35;

mod actions;
mod bell;
mod input;
mod search;
#[cfg(test)]
mod tests;

use actions::*;
pub(crate) use bell::dump_grid_ansi;
use bell::*;
use search::*;

/// One terminal surface — the construction-time bundle of everything a
/// session's canvas needs. `into_canvas` splits it into the draw, input,
/// shared and wake pieces the canvas closures own (see the module docs).
pub struct TermSurface {
    pub(super) session: Rc<Session>,
    pub(super) app: AppState,
    pub(super) fonts: TermFonts,
    /// Shared palette — swapped on theme reload.
    pub(super) palette: Rc<RefCell<Palette>>,
    pub(super) font_size_pt: f32,
    /// The `font-family` pref the shaping stack was built for — compared
    /// against `session.font_family` each frame (hot reload).
    pub(super) family_pref: String,
    /// `font-family-bold` / `-italic` / `-bold-italic` last applied —
    /// re-resolved inside `sync_fonts` only when one changes.
    pub(super) style_prefs: (Option<String>, Option<String>, Option<String>),
    pub(super) font_style_pref: Option<String>,
    pub(super) variant_style_prefs: (Option<String>, Option<String>, Option<String>),
    /// `font-variation*` specs — [regular, bold, italic, bold-italic].
    pub(super) variation_prefs: [Option<String>; 4],
    pub(super) codepoint_map_pref: Vec<(u32, u32, String)>,

    // geometry (grid size in cells, logical units at draw time)
    pub(super) cols: u16,
    pub(super) lines: u16,
    /// Draw/input origin of the cell grid — `PADDING`, or `PADDING` plus
    /// half the leftover when `window-padding-balance` centers the grid.
    pub(super) pad_x: f32,
    pub(super) pad_y: f32,

    /// Reactive tick bumped whenever input, PTY output, or an image-status
    /// callback requires re-recording the `Canvas` scope.
    pub(super) frame_tick: Binding<u64>,
    // cross-thread wake pipe: parser thread → channel → local future →
    // `frame_tick` on the main thread.
    pub(super) wake_tx: Option<async_channel::Sender<()>>,
    /// Physical modifier `Code`s currently held — the `key-remap`
    /// map translates these before semantic `Modifiers` are built.
    /// Cleared on focus loss so a missed release can't wedge a bit.
    pub(super) held_mod_codes: std::collections::HashSet<Code>,
    /// Bumped on every drained parser wake — part of the search stamp,
    /// so new output re-runs an open search.
    pub(super) content_gen: Rc<Cell<u64>>,
    /// Dead-man switch for the spawned future — cleared on teardown/None.
    pub(super) wake_alive: Rc<Cell<bool>>,
    /// Epoch returned by `set_wake`; passed to `clear_wake` so dropping a
    /// stale surface after its replacement installed a wake can't erase
    /// the live callback.
    pub(super) wake_epoch: Cell<u64>,
    /// The parked drain future; cancelled on teardown.
    pub(super) wake_task: Option<Box<dyn std::any::Any>>,

    // interaction state
    pub(super) focused: bool,
    pub(super) modifiers: Modifiers,
    /// Protocol button currently held (drag reporting).
    pub(super) held_button: Option<u8>,
    pub(super) selecting: bool,
    /// (instant, row, col, count) of the last press for multi-click.
    pub(super) last_click: Option<(Instant, usize, usize, u8)>,
    pub(super) preedit: Option<(String, usize)>,
    pub(super) scroll_accum_px: f64,
    pub(super) bell_at: Option<Instant>,
    /// `bell-features` `border` — ring the pane until re-focused or
    /// interacted with (cleared in `clear_notify_badge`).
    pub(super) bell_border: bool,
    /// Last grid-size change for the `resize-overlay` badge decay.
    pub(super) resize_at: Option<Instant>,
    /// Resizes seen on this surface — `resize-overlay = after-first`
    /// suppresses the very first one (the initial layout).
    pub(super) resize_count: u32,
    /// Last time the bell actually rang (throttle).
    pub(super) bell_ring_at: Option<Instant>,
    /// Same throttle slot for the `bell-features` `audio` player —
    /// separate so `system,audio` rings both channels on one BEL.
    pub(super) bell_audio_ring_at: Option<Instant>,
    pub(super) bell_audio_warn_at: Option<Instant>,
    pub(super) blink_epoch: Instant,
    pub(in crate::surface) search: Option<Search>,
    /// URL hint mode state — chips over every visible link + digits typed.
    pub(in crate::surface) hints: Option<HintState>,
    /// Keyboard selection mode (`start_selection`): `(anchor, moving end)`;
    /// `term.selection` is rebuilt from the pair on each move.
    pub(super) keysel: Option<(Point, Point)>,
    pub(super) clipboard: Option<waterkit_clipboard::Clipboard>,
    /// `mouse-hide-while-typing`: hides the cursor via `CursorStyle::Hidden`
    /// until the next pointer move or click.
    pub(super) typing_hidden: bool,
    /// `toggle_mouse_visibility` manual hide state — survives pointer
    /// motion until toggled off (Ghostty).
    pub(super) pointer_hidden: bool,
    /// Set inside `on_key` when the press was claimed by an action
    /// (keybind, built-in chord, keysel, modal prompt) — suppresses the
    /// `TextInput` hydrolysis delivers right after the press so a bound
    /// key never echoes into the PTY. Text prompts leave it unset:
    /// their `on_text` arm still wants the char.
    pub(super) suppress_key_text: bool,
    /// `content_gen` seen by the last `build()` — `scroll-to-bottom
    /// output` snaps when the term publishes new cells while scrolled.
    pub(super) last_output_gen: Cell<u64>,
    /// Linux PRIMARY selection (X11, or Wayland data-control where the
    /// compositor offers it) — waterkit-clipboard's `PrimarySelection`;
    /// claims on copy-on-select, middle-click reads it.
    #[cfg(target_os = "linux")]
    pub(super) primary: Option<waterkit_clipboard::PrimarySelection>,
    /// Last pointer position in surface-local coords — re-evaluates the
    /// Ctrl+hover link affordance when the modifier chord changes.
    pub(super) pointer_at: (f64, f64),
    /// Click anchor in surface-local coords (`Some((cx, cy))` while a button
    /// is down, `None` after release; `last_click_pos` preserves negative
    /// Shadertoy release coordinates for `iMouse`).
    pub(super) shader_click: (f32, f32, bool),
    /// Last rendered cursor rectangle and resolved color for `#54` uniforms.
    pub(super) last_cursor_uniform: Option<(UiRect, Rgb)>,
    /// Ctrl-hovered link span in viewport segments `(c0, c1, row)` —
    /// drawn underlined and drives the pointer cursor.
    pub(super) hover_link: Vec<(usize, usize, usize)>,
    /// Drives `.cursor(...)` on the Canvas: `IBeam` over the grid,
    /// `PointingHand` over a Ctrl-hovered link, `Hidden` while hidden.
    pub hover_cursor: Binding<CursorStyle>,
    /// `background-image` decode cache: (config path, decoded source+dims).
    pub(super) bg_img: Rc<RefCell<BgImageCache>>,
    /// Accessible value exposed to screen readers (`Canvas::offered_value`).
    pub(super) a11y_value: Binding<Option<Str>>,

    /// `HYDROTERM_INPUT_STATS` read once at construction — gates the
    /// per-frame input/draw breakdown below.
    pub(super) input_stats: bool,
    /// `SurfaceInputEvent` deliveries since the last frame.
    pub(super) stat_events: u64,
    /// Key-press deliveries since the last frame.
    pub(super) stat_keys: u64,
    /// Timestamp of the previous key delivery — inter-key gap basis.
    pub(super) last_key_at: Option<Instant>,
}

/// `background-image` decode cache: (config path, semantic image + pixel dims + status guard).
pub(super) type BgImageCache = (
    Option<std::path::PathBuf>,
    Option<(ImageSource, u32, u32, Box<dyn std::any::Any>)>,
);

/// Grid/font geometry snapshot shared with the input and IME-caret
/// closures. Written once per frame by the draw side (`sync_size`) and
/// copied out with one `Cell` read wherever input-time coordinate math
/// needs it — a `Cell` copy carries no borrow, so these reads can never
/// form a critical section.
#[derive(Clone, Copy)]
pub(in crate::surface) struct Geometry {
    pub(in crate::surface) cols: u16,
    pub(in crate::surface) lines: u16,
    pub(in crate::surface) pad_x: f32,
    pub(in crate::surface) pad_y: f32,
    pub(in crate::surface) metrics: crate::fonts::CellMetrics,
}

/// Everything the canvas closures share, cloned into each of them: cheap
/// handles (`session`, `app`, the palette cell, the `frame_tick` channel)
/// plus the narrow interaction cells input writes and draw reads.
///
/// # Borrow discipline (hydroterm#66)
///
/// The input closure and the draw closure never borrow the same cell.
/// State only one of them uses lives in `InputState`/`DrawState`; what
/// they share lives here behind narrow cells whose borrows are short
/// bursts: a burst never spans a signal write (`frame_tick` or any
/// `Binding::set`), so a synchronous reentrant frame — nami notifies
/// watchers synchronously — can never find a conflicting borrow live.
/// Copyable bits ride plain `Cell`s, which have no borrows at all.
#[derive(Clone)]
pub(in crate::surface) struct SurfaceShared {
    pub(in crate::surface) session: Rc<Session>,
    pub(in crate::surface) app: AppState,
    pub(in crate::surface) palette: Rc<RefCell<Palette>>,
    pub(in crate::surface) frame_tick: Binding<u64>,
    pub(in crate::surface) content_gen: Rc<Cell<u64>>,
    pub(in crate::surface) geometry: Rc<Cell<Geometry>>,
    /// Written by the input closure (`on_focus`), read by the draw pass
    /// for cursor visuals.
    pub(in crate::surface) focused: Rc<Cell<bool>>,
    /// IME composition in progress — input writes, draw copies once per
    /// frame.
    pub(in crate::surface) preedit: Rc<RefCell<Option<(String, usize)>>>,
    /// Ctrl-hovered link segments — input writes, draw copies once per
    /// frame for the underline.
    pub(in crate::surface) hover_link: Rc<RefCell<Vec<(usize, usize, usize)>>>,
    pub(in crate::surface) search: Rc<RefCell<Option<Search>>>,
    pub(in crate::surface) hints: Rc<RefCell<Option<HintState>>>,
    /// Keyboard selection mode state — input and the action layer.
    pub(in crate::surface) keysel: Rc<Cell<Option<(Point, Point)>>>,
    pub(in crate::surface) clipboard: Rc<RefCell<Option<waterkit_clipboard::Clipboard>>>,
    #[cfg(target_os = "linux")]
    pub(in crate::surface) primary: Rc<RefCell<Option<waterkit_clipboard::PrimarySelection>>>,
    pub(in crate::surface) pointer_at: Rc<Cell<(f64, f64)>>,
    pub(in crate::surface) pointer_hidden: Rc<Cell<bool>>,
    pub(in crate::surface) typing_hidden: Rc<Cell<bool>>,
    /// `bell-features` `border` ring — set in the event drain, cleared on
    /// focus/input, read by the draw pass.
    pub(in crate::surface) bell_border: Rc<Cell<bool>>,
    /// `HYDROTERM_INPUT_STATS` counters — input increments, draw reads
    /// and resets once per frame.
    pub(in crate::surface) stat_events: Rc<Cell<u64>>,
    pub(in crate::surface) stat_keys: Rc<Cell<u64>>,
    pub(in crate::surface) last_key_at: Rc<Cell<Option<Instant>>>,
    pub(in crate::surface) input_stats: bool,
    pub(in crate::surface) hover_cursor: Binding<CursorStyle>,
    pub(in crate::surface) a11y_value: Binding<Option<Str>>,
}

/// Input-exclusive state: owned outright by the `.on_input` closure
/// (an `Rc` clone each for the other closures exists only so teardown
/// ordering matches the single-cell layout this replaced — they never
/// read or write it). Every field is interior-mutable so the handlers
/// take `&self`: there is no borrow of any kind to hold across a signal
/// write.
pub(in crate::surface) struct InputState {
    pub(in crate::surface) sh: SurfaceShared,
    /// Physical modifier `Code`s currently held — cleared on focus loss.
    pub(in crate::surface) held_mod_codes: RefCell<std::collections::HashSet<Code>>,
    pub(in crate::surface) modifiers: Cell<Modifiers>,
    /// Protocol button currently held (drag reporting).
    pub(in crate::surface) held_button: Cell<Option<u8>>,
    pub(in crate::surface) selecting: Cell<bool>,
    /// (instant, row, col, count) of the last press for multi-click.
    pub(in crate::surface) last_click: Cell<Option<(Instant, usize, usize, u8)>>,
    pub(in crate::surface) scroll_accum_px: Cell<f64>,
    /// Set inside `on_key` when the press was claimed by an action —
    /// suppresses the paired `TextInput`.
    pub(in crate::surface) suppress_key_text: Cell<bool>,
    /// Click anchor in surface-local coords — written for parity with the
    /// pre-split layout; the live shader uniform path is `Session::note_shader_mouse_button`.
    pub(in crate::surface) shader_click: Cell<(f32, f32, bool)>,
}

impl std::ops::Deref for InputState {
    type Target = SurfaceShared;
    fn deref(&self) -> &SurfaceShared {
        &self.sh
    }
}

/// Draw-exclusive state: the shaping stack, geometry write side, resize
/// overlay, blink, bell visuals and the a11y sync. Owned by the draw
/// closure behind a `RefCell` nothing else ever borrows — the input
/// closure has no reference it can borrow, and the draw closure never
/// writes `frame_tick` itself, so the cell can never be reentered while
/// borrowed. (`Rc` clones in the sibling closures are lifetime ballast
/// matching the old single-cell teardown order; they are never borrowed.)
pub(in crate::surface) struct DrawState {
    pub(in crate::surface) sh: SurfaceShared,
    pub(in crate::surface) fonts: TermFonts,
    pub(in crate::surface) font_size_pt: f32,
    pub(in crate::surface) family_pref: String,
    pub(in crate::surface) style_prefs: (Option<String>, Option<String>, Option<String>),
    pub(in crate::surface) font_style_pref: Option<String>,
    pub(in crate::surface) variant_style_prefs: (Option<String>, Option<String>, Option<String>),
    pub(in crate::surface) variation_prefs: [Option<String>; 4],
    pub(in crate::surface) codepoint_map_pref: Vec<(u32, u32, String)>,
    // geometry write side — mirrored into `sh.geometry` each frame
    pub(in crate::surface) cols: u16,
    pub(in crate::surface) lines: u16,
    pub(in crate::surface) pad_x: f32,
    pub(in crate::surface) pad_y: f32,
    pub(in crate::surface) resize_at: Option<Instant>,
    pub(in crate::surface) resize_count: u32,
    pub(in crate::surface) bell_at: Option<Instant>,
    pub(in crate::surface) bell_ring_at: Option<Instant>,
    pub(in crate::surface) bell_audio_ring_at: Option<Instant>,
    pub(in crate::surface) bell_audio_warn_at: Option<Instant>,
    pub(in crate::surface) blink_epoch: Instant,
    pub(in crate::surface) last_cursor_uniform: Option<(UiRect, Rgb)>,
    /// `content_gen` seen by the last `build()`.
    pub(in crate::surface) last_output_gen: u64,
    pub(in crate::surface) bg_img: Rc<RefCell<BgImageCache>>,
}

impl std::ops::Deref for DrawState {
    type Target = SurfaceShared;
    fn deref(&self) -> &SurfaceShared {
        &self.sh
    }
}

/// The cross-thread wake pipe machinery and its teardown. Owned by the
/// mount closure (which borrows it once, to install) plus lifetime
/// ballast in the draw closure; the `Drop` reproduces the teardown the
/// single-cell surface ran when its last reference went away.
pub(in crate::surface) struct WakeState {
    pub(in crate::surface) wake_tx: Option<async_channel::Sender<()>>,
    /// Dead-man switch for the spawned future — cleared on teardown.
    pub(in crate::surface) wake_alive: Rc<Cell<bool>>,
    /// Epoch returned by `set_wake`; passed to `clear_wake` so dropping a
    /// stale surface after its replacement installed a wake can't erase
    /// the live callback.
    pub(in crate::surface) wake_epoch: Cell<u64>,
    /// The parked drain future; cancelled on teardown.
    pub(in crate::surface) wake_task: Option<Box<dyn std::any::Any>>,
    /// The frame-timer driver task; cancelled on teardown.
    pub(in crate::surface) frame_timer_task: Option<Box<dyn std::any::Any>>,
    /// Kept for the teardown's `clear_wake`.
    pub(in crate::surface) terminal: std::sync::Arc<crate::terminal::Terminal>,
}

impl WakeState {
    pub(in crate::surface) fn ensure_wake_installed(&mut self, sh: &SurfaceShared) {
        if self.wake_task.is_some() {
            return;
        }
        self.install_wake(sh);
    }

    pub(in crate::surface) fn install_wake(&mut self, sh: &SurfaceShared) {
        let (tx, rx) = async_channel::unbounded::<()>();
        let epoch = self.terminal.proxy.set_wake({
            let tx = tx.clone();
            move || {
                let _ = tx.try_send(());
            }
        });
        self.wake_epoch.set(epoch);
        self.wake_alive.set(true);
        let _ = tx.try_send(());
        let alive = Rc::clone(&self.wake_alive);
        let content_gen = Rc::clone(&sh.content_gen);
        let app = sh.app.clone();
        let session_id = sh.session.id;
        let tick = sh.frame_tick.clone();
        let sniff = std::env::var_os("HYDRO_SNIFF").is_some();
        self.wake_task = Some(Box::new(spawn_local(async move {
            while rx.recv().await.is_ok() {
                if !alive.get() {
                    break;
                }
                while rx.try_recv().is_ok() {}
                content_gen.set(content_gen.get() + 1);
                if sniff {
                    log::debug!(
                        target: "hydroterm::sniff",
                        session = session_id,
                        generation = content_gen.get(),
                        "wake drain"
                    );
                }
                app.note_activity(session_id);
                tick.set(tick.snapshot().wrapping_add(1));
            }
        })));
        self.wake_tx = Some(tx);
    }
}

impl Drop for WakeState {
    fn drop(&mut self) {
        self.wake_alive.set(false);
        if let Some(tx) = &self.wake_tx {
            let _ = tx.try_send(());
        }
        self.terminal.proxy.clear_wake(self.wake_epoch.get());
    }
}

impl TermSurface {
    /// Scene content for one session — the host's shared font collection is
    /// resolved once here, per pane.
    pub fn new(
        session: Rc<Session>,
        app: AppState,
        palette: Rc<RefCell<Palette>>,
        fonts: FontCollection,
    ) -> Self {
        let font_size = session.font_size.snapshot();
        let family_pref = session.font_family.snapshot().to_string();
        app.register_theme_wake(&session.terminal);
        let style_prefs = app.config(|c| {
            (
                c.font_family_bold.clone(),
                c.font_family_italic.clone(),
                c.font_family_bold_italic.clone(),
            )
        });
        let font_style_pref = app.config(|c| c.font_style.clone());
        let variant_style_prefs = app.config(|c| {
            (
                c.font_style_bold.clone(),
                c.font_style_italic.clone(),
                c.font_style_bold_italic.clone(),
            )
        });
        let codepoint_map_pref = app.config(|c| c.font_codepoint_map.clone());
        let variation_prefs = app.config(|c| {
            [
                c.font_variation.clone(),
                c.font_variation_bold.clone(),
                c.font_variation_italic.clone(),
                c.font_variation_bold_italic.clone(),
            ]
        });
        let mut fonts = TermFonts::load(fonts, font_size, &family_pref);
        fonts.set_style_families(&style_prefs.0, &style_prefs.1, &style_prefs.2);
        fonts.set_font_style(&font_style_pref);
        fonts.set_variant_styles(
            &variant_style_prefs.0,
            &variant_style_prefs.1,
            &variant_style_prefs.2,
        );
        fonts.set_variations(&variation_prefs);
        fonts.set_codepoint_map(&codepoint_map_pref);
        Self {
            session,
            app,
            fonts,
            style_prefs,
            font_style_pref,
            variant_style_prefs,
            variation_prefs,
            codepoint_map_pref,
            palette,
            font_size_pt: font_size,
            family_pref,
            cols: 0,
            lines: 0,
            pad_x: PADDING,
            pad_y: PADDING,
            frame_tick: binding(0_u64),
            wake_tx: None,
            held_mod_codes: std::collections::HashSet::new(),
            content_gen: Rc::new(Cell::new(0)),
            wake_alive: Rc::new(Cell::new(false)),
            wake_epoch: Cell::new(0),
            wake_task: None,
            focused: false,
            modifiers: Modifiers::empty(),
            held_button: None,
            selecting: false,
            last_click: None,
            preedit: None,
            scroll_accum_px: 0.0,
            bell_at: None,
            bell_border: false,
            resize_at: None,
            resize_count: 0,
            bell_ring_at: None,
            bell_audio_ring_at: None,
            bell_audio_warn_at: None,
            blink_epoch: Instant::now(),
            search: None,
            hints: None,
            keysel: None,
            clipboard: waterkit_clipboard::Clipboard::new().ok(),
            typing_hidden: false,
            pointer_hidden: false,
            suppress_key_text: false,
            last_output_gen: Cell::new(0),
            #[cfg(target_os = "linux")]
            primary: waterkit_clipboard::PrimarySelection::new().ok(),
            pointer_at: (0.0, 0.0),
            shader_click: (0.0, 0.0, false),
            last_cursor_uniform: None,
            hover_link: Vec::new(),
            hover_cursor: binding(CursorStyle::IBeam),
            bg_img: Rc::new(RefCell::new((None, None))),
            a11y_value: Binding::default(),
            input_stats: std::env::var_os("HYDROTERM_INPUT_STATS").is_some(),
            stat_events: 0,
            stat_keys: 0,
            last_key_at: None,
        }
    }

    /// Build the public [`Canvas`] view (with `.on_input`, `.on_ime_caret`,
    /// `.offered_label`, and `.offered_value`) together with its reactive
    /// pointer-cursor binding and mount-time wake installer.
    ///
    /// The surface is split here, once, into the pieces the four canvas
    /// closures own: the draw closure owns `DrawState` behind a cell only
    /// it ever borrows, the input closure owns `InputState` outright
    /// (cell-free handlers), the IME caret query reads only the `Cell`
    /// geometry snapshot, and everything they share lives in
    /// `SurfaceShared`'s narrow burst-borrowed cells. Because the two
    /// closures never borrow the same cell and no borrow ever spans a
    /// signal write, the synchronous reentrancy that crashed the
    /// single-cell layout (input → `frame_tick` → nami → reentrant draw)
    /// is impossible by construction.
    pub fn into_canvas(self) -> (Canvas, Binding<CursorStyle>, impl Fn() + Clone + 'static) {
        let sh = SurfaceShared {
            session: self.session,
            app: self.app,
            palette: self.palette,
            frame_tick: self.frame_tick,
            content_gen: self.content_gen,
            geometry: Rc::new(Cell::new(Geometry {
                cols: self.cols,
                lines: self.lines,
                pad_x: self.pad_x,
                pad_y: self.pad_y,
                metrics: self.fonts.metrics,
            })),
            focused: Rc::new(Cell::new(self.focused)),
            preedit: Rc::new(RefCell::new(self.preedit)),
            hover_link: Rc::new(RefCell::new(self.hover_link)),
            search: Rc::new(RefCell::new(self.search)),
            hints: Rc::new(RefCell::new(self.hints)),
            keysel: Rc::new(Cell::new(self.keysel)),
            clipboard: Rc::new(RefCell::new(self.clipboard)),
            #[cfg(target_os = "linux")]
            primary: Rc::new(RefCell::new(self.primary)),
            pointer_at: Rc::new(Cell::new(self.pointer_at)),
            pointer_hidden: Rc::new(Cell::new(self.pointer_hidden)),
            typing_hidden: Rc::new(Cell::new(self.typing_hidden)),
            bell_border: Rc::new(Cell::new(self.bell_border)),
            stat_events: Rc::new(Cell::new(self.stat_events)),
            stat_keys: Rc::new(Cell::new(self.stat_keys)),
            last_key_at: Rc::new(Cell::new(self.last_key_at)),
            input_stats: self.input_stats,
            hover_cursor: self.hover_cursor,
            a11y_value: self.a11y_value,
        };
        let input_state = Rc::new(InputState {
            sh: sh.clone(),
            held_mod_codes: RefCell::new(self.held_mod_codes),
            modifiers: Cell::new(self.modifiers),
            held_button: Cell::new(self.held_button),
            selecting: Cell::new(self.selecting),
            last_click: Cell::new(self.last_click),
            scroll_accum_px: Cell::new(self.scroll_accum_px),
            suppress_key_text: Cell::new(self.suppress_key_text),
            shader_click: Cell::new(self.shader_click),
        });
        let draw_state = Rc::new(RefCell::new(DrawState {
            sh: sh.clone(),
            fonts: self.fonts,
            font_size_pt: self.font_size_pt,
            family_pref: self.family_pref,
            style_prefs: self.style_prefs,
            font_style_pref: self.font_style_pref,
            variant_style_prefs: self.variant_style_prefs,
            variation_prefs: self.variation_prefs,
            codepoint_map_pref: self.codepoint_map_pref,
            cols: self.cols,
            lines: self.lines,
            pad_x: self.pad_x,
            pad_y: self.pad_y,
            resize_at: self.resize_at,
            resize_count: self.resize_count,
            bell_at: self.bell_at,
            bell_ring_at: self.bell_ring_at,
            bell_audio_ring_at: self.bell_audio_ring_at,
            bell_audio_warn_at: self.bell_audio_warn_at,
            blink_epoch: self.blink_epoch,
            last_cursor_uniform: self.last_cursor_uniform,
            last_output_gen: self.last_output_gen.get(),
            bg_img: self.bg_img,
        }));
        let wake = Rc::new(RefCell::new(WakeState {
            wake_tx: self.wake_tx,
            wake_alive: self.wake_alive,
            wake_epoch: self.wake_epoch,
            wake_task: self.wake_task,
            frame_timer_task: None,
            terminal: std::sync::Arc::clone(&sh.session.terminal),
        }));
        let hover_cursor = sh.hover_cursor.clone();
        let frame_tick = sh.frame_tick.clone();
        let a11y_value = sh.a11y_value.clone();
        // The frame-timer pipe: renders publish the next time-driven
        // deadline; the driver task — spawned at mount alongside the wake
        // drain, where the UI executor is live — re-arms by cancellation
        // (see `spawn_frame_timer`). The publish is a plain `try_send`: no
        // executor and no borrow of draw state, so the draw path can never
        // panic or be reentered through it.
        let (frame_due_tx, frame_due_rx) = async_channel::unbounded::<FrameDeadline>();
        let frame_due_rx = Rc::new(RefCell::new(Some(frame_due_rx)));
        let install_on_mount = {
            let wake = Rc::clone(&wake);
            let sh = sh.clone();
            // Lifetime ballast: the sibling closures hold clones of both
            // state owners so teardown order matches the single-cell
            // layout this replaced. They never borrow either one.
            let ballast = (Rc::clone(&input_state), Rc::clone(&draw_state));
            move || {
                let _keep = &ballast;
                wake.borrow_mut().ensure_wake_installed(&sh);
                if let Some(rx) = frame_due_rx.borrow_mut().take() {
                    wake.borrow_mut().frame_timer_task =
                        Some(spawn_frame_timer(rx, &sh.frame_tick));
                }
            }
        };
        let caret_sh = sh.clone();
        let canvas = Canvas::new({
            let wake = Rc::clone(&wake);
            let draw_state = Rc::clone(&draw_state);
            move |cx| {
                let size = cx.size();
                let draw_cell = Rc::clone(&draw_state);
                let frame_due = frame_due_tx.clone();
                let wake = Rc::clone(&wake);
                cx.scope(size.zip(&frame_tick), move |inner_cx, &(box_size, _)| {
                    if box_size.width <= 0.0 || box_size.height <= 0.0 {
                        return;
                    }
                    let schedule = {
                        let mut draw = draw_cell.borrow_mut();
                        draw.render_canvas(inner_cx, box_size.width, box_size.height)
                    };
                    let _ = frame_due.try_send(schedule.next_frame_deadline(Instant::now()));
                    // Keep the wake pipe alive exactly as long as the
                    // recording is.
                    let _keep = &wake;
                });
            }
        })
        .offered_label(Some(Str::from_static("Terminal")))
        .offered_value(a11y_value)
        .on_input({
            let input = Rc::clone(&input_state);
            let ballast = Rc::clone(&draw_state);
            move |event| {
                let _keep = &ballast;
                input.handle_input(event);
            }
        })
        .on_ime_caret(move || caret_sh.ime_caret_rect());
        (canvas, hover_cursor, install_on_mount)
    }
}

impl SurfaceShared {
    pub(super) fn effective_cursor(&self) -> CursorStyle {
        if self.pointer_hidden.get() || self.typing_hidden.get() {
            CursorStyle::Hidden
        } else if !self.hover_link.borrow().is_empty() {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        }
    }

    pub(super) fn sync_hover_cursor(&self) {
        let cursor = self.effective_cursor();
        if self.hover_cursor.snapshot() != cursor {
            self.hover_cursor.set(cursor);
        }
    }

    pub(super) fn bump_frame(&self) {
        let next = self.frame_tick.snapshot().wrapping_add(1);
        self.frame_tick.set(next);
    }

    /// Surface-local logical position → (col, row) in viewport coords.
    pub(super) fn viewport_cell(&self, x: f64, y: f64) -> (usize, usize) {
        let geo = self.geometry.get();
        let m = geo.metrics;
        let (pad_x, pad_y) = (geo.pad_x as f64, geo.pad_y as f64);
        let (cw, ch) = (m.cell_w as f64, m.cell_h as f64);
        let col = ((x - pad_x) / cw).clamp(0.0, geo.cols.saturating_sub(1) as f64) as usize;
        let row = ((y - pad_y) / ch).clamp(0.0, geo.lines.saturating_sub(1) as f64) as usize;
        (col, row)
    }

    /// Surface-local logical position → grid `Point` (scrollback-aware).
    pub(super) fn grid_point(&self, x: f64, y: f64) -> Point {
        let (col, row) = self.viewport_cell(x, y);
        let offset = self.session.terminal.term.lock().grid().display_offset();
        viewport_to_point(offset, Point::new(row, Column(col)))
    }

    /// Which side of a cell the pointer is on (for selection anchors).
    pub(super) fn cell_side(&self, x: f64) -> Side {
        let geo = self.geometry.get();
        let m = geo.metrics;
        let pad = geo.pad_x as f64;
        let cw = m.cell_w as f64;
        let within = (x - pad).rem_euclid(cw);
        if within < cw * 0.5 {
            Side::Left
        } else {
            Side::Right
        }
    }

    /// User attention on this pane clears a 🔔 notification badge.
    pub(super) fn clear_notify_badge(&self) {
        // Bell `border`/`title`/`attention` alerts all persist until the
        // pane is re-focused or receives input (Ghostty).
        self.bell_border.set(false);
        let mut badge = self.session.notify_badge.lock().unwrap();
        if *badge {
            *badge = false;
            self.app.tab_badge(self.session.id, false);
            drop(badge);
            self.app.bell_title(self.session.id);
        }
    }
}

impl DrawState {
    /// `background-image` resolved for this frame: decodes once per config path
    /// into a semantic `ImageSource` (cached across frames and engine rebuilds),
    /// observes `ImageSource::status()` so oversized images log a config error
    /// and drop cleanly, and computes fit/repeat/position/opacity per frame.
    pub(super) fn bg_image_draw(&self, w: f32, h: f32) -> Option<crate::scene::BgPaint> {
        use crate::config::BgFit;
        let (path, opacity, fit, repeat, pos) = self.app.config(|c| {
            (
                c.background_image.clone(),
                c.background_image_opacity,
                c.background_image_fit,
                c.background_image_repeat,
                c.background_image_position,
            )
        });
        let (fx, fy) = pos.factors();
        let (fx, fy) = (fx as f32, fy as f32);
        let path = path?;
        let mut cache = self.bg_img.borrow_mut();
        if cache.0.as_deref() != Some(path.as_path()) {
            let cache_slot = Rc::downgrade(&self.bg_img);
            let tick = self.frame_tick.clone();
            let path_for_log = path.clone();
            let loaded = std::fs::read(&path)
                .ok()
                .and_then(|bytes| crate::kitty::decode_png(&bytes))
                .map(|(px, iw, ih)| {
                    let buffer = PixelBuffer::new(iw, ih, PixelFormat::Rgba8, px);
                    let source = ImageSource::new(buffer).unwrap_or_else(|e| {
                        panic!("decoded PNG {iw}x{ih} cannot form image data: {e:?}")
                    });
                    let guard = source.status().watch(move |ctx| {
                        if let ImageStatus::Refused(err) = ctx.value() {
                            log::error!(
                                "hydroterm config: background-image {} is {iw}x{ih}, exceeding the image limits ({err})",
                                path_for_log.display()
                            );
                            if let Some(slot) = cache_slot.upgrade() {
                                slot.borrow_mut().1 = None;
                            }
                            tick.set(tick.snapshot().wrapping_add(1));
                        }
                    });
                    (source, iw, ih, Box::new(guard) as Box<dyn std::any::Any>)
                });
            *cache = (Some(path), loaded);
        }
        if let Some((ref source, iw, ih, _)) = cache.1
            && let ImageStatus::Refused(err) = source.status().snapshot()
        {
            let p = cache.0.as_ref().expect("cached path present");
            log::error!(
                "hydroterm config: background-image {} is {iw}x{ih}, exceeding the image limits ({err})",
                p.display()
            );
            cache.1 = None;
            return None;
        }
        let (ref source, iw, ih, _) = *cache.1.as_ref()?;
        let source = source.clone();
        let (iw, ih) = (iw as f32, ih as f32);
        let ext = if repeat { Extend::Repeat } else { Extend::Pad };
        let transform = match fit {
            BgFit::Stretch => Affine2::scale(w / iw, h / ih),
            BgFit::None => Affine2::translate((w - iw) * fx, (h - ih) * fy),
            BgFit::Contain | BgFit::Cover => {
                let s = if matches!(fit, BgFit::Contain) {
                    (w / iw).min(h / ih)
                } else {
                    (w / iw).max(h / ih)
                };
                Affine2::new(s, 0.0, 0.0, s, (w - iw * s) * fx, (h - ih * s) * fy)
            }
        };
        Some(crate::scene::BgPaint {
            image: source,
            transform,
            extend: ext,
            opacity,
        })
    }

    /// Drain events pushed by the parser thread since last frame.
    pub(super) fn drain_events(&mut self) {
        // Palette-queued actions share the key-chord dispatch path.
        let queued: Vec<TermAction> = self
            .session
            .pending_actions
            .borrow_mut()
            .drain(..)
            .collect();
        for action in queued {
            self.do_action(action);
        }
        let events: Vec<TermEvent> = {
            let rx = self.session.terminal.events.lock().unwrap();
            rx.try_iter().collect()
        };
        for event in events {
            match event {
                TermEvent::Title(title) => {
                    let t = match title.is_empty() {
                        true => Str::from("hydroterm"),
                        false => Str::from(title),
                    };
                    *self.session.base_title.lock().unwrap() = t.clone();
                    // Armed 🔔 badge: `set_session_title` re-applies the
                    // window-title prefix itself; session/tab titles stay
                    // clean (the chip shows the badge, not the prefix).
                    self.app.set_session_title(self.session.id, t);
                }
                TermEvent::ClipboardStore(_ty, text) => {
                    // `osc52-write` (Ghostty clipboard-write): deny drops
                    // program-initiated writes; `clipboard-write-limit-bytes`
                    // discards an over-limit write whole (kitty EFBIG
                    // semantics — never a partial clipboard).
                    let (allowed, limit) = self
                        .app
                        .config(|c| (c.osc52_write, c.clipboard_write_limit));
                    if allowed
                        && text.len() <= limit
                        && let Some(clip) = self.clipboard.borrow_mut().as_mut()
                        && let Err(e) = clip.set_text(&text)
                    {
                        log::warn!(bytes = text.len(), error = %e, "clipboard write failed");
                    }
                }
                TermEvent::ClipboardLoad(_ty, fmt) => {
                    // `clipboard-read` (Ghostty): ask waits on the snackbar
                    // Allow/Enter; deny answers empty so a program can't
                    // slurp the clipboard silently.
                    match self.app.config(|c| c.clipboard_read) {
                        crate::config::ClipboardRead::Allow => {
                            let text = self.clipboard_text();
                            self.write(fmt(&text).into_bytes());
                        }
                        crate::config::ClipboardRead::Ask => {
                            *self.session.pending_clipboard_fmt.borrow_mut() = Some(fmt);
                            self.session.pending_clipboard_read.set(true);
                        }
                        crate::config::ClipboardRead::Deny => {
                            self.write(fmt("").into_bytes());
                        }
                    }
                }
                TermEvent::ColorRequest(index, fmt) => {
                    let rgb = self.palette.borrow().at(index);
                    let reply = fmt(rgb);
                    match self.app.config(|c| c.osc_color_report_format) {
                        crate::config::OscColorReportFormat::None => {}
                        crate::config::OscColorReportFormat::Bits8 => {
                            self.write(color_reply_8bit(&reply).into_bytes());
                        }
                        crate::config::OscColorReportFormat::Bits16 => {
                            self.write(reply.into_bytes());
                        }
                    }
                }
                TermEvent::TextAreaSizeRequest(fmt) => {
                    let ws = WindowSize {
                        num_lines: self.lines,
                        num_cols: self.cols,
                        cell_width: self.fonts.metrics.cell_w as u16,
                        cell_height: self.fonts.metrics.cell_h as u16,
                    };
                    self.write(fmt(ws).into_bytes());
                }
                TermEvent::Bell => {
                    if self.app.config(|c| c.visual_bell) {
                        self.bell_at = Some(Instant::now());
                    }
                    if self.app.config(|c| c.audible_bell) {
                        ring_bell(&mut self.bell_ring_at);
                    }
                    if self.app.config(|c| c.bell_audio) {
                        let (path, vol) = self
                            .app
                            .config(|c| (c.bell_audio_path.clone(), c.bell_audio_volume));
                        let dir = self
                            .app
                            .cfg
                            .borrow()
                            .path
                            .parent()
                            .map(|p| p.to_path_buf())
                            .unwrap_or_default();
                        play_bell_audio(
                            path.as_deref(),
                            vol,
                            &mut self.bell_audio_ring_at,
                            &mut self.bell_audio_warn_at,
                            &dir,
                        );
                    }
                    // `bell-features` `attention`/`title` — each is an
                    // attention alert cleared by `clear_notify_badge`.
                    // Ghostty's `attention` also raises the WM urgency
                    // hint; no waterui/hydrolysis surface reaches
                    // `request_user_attention` — water-rs/waterui#1268,
                    // unimplemented rather than faked.
                    let attention = self.app.config(|c| c.bell_attention);
                    let title = self.app.config(|c| c.bell_title);
                    if attention || title {
                        *self.session.notify_badge.lock().unwrap() = true;
                    }
                    if attention {
                        self.app.tab_badge(self.session.id, true);
                        // Ghostty's `attention` also raises the WM
                        // urgency hint — `Window::attention` reaches
                        // `request_user_attention` (runner clears it
                        // on focus). water-rs/waterui#1268, now wired.
                        self.app.attention.set(Some(UserAttention::Informational));
                    }
                    // `bell-features` `border` — a ring around the pane
                    // until it's re-focused or receives input (Ghostty).
                    if self.app.config(|c| c.bell_border) {
                        self.bell_border.set(true);
                    }
                    // `bell-features` `title` — prepend 🔔 to the
                    // WINDOW title only; the tab chip's mark is the
                    // badge (one attention indicator per surface).
                    if title {
                        self.app.bell_title(self.session.id);
                    }
                }
                TermEvent::ChildExit(code) => {
                    *self.session.child_exit.lock().unwrap() =
                        Some((code, self.session.spawned_at.elapsed()));
                    self.session.exited.set(true);
                }
                TermEvent::Exit => {
                    // `wait-after-command`: a `command`/`-e` child keeps
                    // its last frame mounted after exit; the pane only
                    // goes away via an explicit close (Ghostty). Otherwise
                    // the exit closes just this pane — `close_tab` takes a
                    // tab id, not a session id, so route via close_pane
                    // (which removes one split leaf or the whole tab).
                    // `abnormal-command-exit-runtime`: a child that dies
                    // with a non-zero code within N ms of spawn is
                    // abnormal — hold the surface and show the notice
                    // card instead of closing silently (Ghostty).
                    let hold =
                        self.session.ran_command && self.app.config(|c| c.wait_after_command);
                    let abnormal_ms = self.app.config(|c| c.abnormal_command_exit_runtime);
                    let abnormal = abnormal_ms > 0
                        && self.session.child_exit.lock().unwrap().is_some_and(
                            |(code, elapsed)| {
                                code.is_some_and(|c| c != 0)
                                    && elapsed.as_millis() <= abnormal_ms as u128
                            },
                        );
                    if hold || abnormal {
                        self.session.exited.set(true);
                        if abnormal {
                            let info = *self.session.child_exit.lock().unwrap();
                            let msg = match info {
                                Some((Some(code), elapsed)) => format!(
                                    "process exited abnormally (code {code}) after {:.1}s",
                                    elapsed.as_secs_f64()
                                ),
                                _ => "process exited abnormally".to_string(),
                            };
                            self.session.abnormal_notice.set(Some(Str::from(msg)));
                        }
                    } else {
                        self.app.close_pane(self.session.id);
                    }
                }
                TermEvent::Apc(payload, line, col) => {
                    self.handle_apc(&payload, line, col);
                }
                TermEvent::WindowResizeRequest { rows, cols } => {
                    self.vt_window_resize(rows, cols);
                }
                TermEvent::Tap(tap) => match tap {
                    // Marks + the redraw mode are recorded on the reader
                    // thread where the cursor still sits at the mark.
                    TapEvent::PromptStart
                    | TapEvent::PromptSecondary
                    | TapEvent::ShellRedraw(_) => {}
                    TapEvent::Cwd(path) => {
                        *self.session.cwd.lock().unwrap() = Some(path);
                    }
                    TapEvent::PromptEnd | TapEvent::CommandStart => {}
                    TapEvent::CommandEnd(_code) => {
                        // `notify-on-command-finish`: the OSC 133 C→D
                        // elapsed time decides — shorter commands stay
                        // quiet (`-after`, default 5s).
                        let (when, after) = self.app.config(|c| {
                            (c.notify_on_command_finish, c.notify_on_command_finish_after)
                        });
                        let elapsed = self
                            .session
                            .terminal
                            .command_started_at
                            .lock()
                            .unwrap()
                            .map(|t| t.elapsed().as_secs_f64());
                        let long_enough = elapsed.is_some_and(|e| e >= after);
                        let unfocused = self
                            .app
                            .focused_session()
                            .is_none_or(|s| s.id != self.session.id);
                        let fire = long_enough
                            && match when {
                                crate::config::NotifyWhen::Always => true,
                                crate::config::NotifyWhen::Unfocused => unfocused,
                                crate::config::NotifyWhen::No => false,
                            };
                        if fire {
                            // `notify-on-command-finish-action`:
                            // `bell` (default) = the bell features,
                            // `notify` = the freedesktop hop.
                            let (do_bell, do_notify) = self.app.config(|c| {
                                (
                                    c.notify_on_command_finish_bell,
                                    c.notify_on_command_finish_notify,
                                )
                            });
                            if do_bell {
                                if self.app.config(|c| c.visual_bell) {
                                    self.bell_at = Some(Instant::now());
                                }
                                if self.app.config(|c| c.bell_attention) {
                                    *self.session.notify_badge.lock().unwrap() = true;
                                    self.app.tab_badge(self.session.id, true);
                                    self.app.attention.set(Some(UserAttention::Informational));
                                }
                                if self.app.config(|c| c.bell_border) {
                                    self.bell_border.set(true);
                                }
                                if self.app.config(|c| c.bell_title) {
                                    self.app.set_session_title(
                                        self.session.id,
                                        Str::from("\u{1f514} Command finished"),
                                    );
                                }
                            }
                            if do_notify {
                                notify_desktop("hydroterm", "Command finished");
                            }
                        }
                    }
                    TapEvent::Notify(title, body) => {
                        // Bell flash + title badge; `desktop-notifications`
                        // gates only the freedesktop notify-send hop.
                        if self.app.config(|c| c.visual_bell) {
                            self.bell_at = Some(Instant::now());
                        }
                        // `desktop-notifications` gates only the
                        // freedesktop notify-send hop (Ghostty); the
                        // in-app badges below still apply.
                        if self.app.config(|c| c.desktop_notifications) {
                            notify_desktop(&title, &body);
                        }
                        if self.app.config(|c| c.bell_attention) {
                            *self.session.notify_badge.lock().unwrap() = true;
                            self.app.tab_badge(self.session.id, true);
                            self.app.attention.set(Some(UserAttention::Informational));
                        }
                        if self.app.config(|c| c.bell_border) {
                            self.bell_border.set(true);
                        }
                        if self.app.config(|c| c.bell_title) {
                            let text = if title.is_empty() {
                                body
                            } else {
                                format!("{title}: {body}")
                            };
                            self.app.set_session_title(
                                self.session.id,
                                Str::from(format!("\u{1f514} {text}")),
                            );
                        }
                    }
                    TapEvent::Progress(p) => {
                        // `progress-style = false` makes OSC 9;4 a
                        // silent no-op (Ghostty).
                        if self.app.config(|c| c.progress_style) {
                            self.session.progress.set(p);
                        }
                    }
                    TapEvent::Apc(_payload) => {}
                },
            }
        }
    }

    /// kitty graphics: parse + store + reply `\x1b_Gi=<id>;<status>\x1b\\`.
    pub(super) fn handle_apc(&mut self, payload: &[u8], line: i64, col: usize) {
        let Some(cmd) = crate::kitty::parse(payload) else {
            return;
        };
        let quiet = cmd.quiet();
        let limit = self.app.config(|c| c.image_storage_limit);
        let (id, status) = self
            .session
            .kitty
            .borrow_mut()
            .handle(cmd, line, col, limit);
        if !quiet {
            self.write(format!("\x1b_Gi={id};{status}\x1b\\").into_bytes());
        }
    }

    /// Re-measure fonts when size or family changes (hot reload).
    pub(super) fn sync_fonts(&mut self) {
        let pref = self.session.font_family.snapshot().to_string();
        if pref != self.family_pref {
            self.family_pref = pref.clone();
            self.fonts.reload_family(&pref);
        }
        let style_prefs = self.app.config(|c| {
            (
                c.font_family_bold.clone(),
                c.font_family_italic.clone(),
                c.font_family_bold_italic.clone(),
            )
        });
        if style_prefs != self.style_prefs {
            self.fonts
                .set_style_families(&style_prefs.0, &style_prefs.1, &style_prefs.2);
            self.style_prefs = style_prefs;
        }
        let font_style_pref = self.app.config(|c| c.font_style.clone());
        if font_style_pref != self.font_style_pref {
            self.fonts.set_font_style(&font_style_pref);
            self.font_style_pref = font_style_pref;
        }
        let variant_style_prefs = self.app.config(|c| {
            (
                c.font_style_bold.clone(),
                c.font_style_italic.clone(),
                c.font_style_bold_italic.clone(),
            )
        });
        if variant_style_prefs != self.variant_style_prefs {
            self.fonts.set_variant_styles(
                &variant_style_prefs.0,
                &variant_style_prefs.1,
                &variant_style_prefs.2,
            );
            self.variant_style_prefs = variant_style_prefs;
        }
        let variation_prefs = self.app.config(|c| {
            [
                c.font_variation.clone(),
                c.font_variation_bold.clone(),
                c.font_variation_italic.clone(),
                c.font_variation_bold_italic.clone(),
            ]
        });
        if variation_prefs != self.variation_prefs {
            self.fonts.set_variations(&variation_prefs);
            self.variation_prefs = variation_prefs;
        }
        let codepoint_map_pref = self.app.config(|c| c.font_codepoint_map.clone());
        if codepoint_map_pref != self.codepoint_map_pref {
            self.fonts.set_codepoint_map(&codepoint_map_pref);
            self.codepoint_map_pref = codepoint_map_pref;
        }
        let want = self.session.font_size.snapshot();
        if (want - self.font_size_pt).abs() > f32::EPSILON {
            self.font_size_pt = want;
            self.fonts.resize(want);
        }
        let (aw, ah, ab) = self.app.config(|c| {
            (
                c.cell_width_adjust,
                c.cell_height_adjust,
                c.font_baseline_adjust,
            )
        });
        self.fonts.set_cell_adjust(aw, ah);
        self.fonts.set_baseline_adjust(ab);
        self.fonts
            .set_features(&self.app.config(|c| c.font_features.clone()));
    }

    /// Recompute the grid from the logical frame size and propagate resizes.
    pub(super) fn sync_size(&mut self, width: f32, height: f32) {
        let m = self.fonts.metrics;
        self.session.cell_px.set((m.cell_w, m.cell_h));
        // `window-step-resize` — the window's resize-increments hint
        // tracks the laid-out cell (last writer wins; surfaces in a
        // window share font config).
        self.app.cell_size.set(UiSize::new(m.cell_w, m.cell_h));
        // `window-padding-x`/`window-padding-y` live inside the surface's
        // own frame (with the internal `PADDING` margin) so the scene's
        // `window-padding-color` extension can paint them contiguously.
        let (wpx, wpy) = self
            .app
            .config(|c| (c.window_padding_x, c.window_padding_y));
        let pad_x = PADDING + wpx;
        let pad_y = PADDING + wpy;
        let cols = ((width - pad_x * 2.0) / m.cell_w).floor().max(2.0) as u16;
        let lines = ((height - pad_y * 2.0) / m.cell_h).floor().max(1.0) as u16;
        // Degenerate frames (window unmapped/collapsed) must not shrink the
        // PTY — a 1-line winsize breaks apps that read TIOCGWINSZ at start.
        // `window-padding-balance`: split the leftover frame space evenly
        // between the two edges; off, it sits on the right/bottom.
        if self.app.config(|c| c.window_padding_balance) {
            let rem_x = (width - pad_x * 2.0 - f32::from(cols) * m.cell_w).max(0.0);
            let rem_y = (height - pad_y * 2.0 - f32::from(lines) * m.cell_h).max(0.0);
            // Integer pads keep every cell edge on a device-pixel boundary;
            // a fractional offset AA-blends each row/column shared edge.
            self.pad_x = pad_x + (rem_x / 2.0).round();
            self.pad_y = pad_y + (rem_y / 2.0).round();
        } else {
            self.pad_x = pad_x;
            self.pad_y = pad_y;
        }
        if cols > 2 && lines > 1 {
            // A deferred session spawns its PTY here, at the laid-out
            // grid size — the shell is born at the real winsize, so the
            // launch surface never resizes (and never prompt-clears).
            self.session
                .terminal
                .ensure_started(cols, lines, (m.cell_w as u16, m.cell_h as u16));
            if cols != self.cols || lines != self.lines {
                self.cols = cols;
                self.lines = lines;
                self.session
                    .terminal
                    .resize(cols, lines, (m.cell_w as u16, m.cell_h as u16));
                // `resize-overlay`: show the new grid size for a beat after
                // the last change — the Instant decays inside build_scene,
                // same pattern as the bell flash. `after-first` skips this
                // surface's very first resize (its initial layout).
                self.resize_count += 1;
                let show = match self.app.config(|c| c.resize_overlay) {
                    crate::config::ResizeOverlay::Always => true,
                    crate::config::ResizeOverlay::AfterFirst => self.resize_count > 1,
                    crate::config::ResizeOverlay::Never => false,
                };
                if show {
                    self.resize_at = Some(Instant::now());
                    self.session
                        .resize_label
                        .set(Some(Str::from(format!("{cols}\u{00d7}{lines}"))));
                }
            }
        }
        self.geometry.set(Geometry {
            cols: self.cols,
            lines: self.lines,
            pad_x: self.pad_x,
            pad_y: self.pad_y,
            metrics: self.fonts.metrics,
        });
    }

    /// Returns true when the key changed scene or UI state and needs a
    /// frame now (overlay/edit/action paths); a key that only writes bytes
    /// to the PTY returns false — its visible effect is the echoed output,
    /// which the wake pipe draws on arrival.
    /// `vt-window-resize-allowed` — a program's `CSI 8 ; rows ; cols t`
    /// asked for a window resize (raw-scanned; vte drops op 8).
    /// Ghostty constraints: ignored when the terminal is in a split,
    /// the window has multiple tabs, it is the quick terminal, or the
    /// window is fullscreen/maximized; clamped to ≥ 40×10 cells.
    pub(super) fn vt_window_resize(&mut self, rows: u16, cols: u16) {
        if self.app.is_quick_app()
            || self.app.all_sessions().len() != 1
            || !matches!(self.app.window_state.snapshot(), WindowState::Normal)
        {
            return;
        }
        let Some(frame) = self.app.window_frame.borrow().clone() else {
            return;
        };
        let m = self.fonts.metrics;
        let (pad_x, pad_y) = self
            .app
            .config(|c| (c.window_padding_x.max(0.0), c.window_padding_y.max(0.0)));
        // The strip counts toward the window frame when it is showing.
        let strip_visible =
            self.app.tab_bar_forced.snapshot().unwrap_or_else(|| {
                self.app.tab_count.snapshot() >= self.app.tab_bar_min.snapshot()
            });
        let strip = if strip_visible {
            crate::app::tab_strip_height()
        } else {
            0.0
        };
        // 0 keeps the current dimension (xterm); ≥40×10 cells is the
        // Ghostty floor.
        let cur = frame.snapshot();
        let want_cols = if cols == 0 {
            ((cur.size().width - pad_x * 2.0) / m.cell_w)
                .round()
                .max(1.0) as u16
        } else {
            cols.max(40)
        };
        let want_rows = if rows == 0 {
            ((cur.size().height - pad_y * 2.0 - strip) / m.cell_h)
                .round()
                .max(1.0) as u16
        } else {
            rows.max(10)
        };
        // Ghostty clamps the request to the monitor; the platform does
        // the same on every frame write (hydrolysis frame clamp), so the
        // cell counts go through as-is.
        let size = UiSize::new(
            want_cols as f32 * m.cell_w + pad_x * 2.0,
            want_rows as f32 * m.cell_h + pad_y * 2.0 + strip,
        );
        frame.set(UiRect::new(cur.origin(), size));
    }

    /// Record the terminal's drawing into the canvas's `Cx`, using the
    /// already sampled blink visibility for this frame.
    pub(super) fn build(&mut self, cx: &mut Cx, width: f32, height: f32, blink_on: bool) {
        // `scroll-to-bottom = output` — new program output while
        // scrolled snaps the viewport to the live edge before the
        // frame's grid read (Ghostty; the reference documents the
        // `output` item but has not wired it).
        let output_gen = self.sh.content_gen.get();
        if output_gen != self.last_output_gen {
            self.last_output_gen = output_gen;
            if self.sh.app.config(|c| c.scroll_bottom_output) {
                self.snap_viewport_to_bottom();
            }
        }
        {
            // Grid fingerprint for the frame — the open search re-runs
            // when reflow (resize/font zoom) or new output moved its
            // matches. The surface's mouse-reporting flag follows the
            // same grid state so the context menu yields to DECSET
            // 1000/1002/1006 programs.
            let term = self.sh.session.terminal.term.lock();
            let grid = term.grid();
            let stamp = (
                grid.columns(),
                grid.history_size(),
                grid.screen_lines(),
                self.sh.content_gen.get(),
            );
            // `toggle_mouse_reporting`: while suppressed, the context
            // menu and local pointer behavior come back (the program
            // still holds its modes; we simply stop forwarding).
            let reporting = term.mode().intersects(TermMode::MOUSE_MODE)
                && !self.sh.session.mouse_reporting_off.get();
            // `inspector`: re-report the cursor cell's attributes on
            // every rendered frame — the chip follows edits and cursor
            // moves with no separate refresh path.
            if self.sh.session.inspector_open.snapshot() {
                let cell = &grid[grid.cursor.point];
                let color = |c: &AnsiColor| match c {
                    AnsiColor::Spec(rgb) => {
                        format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b)
                    }
                    AnsiColor::Indexed(i) => format!("idx {i}"),
                    AnsiColor::Named(n) => format!("{n:?}"),
                };
                // Internal bits (PROMPT_MARK) are hidden — the chip
                // reports only the upstream flag vocabulary.
                let visible = cell.flags.intersection(Flags::all());
                let flags = if visible.is_empty() {
                    "none".to_string()
                } else {
                    let flags = format!("{visible:?}");
                    flags
                        .strip_prefix("Flags(")
                        .and_then(|f| f.strip_suffix(')'))
                        .unwrap_or(&flags)
                        .to_string()
                };
                let link = cell
                    .hyperlink()
                    .map(|h| h.uri().to_string())
                    .unwrap_or_else(|| "none".into());
                self.sh.session.inspector_label.set_from(format!(
                    "U+{:04X} '{}'  fg {}  bg {}  flags {flags}  link {link}",
                    cell.c as u32,
                    cell.c,
                    color(&cell.fg),
                    color(&cell.bg),
                ));
            }
            drop(term);
            if self.sh.session.mouse_reporting.snapshot() != reporting {
                self.sh.session.mouse_reporting.set(reporting);
            }
            if self
                .sh
                .search
                .borrow()
                .as_ref()
                .is_some_and(|s| s.stamp != stamp)
            {
                self.run_search(false);
            }
        }
        let search_guard = self.sh.search.borrow();
        let matches_view: Vec<(usize, usize, usize)> = search_guard
            .as_ref()
            .map(|s| {
                let offset = self.sh.session.terminal.term.lock().grid().display_offset() as i32;
                s.matches
                    .iter()
                    .flatten()
                    .map(|&(c0, c1, line)| (c0, c1, (line + offset) as usize))
                    .filter(|&(_, _, r)| r < self.lines as usize)
                    .collect()
            })
            .unwrap_or_default();
        let active: Vec<(usize, usize, usize)> = search_guard
            .as_ref()
            .and_then(|s| s.matches.get(s.active))
            .map(|segs| {
                let offset = self.sh.session.terminal.term.lock().grid().display_offset() as i32;
                segs.iter()
                    .map(|&(c0, c1, line)| (c0, c1, (line + offset) as usize))
                    .filter(|&(_, _, r)| r < self.lines as usize)
                    .collect()
            })
            .unwrap_or_default();
        drop(search_guard);
        let preedit = self.sh.preedit.borrow().clone();

        let term = self.sh.session.terminal.term.lock();
        let grid = term.grid();
        let scroll = ScrollInfo {
            display_offset: grid.display_offset(),
            history_size: grid.history_size(),
            screen_lines: grid.screen_lines(),
        };
        let palette = self.sh.palette.borrow();
        let bell_alpha = bell_flash_alpha(self.bell_at, Instant::now());

        let (hint_spans, hint_digits): (Vec<HintSpan>, String) = {
            let hints = self.sh.hints.borrow();
            hints.as_ref().map_or_else(
                || (Vec::new(), String::new()),
                |h| (h.spans.clone(), h.digits.clone()),
            )
        };
        let focused = self.sh.focused.get();
        let cursor_invert_fg_bg = self.sh.app.config(|c| c.cursor_invert_fg_bg);
        let bg_opacity = self.sh.app.background_opacity.snapshot();
        let bg_image = self.bg_image_draw(width, height);
        let hover_link = self.sh.hover_link.borrow().clone();
        let mut ctx = DrawContext {
            palette: &palette,
            fonts: &mut self.fonts,
            width,
            height,
            blink_on,
            focused,
            cursor_invert_fg_bg,
            cursor_color: self.sh.app.config(|c| c.cursor_color),
            cursor_text: self.sh.app.config(|c| c.cursor_text),
            cursor_opacity: self.sh.app.config(|c| c.cursor_opacity),
            preedit,
            scroll,
            search_matches: &matches_view,
            search_active: &active,
            search_colors: self.sh.app.config(|c| crate::scene::SearchColors {
                foreground: c.search_foreground,
                background: c.search_background,
                selected_foreground: c.search_selected_foreground,
                selected_background: c.search_selected_background,
            }),
            bell_flash: bell_alpha,
            bell_border: self.sh.bell_border.get(),
            bg_opacity,
            cell_bg_opacity: self
                .sh
                .app
                .config(|c| crate::config::cell_bg_alpha(c.background_opacity_cells, bg_opacity)),
            pad_mode: self.sh.app.config(|c| c.window_padding_color),
            hints: &hint_spans,
            hint_digits: &hint_digits,
            pad_x: self.pad_x,
            pad_y: self.pad_y,
            font_synthetic_bold: self
                .sh
                .app
                .config(|c| c.font_synthetic.unwrap_or((true, true)).0),
            font_synthetic_italic: self
                .sh
                .app
                .config(|c| c.font_synthetic.unwrap_or((true, true)).1),
            bell_color: self.sh.app.config(|c| c.visual_bell_color),
            // `font-thicken` × `font-thicken-strength` (0-255, 0 =
            // lightest): overdraw offset in px, 0.0 disables.
            font_thicken: self.sh.app.config(|c| {
                if c.font_thicken {
                    0.15 + 0.45 * f32::from(c.font_thicken_strength) / 255.0
                } else {
                    0.0
                }
            }),
            bold_color: self.sh.app.config(|c| c.bold_color),
            shaping_break_cursor: self.sh.app.config(|c| c.font_shaping_break),
            cursor_blink: self.sh.app.config(|c| c.cursor_blink),
            faint_opacity: self.sh.app.config(|c| c.faint_opacity),
            min_contrast: self.sh.app.config(|c| c.minimum_contrast),
            selection_invert: self.sh.app.config(|c| c.selection_invert),
            hover_link: &hover_link,
            bg_image,
            unfocused_fill: self.sh.app.config(|c| c.unfocused_split_fill),
            link_osc8: self.sh.app.config(|c| c.link_osc8),
            progress: self.sh.session.progress.snapshot(),
            cursor_thickness: self.sh.app.config(|c| {
                if c.adjust_cursor_thickness == 0 {
                    1.0
                } else {
                    c.adjust_cursor_thickness as f32 / 100.0
                }
            }),
            cursor_height: self.sh.app.config(|c| {
                if c.adjust_cursor_height == 0 {
                    1.0
                } else {
                    c.adjust_cursor_height as f32 / 100.0
                }
            }),
            underline_adjust: self.sh.app.config(|c| {
                (
                    c.adjust_underline_position as f32,
                    if c.adjust_underline_thickness == 0 {
                        1.0
                    } else {
                        c.adjust_underline_thickness as f32 / 100.0
                    },
                )
            }),
            strikethrough_adjust: self.sh.app.config(|c| {
                (
                    c.adjust_strikethrough_position as f32,
                    if c.adjust_strikethrough_thickness == 0 {
                        1.0
                    } else {
                        c.adjust_strikethrough_thickness as f32 / 100.0
                    },
                )
            }),
        };
        let top = scroll.history_size as i64 - scroll.display_offset as i64;
        let m = ctx.fonts.metrics;
        let (pad, pad_y) = (self.pad_x, self.pad_y);
        let dropped = RefCell::new(Vec::<u32>::new());
        let mut status_guards: Vec<Box<dyn std::any::Any>> = Vec::new();
        let session_for_drop = Rc::clone(&self.sh.session);
        let tick_for_drop = self.sh.frame_tick.clone();
        let mut draw_img = |target_cx: &mut Cx, img: &crate::kitty::KittyImage| {
            let row = img.line - top;
            let rows = if img.rows > 0 {
                img.rows as i64
            } else {
                (img.px_h as f32 / m.cell_h).ceil() as i64
            };
            if row + rows < 0 || row >= self.lines as i64 {
                return;
            }
            if let ImageStatus::Refused(err) = img.data.source().status().snapshot() {
                log::warn!(
                    "kitty image {} {}x{} exceeds the image limits ({err}); dropping the placement",
                    img.id,
                    img.px_w,
                    img.px_h
                );
                dropped.borrow_mut().push(img.id);
                return;
            }
            let x = pad + img.col as f32 * m.cell_w;
            let y = pad_y + row as f32 * m.cell_h;
            let w = if img.cols > 0 {
                img.cols as f32 * m.cell_w
            } else {
                img.px_w as f32
            };
            let h = if img.rows > 0 {
                img.rows as f32 * m.cell_h
            } else {
                img.px_h as f32
            };
            let img_id = img.id;
            let (px_w, px_h) = (img.px_w, img.px_h);
            let session_ref = Rc::downgrade(&session_for_drop);
            let tick_ref = tick_for_drop.clone();
            let guard = img.data.source().status().watch(move |status_ctx| {
                if let ImageStatus::Refused(err) = status_ctx.value() {
                    log::warn!(
                        "kitty image {img_id} {px_w}x{px_h} exceeds the image limits ({err}); dropping the placement"
                    );
                    if let Some(sess) = session_ref.upgrade() {
                        sess.kitty.borrow_mut().images.retain(|i| i.id != img_id);
                    }
                    tick_ref.set(tick_ref.snapshot().wrapping_add(1));
                }
            });
            status_guards.push(Box::new(guard));
            target_cx.image(
                img.data.source().clone(),
                UiRect::new(UiPoint::new(x, y), UiSize::new(w, h)),
            );
        };
        let images = self.sh.session.kitty.borrow();
        let (_, cursor_uniform) = scene::draw_term(cx, &term, &mut ctx, &mut |r| {
            for img in images.images.iter().filter(|i| i.z < 0) {
                draw_img(r, img);
            }
        });
        for img in images.images.iter().filter(|i| i.z >= 0) {
            draw_img(cx, img);
        }
        if !status_guards.is_empty() {
            cx.keep(status_guards);
        }
        let dropped = dropped.take();
        drop(images);
        if !dropped.is_empty() {
            self.sh
                .session
                .kitty
                .borrow_mut()
                .images
                .retain(|i| !dropped.contains(&i.id));
        }
        self.last_cursor_uniform = cursor_uniform;
        self.sh
            .session
            .note_shader_cursor(cursor_uniform, width, height);
    }

    /// Record one terminal frame into `cx` at `(width, height)`, returning
    /// the cadence at which time-driven animation needs the next `Cx::time()`
    /// tick: every tick for bell/resize/search animation, or only the blink
    /// phase transition after the one this frame rendered.
    pub fn render_canvas(&mut self, cx: &mut Cx, width: f32, height: f32) -> FrameSchedule {
        let draw_start = Instant::now();
        if std::env::var_os("HYDRO_SNIFF").is_some() {
            log::debug!(
                target: "hydroterm::sniff",
                session = self.session.id,
                width,
                height,
                "canvas render"
            );
        }
        self.app.poll_config();
        self.drain_events();
        if self.app.config(|c| {
            matches!(
                c.grapheme_width_method,
                crate::config::GraphemeWidthMethod::Unicode
            )
        }) {
            crate::terminal::fixup_graphemes(&mut self.session.terminal.term.lock());
        }
        self.sync_search();
        self.sync_fonts();
        self.sync_size(width, height);
        if std::env::var_os("HYDRO_SNIFF").is_some() {
            let term = self.session.terminal.term.lock();
            let g = term.grid();
            let mut rows = String::new();
            for i in 0..g.screen_lines() {
                let mut s = String::new();
                for c in 0..g.columns() {
                    s.push(
                        g[alacritty_terminal::index::Line(i as i32)]
                            [alacritty_terminal::index::Column(c)]
                        .c,
                    );
                }
                rows.push('|');
                rows.push_str(s.trim_end());
                rows.push('|');
            }
            log::debug!(
                target: "hydroterm::sniff",
                ms = crate::terminal::sniff_ms(),
                session = self.session.id,
                off = g.display_offset(),
                hist = g.history_size(),
                cur = ?g.cursor.point,
                rows = %rows,
                "grid"
            );
        }
        self.session.pane_px.set((width, height));

        let cursor_blinking = self
            .app
            .config(|c| c.cursor_blink)
            .unwrap_or_else(|| self.session.terminal.term.lock().cursor_style().blinking);
        let bell_live = self
            .bell_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs_f32(BELL_FLASH_SECS));
        let resize_ms = self.app.config(|c| c.resize_overlay_ms);
        let resize_live = self
            .resize_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(resize_ms));
        if !resize_live && self.resize_at.is_some() {
            self.resize_at = None;
            self.session.resize_label.set(None);
        }

        let blink_phase = blink_phase_at(self.blink_epoch, Instant::now());
        self.build(cx, width, height, blink_on_phase(blink_phase));
        self.sync_a11y_value();

        if self.input_stats {
            let keys = self.stat_keys.take();
            let events = self.stat_events.take();
            let ms = draw_start.elapsed().as_secs_f64() * 1000.0;
            log::debug!(
                target: "hydroterm::stats",
                keys,
                events,
                draw_ms = ms,
                "istats draw"
            );
        }

        FrameSchedule {
            continuous_animation: bell_live || resize_live || self.search.borrow().is_some(),
            blink: cursor_blinking.then_some(BlinkSchedule {
                epoch: self.blink_epoch,
                rendered_phase: blink_phase,
            }),
        }
    }

    pub(super) fn sync_a11y_value(&self) {
        let next = self.accessibility_value_text().map(Str::from);
        if self.a11y_value.snapshot() != next {
            self.a11y_value.set(next);
        }
    }

    pub(super) fn accessibility_value_text(&self) -> Option<String> {
        let term = self.session.terminal.term.lock();
        let grid = term.grid();
        let bottom = grid.screen_lines() as i32 - 1;
        let start = bottom.saturating_sub(5).max(-(grid.history_size() as i32));
        Some(term.bounds_to_string(
            Point::new(Line(start), Column(0)),
            Point::new(Line(bottom), grid.last_column()),
        ))
    }
}

impl InputState {
    // -- input handlers ------------------------------------------------------

    pub(super) fn on_focus(&self, gained: bool) {
        self.focused.set(gained);
        self.session.set_shader_focused(gained);
        // Last-focused pane ⇒ its window is the menu-bar's dispatch
        // target (frontmost approximation: focus moves with clicks and
        // window activation).
        #[cfg(target_os = "macos")]
        if gained {
            self.app.mark_frontmost();
        }
        if !gained {
            self.held_mod_codes.borrow_mut().clear();
        }
        if gained {
            self.app.focus_pane(self.session.id);
        } else if self.app.is_quick_app() && self.app.config(|c| c.quick_terminal_autohide) {
            // `quick-terminal-autohide`: the drop-down's surface losing
            // window focus closes the window (Ghostty). This runs at
            // Focus(false), so the closed state takes effect only when
            // focus actually leaves — not while the window is fading out.
            self.app.close_quick();
        }
        let mode = *self.session.terminal.term.lock().mode();
        if mode.contains(TermMode::FOCUS_IN_OUT) {
            self.write(if gained {
                b"\x1b[I".to_vec()
            } else {
                b"\x1b[O".to_vec()
            });
        }
    }
}
