//! PTY + terminal emulation: alacritty_terminal's `Term` driven by
//! hydroterm's own reader thread (replacing the crate's `EventLoop`, whose
//! `pty_read` never let us interleave `&mut Term` work between parser
//! advances). The reader feeds `vte::ansi::Processor` into `Term` under the
//! lock, cutting the input at each OSC 133 string so the semantic state —
//! prompt / input / output — is applied at the mark's exact byte position
//! and tags the rows the cursor writes while it holds.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener, Notify, OnResize, WindowSize};
use alacritty_terminal::event_loop::Msg;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{ClipboardType, Config, Term, TermMode};
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, EventedReadWrite, Options, Shell};

/// Grid position of an OSC 133 command-output boundary (`C` or `D` mark):
/// absolute row (`history_size + screen_line`) and logical column (including
/// pending wrap when the cursor already filled the last column).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputMark {
    pub abs_line: i64,
    pub col: usize,
}

/// Span of the last command's output: `start` at OSC 133 `C`, `end` at
/// OSC 133 `D` (`None` while the command is still running).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputSpan {
    pub start: OutputMark,
    pub end: Option<OutputMark>,
}
use alacritty_terminal::grid::GridCell;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{
    self, Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys, PrivateMode, Rgb,
    ScpCharPath, ScpUpdateMode, StandardCharset, TabulationClearMode,
};
use polling::{Event as PollingEvent, Events, PollMode, Poller};

use crate::osctap::{OscScanner, ShellRedraw, TapEvent};
use waterui::log::debug;

/// Max bytes parsed while holding the term lock — the upstream
/// `MAX_LOCKED_READ`. Exiting the read at this bound can leave bytes
/// staged in the scanner after the fd drained; the event loop re-enters
/// `pty_read` for them without waiting for fd readability.
const MAX_LOCKED_READ: usize = u16::MAX as usize;

/// Token the `Pty` registers its read/write fd under
/// (`tty::PTY_READ_WRITE_TOKEN`, crate-private upstream).
const PTY_READ_WRITE_TOKEN: usize = 0;

/// Token the `Pty` registers its child-event pipe under
/// (`tty::PTY_CHILD_EVENT_TOKEN`, crate-private upstream).
const PTY_CHILD_EVENT_TOKEN: usize = 1;

/// The semantic prompt-region mark, carried on cell `Flags` bit 15 — the
/// only free bit. Reflow moves whole cells (`front_split_off`/`shrink`/
/// `append` in `grid/resize.rs`), so the mark rides with its row's cells
/// through a resize exactly like `WRAPLINE` does — the same mechanism the
/// reference terminal uses for its row-level `semantic_prompt` kind.
const PROMPT_MARK: Flags = Flags::from_bits_retain(0b1000_0000_0000_0000);

/// Bit 15 is not upstream API: if a future `alacritty_terminal` claims it,
/// this stops the build instead of silently colliding.
const _: () = assert!(Flags::all().bits() & PROMPT_MARK.bits() == 0);

/// Everything the render loop needs to know that isn't cell data.
pub enum TermEvent {
    /// OSC 0/2 title change; empty = reset to default.
    Title(String),
    /// Terminal asked to write the clipboard (OSC 52); reply via the closure.
    ClipboardStore(ClipboardType, String),
    /// Terminal wants clipboard contents; call the formatter and write back.
    ClipboardLoad(ClipboardType, Arc<dyn Fn(&str) -> String + Send + Sync>),
    /// Query a palette entry; respond with the formatted color string.
    ColorRequest(usize, Arc<dyn Fn(Rgb) -> String + Send + Sync>),
    /// Query the text area size; respond with formatted size.
    TextAreaSizeRequest(Arc<dyn Fn(WindowSize) -> String + Send + Sync>),
    /// BEL.
    Bell,
    /// The shell child died; payload is its exit code (`None` =
    /// killed by a signal or unknown).
    ChildExit(Option<i32>),
    /// Event loop itself shut down.
    Exit,
    /// Byte-stream tap (OSC 133/7/9/777, APC) that vte drops before `Term`.
    Tap(TapEvent),
    /// kitty graphics payload with the cursor position at transmit time:
    /// `(payload, absolute line, col)` — same line convention as marks.
    Apc(Vec<u8>, i64, usize),
    /// `CSI 8 ; rows ; cols t` — a program asked to resize the window
    /// (xterm window op 8; vte drops it, so the raw scanner emits this).
    /// Either param may be 0 = keep that dimension (xterm semantics).
    WindowResizeRequest { rows: u16, cols: u16 },
}

/// Grid dimensions handed to `Term` — what `Dimensions` wants.
pub struct TermSize {
    pub cols: usize,
    pub lines: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// The `EventListener` alacritty talks back through. `Send`, lives inside the
/// parser thread.
#[derive(Clone)]
pub struct EventProxy {
    inner: Arc<ProxyInner>,
}

struct ProxyInner {
    /// Where `PtyWrite` goes once the event loop channel exists.
    notifier: OnceLock<IoNotifier>,
    /// UI-thread queue for everything the renderer must act on.
    events: Sender<TermEvent>,
    /// Wakes the UI thread — plugged in by the scene content once it has
    /// its channel installed. Paired with an epoch counter so a surface
    /// dropped after its replacement installed the next wake cannot
    /// clobber the live callback.
    wake: Mutex<(u64, Box<dyn Fn() + Send + Sync>)>,
    /// `enquiry-response` — replaces the default `\x1b[?6c` reply to a
    /// primary DA (`CSI c`); `None` keeps alacritty's answer.
    enquiry: Mutex<Option<String>>,
    /// `title-report` — gate for `CSI 21 t` title queries (default off).
    title_report: AtomicBool,
    /// `vt-kam-allowed` — whether `CSI 2 h` (ANSI KAM keyboard lock)
    /// may engage (Ghostty default off: a program locking the keyboard
    /// is refused, so input keeps working).
    kam_allowed: AtomicBool,
    /// Whether KAM is currently locked — set by the output scanner's
    /// `CSI 2 h`/`CSI 2 l` detection; the surface drops key bytes
    /// while true (app-level keybinds still fire — KAM only locks
    /// transmission to the program).
    kam_locked: AtomicBool,
    /// `vt-window-resize-allowed` — whether `CSI 8 ; rows ; cols t`
    /// may resize the window (Ghostty default off: a remote program
    /// must not change the window size uninvited).
    window_resize_allowed: AtomicBool,
    /// Latest title seen through `Event::Title`/`ResetTitle` — the
    /// `CSI 21 t` reply needs it where `Term.title` isn't public.
    title: Mutex<String>,
}

impl EventProxy {
    fn new() -> (Self, Receiver<TermEvent>) {
        let (events, rx) = mpsc::channel();
        let inner = Arc::new(ProxyInner {
            notifier: OnceLock::new(),
            events,
            wake: Mutex::new((0, Box::new(|| {}))),
            enquiry: Mutex::new(None),
            title_report: AtomicBool::new(false),
            kam_allowed: AtomicBool::new(false),
            kam_locked: AtomicBool::new(false),
            window_resize_allowed: AtomicBool::new(false),
            title: Mutex::new(String::new()),
        });
        (Self { inner }, rx)
    }

    /// Set the `enquiry-response` override (None → default `\x1b[?6c`).
    pub fn set_enquiry_response(&self, response: Option<String>) {
        *self.inner.enquiry.lock().unwrap() = response;
    }

    /// `title-report` — allow/deny `CSI 21 t` title queries.
    pub fn set_title_report(&self, on: bool) {
        self.inner.title_report.store(on, Ordering::Relaxed);
    }

    fn title_report_enabled(&self) -> bool {
        self.inner.title_report.load(Ordering::Relaxed)
    }

    /// `vt-kam-allowed` — allow/deny ANSI KAM (`CSI 2 h`).
    pub fn set_kam_allowed(&self, on: bool) {
        self.inner.kam_allowed.store(on, Ordering::Relaxed);
        if !on {
            // A refused lock releases immediately (Ghostty semantics:
            // the lock is never taken, so there is nothing to undo).
            self.inner.kam_locked.store(false, Ordering::Relaxed);
        }
    }

    fn kam_allowed(&self) -> bool {
        self.inner.kam_allowed.load(Ordering::Relaxed)
    }

    fn set_kam_locked(&self, on: bool) {
        self.inner.kam_locked.store(on, Ordering::Relaxed);
    }

    /// `vt-window-resize-allowed` — allow/deny `CSI 8 ; rows ; cols t`.
    pub fn set_window_resize_allowed(&self, on: bool) {
        self.inner
            .window_resize_allowed
            .store(on, Ordering::Relaxed);
    }

    fn window_resize_allowed(&self) -> bool {
        self.inner.window_resize_allowed.load(Ordering::Relaxed)
    }

    /// Forward a scanned `CSI 8 ; rows ; cols t` as a resize request.
    /// Called from the reader thread only after `window_resize_allowed`
    /// passed (and only as a `WindowResizeRequest` — never honoured
    /// silently).
    fn window_resize_request(&self, rows: u16, cols: u16) {
        let _ = self
            .inner
            .events
            .send(TermEvent::WindowResizeRequest { rows, cols });
        self.wake();
    }

    /// True while ANSI KAM holds — the surface suppresses key bytes.
    pub fn kam_locked(&self) -> bool {
        self.inner.kam_locked.load(Ordering::Relaxed)
    }

    /// Answer a `CSI 21 t` (`\x1b[21t`) query observed on the output
    /// stream — gated by `title-report` (Ghostty default off: a title
    /// can carry secrets). Replies `OSC l <title> ST`, the xterm form.
    pub fn maybe_report_title(&self) {
        if !self.inner.title_report.load(Ordering::Relaxed) {
            return;
        }
        let title = self.inner.title.lock().unwrap().clone();
        self.send_event(Event::PtyWrite(format!("\x1b]l{title}\x1b\\")));
    }

    /// Install the wake callback (called by `TermSurface::set_invalidator` —
    /// a cross-thread ping into the main thread's local-executor queue).
    /// Returns the epoch the caller must pass to `clear_wake` so a stale
    /// drop order can't erase a newer install.
    pub fn set_wake(&self, f: impl Fn() + Send + Sync + 'static) -> u64 {
        let mut slot = self.inner.wake.lock().unwrap();
        slot.0 += 1;
        slot.1 = Box::new(f);
        if std::env::var_os("HYDRO_SNIFF").is_some() {
            debug!(target: "hydroterm::sniff", epoch = slot.0, "wake install");
        }
        slot.0
    }

    /// Reset the wake to a no-op only when `epoch` is still the current
    /// install — surfaces dropped after their replacement leave it live.
    pub fn clear_wake(&self, epoch: u64) {
        let mut slot = self.inner.wake.lock().unwrap();
        if std::env::var_os("HYDRO_SNIFF").is_some() {
            debug!(
                target: "hydroterm::sniff",
                epoch,
                current = slot.0,
                "wake clear"
            );
        }
        if slot.0 == epoch {
            slot.1 = Box::new(|| {});
        }
    }

    /// Ask the surface to build a frame (e.g. a queued palette action that
    /// arrives without a PTY event to trigger one).
    pub fn request_frame(&self) {
        self.wake();
    }

    fn wake(&self) {
        if std::env::var_os("HYDRO_SNIFF").is_some() {
            debug!(target: "hydroterm::sniff", "wake fire");
        }
        (self.inner.wake.lock().unwrap().1)();
    }
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                if let Some(notifier) = self.inner.notifier.get() {
                    // `enquiry-response` — Ghostty replaces the primary-DA
                    // answer when configured (alacritty always emits
                    // `\x1b[?6c` for `CSI c`).
                    let text = if text == "\x1b[?6c" {
                        self.inner.enquiry.lock().unwrap().clone().unwrap_or(text)
                    } else {
                        text
                    };
                    notifier.notify(text.into_bytes());
                }
            }
            Event::Wakeup | Event::CursorBlinkingChange | Event::MouseCursorDirty => self.wake(),
            Event::Bell => {
                let _ = self.inner.events.send(TermEvent::Bell);
                self.wake();
            }
            Event::Title(title) => {
                *self.inner.title.lock().unwrap() = title.clone();
                let _ = self.inner.events.send(TermEvent::Title(title));
                self.wake();
            }
            Event::ResetTitle => {
                self.inner.title.lock().unwrap().clear();
                let _ = self.inner.events.send(TermEvent::Title(String::new()));
                self.wake();
            }
            Event::ClipboardStore(ty, text) => {
                let _ = self.inner.events.send(TermEvent::ClipboardStore(ty, text));
            }
            Event::ClipboardLoad(ty, fmt) => {
                let _ = self.inner.events.send(TermEvent::ClipboardLoad(ty, fmt));
            }
            Event::ColorRequest(i, fmt) => {
                let _ = self.inner.events.send(TermEvent::ColorRequest(i, fmt));
            }
            Event::TextAreaSizeRequest(fmt) => {
                let _ = self.inner.events.send(TermEvent::TextAreaSizeRequest(fmt));
            }
            Event::ChildExit(status) => {
                let _ = self.inner.events.send(TermEvent::ChildExit(status.code()));
                self.wake();
            }
            Event::Exit => {
                let _ = self.inner.events.send(TermEvent::Exit);
                self.wake();
            }
        }
    }
}

/// One terminal session: the shared `Term`, a sender to write PTY input, and
/// the queue of events the renderer consumes.
pub struct Terminal {
    pub term: Arc<FairMutex<Term<EventProxy>>>,
    // IoSender wraps mpsc::Sender, which is !Sync — keep it behind a Mutex
    // so Terminal stays Send+Sync. `None` until `ensure_started` spawns
    // the PTY at the surface's real size.
    io: Mutex<Option<IoSender>>,
    pub proxy: EventProxy,
    /// Absolute grid rows of OSC 133 prompt-start marks
    /// (`history_size + screen line`, recorded on the reader thread at the
    /// mark's exact stream position). Rows drift if scrollback overflows —
    /// the oldest lines drop without a hook to rebase stored marks.
    pub prompt_marks: Arc<std::sync::Mutex<Vec<i64>>>,
    /// Span of the last command's output: `start` is the OSC 133 `C`
    /// (CommandStart) position and `end` is the `D` (CommandEnd) position —
    /// `None` end while the command is still running. Recorded on the reader
    /// thread like `prompt_marks`.
    pub last_output: Arc<Mutex<Option<OutputSpan>>>,
    /// `133;A;redraw=` repaint mode the shell announced for its prompt —
    /// drives the prompt-region clear on resize. Default `True` matches
    /// the reference terminal (a shell repaints its prompt until it says
    /// otherwise).
    shell_redraw: Arc<Mutex<ShellRedraw>>,
    /// The cursor's live semantic kind — the reference terminal's
    /// `cursor.semantic_content`, set on the reader thread at each OSC
    /// 133 mark's stream position. `clear_prompt_for_redraw` gates on it.
    sem: Arc<Mutex<SemKind>>,
    /// `133;C` timestamp — the surface compares it to
    /// `notify-on-command-finish-after` when `133;D` arrives.
    pub command_started_at: Arc<Mutex<Option<std::time::Instant>>>,
    pub events: Mutex<Receiver<TermEvent>>,
    /// PTY spawn retained while the surface's real grid size is unknown —
    /// `ensure_started` consumes it. `None` once the child exists.
    pending_spawn: Mutex<Option<tty::Options>>,
    /// Input bytes written before the PTY exists — flushed at attach.
    pending_input: Mutex<Vec<u8>>,
    /// Duplicated master fd — `tcgetpgrp` answers the slave's foreground
    /// pgroup without taking the reader's term lock.
    pty_file: Mutex<Option<std::fs::File>>,
    /// PID of the spawned child == its process group (the shell is the
    /// foreground job when nothing else runs).
    shell_pid: Mutex<Option<i32>>,
    join: Mutex<Option<std::thread::JoinHandle<(IoLoop, IoState)>>>,
}

/// Process-side inputs to [`Terminal::spawn`] — everything the child
/// inherits that is not part of the grid.
pub struct SpawnOpts<'a> {
    /// Working directory (`None` = inherit the process cwd).
    pub cwd: Option<std::path::PathBuf>,
    /// Shell override — bypasses shell-integration injection
    /// (`shell =` config and `-e`).
    pub shell: Option<Shell>,
    /// `$TERM` value (`term` config).
    pub term_name: &'a str,
    /// `env = NAME=VALUE` config lines, applied last so a user entry can
    /// override even defaults and integration vars.
    pub env_extra: &'a [(String, String)],
    /// `shell-integration` — which shell gets the OSC 133/7 hooks.
    pub shell_integration: crate::config::ShellIntegration,
    /// `shell-integration-features` — the extras baked into the hooks
    /// (`cursor` style at the prompt, `sudo` env passthrough, `title`).
    pub shell_features: crate::config::ShellFeatures,
}

impl Terminal {
    /// Build the terminal state without a child process: the grid, event
    /// plumbing and semantic-mark recorders, with the PTY `Options`
    /// retained in `pending_spawn` until `ensure_started` gives a real
    /// grid size. `shell` overrides the auto-injected shell integration
    /// (used by `shell =` config and `-e`).
    fn new_unspawned(config: Config, cols: usize, lines: usize, opts: SpawnOpts<'_>) -> Self {
        let (proxy, events_rx) = EventProxy::new();
        let term = Term::new(config, &TermSize { cols, lines }, proxy.clone());
        let term = Arc::new(FairMutex::new(term));

        let (shell, extra_env) = match opts.shell {
            Some(s) => (s, HashMap::new()),
            None => shell_with_integration(opts.shell_integration, opts.shell_features),
        };
        let mut env: HashMap<String, String> = [
            ("TERM".to_owned(), opts.term_name.to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
            ("TERM_PROGRAM".to_owned(), "hydroterm".to_owned()),
        ]
        .into_iter()
        .collect();
        #[cfg(target_os = "macos")]
        {
            let lc_all = std::env::var("LC_ALL").ok();
            let lc_ctype = std::env::var("LC_CTYPE").ok();
            let lang = std::env::var("LANG").ok();
            for (k, v) in
                macos_utf8_locale_fallback(lc_all.as_deref(), lc_ctype.as_deref(), lang.as_deref())
            {
                env.insert(k.to_owned(), v.to_owned());
            }
        }
        env.extend(extra_env);
        // `env = NAME=VALUE` config lines — applied last so a user entry
        // can override even the defaults and integration vars above.
        for (k, v) in opts.env_extra {
            env.insert(k.clone(), v.clone());
        }
        let options = Options {
            shell: Some(shell),
            working_directory: opts.cwd,
            // Drain the PTY's last bytes on child exit so the final
            // output isn't lost — `wait-after-command` (and any exit)
            // shows the complete last frame.
            drain_on_exit: true,
            env,
        };
        Self {
            term,
            io: Mutex::new(None),
            proxy,
            prompt_marks: Arc::default(),
            last_output: Arc::default(),
            shell_redraw: Arc::new(Mutex::new(ShellRedraw::True)),
            sem: Arc::new(Mutex::new(SemKind::Output)),
            command_started_at: Arc::default(),
            events: Mutex::new(events_rx),
            pending_spawn: Mutex::new(Some(options)),
            pending_input: Mutex::new(Vec::new()),
            pty_file: Mutex::new(None),
            shell_pid: Mutex::new(None),
            join: Mutex::new(None),
        }
    }

    /// Spawn a shell on a PTY and start parsing, at an explicitly given
    /// grid size — the caller already knows the surface's real dims
    /// (split/tab spawn). For a launch-size-unknown session use
    /// [`Terminal::deferred`] so the child is born at the laid-out size.
    pub fn spawn(
        config: Config,
        cols: usize,
        lines: usize,
        cell_px: (u16, u16),
        opts: SpawnOpts<'_>,
    ) -> io::Result<Self> {
        let this = Self::new_unspawned(config, cols, lines, opts);
        this.attach(cols as u16, lines as u16, cell_px)?;
        Ok(this)
    }

    /// A terminal whose child spawns on the first real layout instead of
    /// now — the shell is born at the surface's true winsize, so launch
    /// involves no resize (and no launch-time SIGWINCH prompt-clear at
    /// all). `cols`/`lines` seed the empty grid it renders until then.
    pub fn deferred(config: Config, opts: SpawnOpts<'_>) -> Self {
        Self::new_unspawned(config, 120, 32, opts)
    }

    /// Spawn the retained PTY at the given grid size when this terminal
    /// is still deferred; a no-op once the child exists. Returns true
    /// when this call attached. The grid is resized before the child is
    /// born, so its first output lands on the real dims.
    pub fn ensure_started(&self, cols: u16, lines: u16, cell_px: (u16, u16)) -> bool {
        if self.pending_spawn.lock().unwrap().is_none() {
            return false;
        }
        {
            let mut term = self.term.lock();
            term.resize(TermSize {
                cols: cols as usize,
                lines: lines as usize,
            });
        }
        match self.attach(cols, lines, cell_px) {
            Ok(()) => true,
            Err(e) => {
                // Spawn failure is unrecoverable — surface it loudly in
                // the (empty) grid rather than dying mid-layout.
                tracing::error!("pty spawn failed: {e}");
                self.inject_output(format!("\r\npty spawn failed: {e}\r\n").as_bytes());
                true
            }
        }
    }

    /// Spawn the child on a new PTY and start the I/O loop at the given
    /// grid size — the shared tail of `spawn` and `ensure_started`.
    fn attach(&self, cols: u16, lines: u16, cell_px: (u16, u16)) -> io::Result<()> {
        let options = self
            .pending_spawn
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| io::Error::other("pty already spawned"))?;
        let pty = tty::new(
            &options,
            WindowSize {
                num_lines: lines,
                num_cols: cols,
                cell_width: cell_px.0,
                cell_height: cell_px.1,
            },
            0,
        )?;
        // Grab a duplicated master fd + the child's pid before the Pty
        // moves into the tap wrapper — `confirm-close` later asks
        // `tcgetpgrp(master) != shell pgroup`.
        *self.pty_file.lock().unwrap() = Some(pty.file().try_clone()?);
        *self.shell_pid.lock().unwrap() = Some(pty.child().id() as i32);
        let marks = Marks {
            sem: self.sem.clone(),
            prompt_marks: self.prompt_marks.clone(),
            last_output: self.last_output.clone(),
            redraw: self.shell_redraw.clone(),
            command_started_at: self.command_started_at.clone(),
            sink: self.proxy.inner.events.clone(),
        };
        let pty = TapPty::new(pty);
        let (io_loop, io) = IoLoop::new(self.term.clone(), self.proxy.clone(), pty, true, marks)?;
        self.proxy.inner.notifier.set(IoNotifier(io.clone())).ok();
        *self.join.lock().unwrap() = Some(io_loop.spawn());
        // Flush any input written before the child existed (keys typed
        // in the first frame), then publish the sender.
        let pending = std::mem::take(&mut *self.pending_input.lock().unwrap());
        if !pending.is_empty() {
            let _ = io.send(Msg::Input(pending.into()));
        }
        *self.io.lock().unwrap() = Some(io);
        Ok(())
    }

    /// The program holding the PTY's foreground process group, or `None`
    /// when the shell itself is foreground (i.e. sitting at the prompt).
    /// `confirm-close` gates on this: a running program wants an OK first.
    pub fn foreground_program(&self) -> Option<String> {
        use std::os::unix::io::AsRawFd;
        let pty_file = self.pty_file.lock().unwrap();
        let file = pty_file.as_ref()?;
        let shell_pid = (*self.shell_pid.lock().unwrap())?;
        // SAFETY: tcgetpgrp on a live pty master fd is a plain query.
        let pgid = unsafe { libc::tcgetpgrp(file.as_raw_fd()) };
        if pgid <= 0 || pgid == shell_pid {
            return None;
        }
        process_name(pgid).or_else(|| Some(format!("process {pgid}")))
    }

    /// Write user input bytes to the PTY. Before the deferred spawn
    /// attaches (the first frame), bytes queue and flush at attach —
    /// nothing typed in the first frame is lost.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if let Some(io) = self.io.lock().unwrap().as_ref() {
            let _ = io.send(Msg::Input(bytes));
        } else {
            self.pending_input.lock().unwrap().extend_from_slice(&bytes);
        }
    }

    /// Bytes queued for the PTY before its deferred spawn attaches.
    #[cfg(test)]
    pub(crate) fn pending_input_bytes(&self) -> Vec<u8> {
        self.pending_input.lock().unwrap().clone()
    }

    /// Tell the PTY the grid resized. A same-size call is a full no-op —
    /// the reference's `resize` returns early on identical grid dims, and
    /// ours must too: clearing the prompt row without a real pty resize
    /// produces no SIGWINCH repaint to refill it.
    pub fn resize(&self, cols: u16, lines: u16, cell_px: (u16, u16)) {
        // A deferred terminal is born at these dims instead of resizing —
        // the child sees only the real winsize, never a placeholder.
        if self.ensure_started(cols, lines, cell_px) {
            return;
        }
        {
            let mut term = self.term.lock();
            if term.grid().columns() == cols as usize
                && term.grid().screen_lines() == lines as usize
            {
                return;
            }
            if std::env::var_os("HYDRO_SNIFF").is_some() {
                debug!(
                    target: "hydroterm::sniff",
                    ms = sniff_ms(),
                    shell = ?self.shell_pid.lock().unwrap(),
                    cols,
                    lines,
                    redraw = ?*self.shell_redraw.lock().unwrap(),
                    cursor = ?term.grid().cursor.point,
                    "resize"
                );
            }
            // Cell-flag marks were stamped at write time on the reader
            // thread, so reflow carries them with the rows they belong to.
            let pre_prompt_text = cursor_row_text(&term);
            term.resize(TermSize {
                cols: cols as usize,
                lines: lines as usize,
            });
            if std::env::var_os("HYDRO_SNIFF").is_some() {
                let g = term.grid();
                let mut s = String::new();
                for c in 0..g.columns() {
                    s.push(
                        g[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(c)]
                            .c,
                    );
                }
                debug!(
                    target: "hydroterm::sniff",
                    ms = sniff_ms(),
                    shell = ?self.shell_pid.lock().unwrap(),
                    row0 = %s.trim_end(),
                    "postreflow"
                );
            }
            clear_prompt_for_redraw(
                &mut term,
                &self.sem,
                &self.prompt_marks,
                *self.shell_redraw.lock().unwrap(),
                pre_prompt_text,
            );
        }
        let Some(io) = self.io.lock().unwrap().as_ref().cloned() else {
            return;
        };
        let _ = io.send(Msg::Resize(WindowSize {
            num_lines: lines,
            num_cols: cols,
            cell_width: cell_px.0,
            cell_height: cell_px.1,
        }));
    }

    /// Ask the event loop to quit (kills the child).
    pub fn shutdown(&self) {
        if let Some(io) = self.io.lock().unwrap().as_ref() {
            let _ = io.send(Msg::Shutdown);
        }
    }

    /// Feed bytes through a fresh parser into the grid as if the program
    /// had emitted them — `undo` replays a closed surface's serialized
    /// scrollback this way, before the new shell's first prompt lands.
    /// A complete dump is a whole stream, so a fresh `Processor` parses
    /// it correctly; ordering against live PTY output is safe because
    /// the reader takes the same term lock.
    pub fn inject_output(&self, bytes: &[u8]) {
        let mut term = self.term.lock();
        let mut p: ansi::Processor = ansi::Processor::new();
        p.advance(&mut *term, bytes);
    }
}

/// Millis-since-epoch for SNIFF log timestamps — correlates the resize,
/// clear, ioctl, and byte-segment lines across the two threads.
pub(crate) fn sniff_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

/// Does any cell on `line` still carry [`PROMPT_MARK`]? A rewrite or erase
/// resets the cell's flags, so a rewritten row drops its mark — correct:
/// the mark belongs to the write, like the reference's row kind.
#[cfg(test)]
fn row_has_mark(grid: &alacritty_terminal::grid::Grid<Cell>, cols: usize, line: i32) -> bool {
    (0..cols).any(|c| cell_has_prompt_mark(&grid[Line(line)][Column(c)]))
}

/// Does this cell carry the semantic prompt mark?
pub(crate) fn cell_has_prompt_mark(cell: &Cell) -> bool {
    cell.flags.contains(PROMPT_MARK)
}

/// Clear the prompt region after a resize-reflow so the shell's SIGWINCH
/// repaint lands on clean rows — the reference terminal's
/// `clearPromptForRedraw` (src/terminal/Screen.zig:2235):
///
/// * `redraw` (`133;A;redraw=`) says how much the shell repaints:
///   `False` clears nothing; `Last` (bash) clears only the cursor's row —
///   and only when the reflow changed what that row shows, since bash's
///   WINCH repaint is deferred to the next input event (clearing an
///   undisturbed row would blank the live prompt until a keypress);
///   `True` clears from the prompt's start row to the page end.
/// * The redraw default is `True`: the reference's
///   `shell_redraws_prompt` flag starts `.true` (src/terminal/
///   Terminal.zig:105) and a bare `133;A` never changes it (only a
///   parsed `redraw=` does — Terminal.zig:2126), so a prompt without
///   `redraw=` is a repainting prompt (semantic_prompt.zig:308-322:
///   `.true` "is the default value").
/// * The clear only runs when the cursor is not on command output — the
///   reference's `semantic_content != .output` gate (Screen.zig:2248).
///   Our `SemKind` mirrors it exactly: `Output` from `133;C` through the
///   next `133;A`, so a cursor in output (running or between `D` and
///   the next prompt) skips the clear, and an unintegrated shell —
///   `sem` starts `Output` — never clears either.
///
/// The cleared region is the reference's `.true` shape: the prompt's
/// start row (the last `133;A` at or before the cursor — the
/// `promptIterator(.left_up)` walk) down to the page end, so unmarked
/// input rows and gaps between the mark and the cursor can't shrink it.
/// Cells are blanked, never erased, and the WRAPLINE join into the
/// cleared region is severed so the next reflow cannot splice stale
/// rows back in.
fn clear_prompt_for_redraw<T: EventListener>(
    term: &mut Term<T>,
    sem: &Mutex<SemKind>,
    prompt_marks: &Mutex<Vec<i64>>,
    redraw: ShellRedraw,
    pre_prompt_text: String,
) {
    if redraw == ShellRedraw::False || *sem.lock().unwrap() == SemKind::Output {
        return;
    }
    let grid = term.grid_mut();
    let cols = grid.columns();
    if cols == 0 {
        return;
    }
    let cursor = grid.cursor.point.line.0;
    let template = grid.cursor.template.clone();
    let last = Column(cols - 1);
    let sniff = std::env::var_os("HYDRO_SNIFF").is_some();
    let clear_rows = |grid: &mut Term<T>, start: i32, end: i32| {
        if sniff {
            debug!(
                target: "hydroterm::sniff",
                ms = sniff_ms(),
                start,
                end,
                cursor,
                "clear rows"
            );
        }
        // Sever the wrap join into the region so reflow cannot merge the
        // stale row above it back into the cleared rows, then blank the
        // cells (never erase rows — the shell expects the space).
        if start > 0 {
            grid.grid_mut()[Line(start - 1)][last]
                .flags_mut()
                .remove(Flags::WRAPLINE);
        }
        let grid = grid.grid_mut();
        for line in start..end {
            for col in 0..cols {
                grid[Line(line)][Column(col)] = template.clone();
            }
        }
    };
    match redraw {
        ShellRedraw::False => unreachable!(),
        // `redraw=last`: only the cursor's row may be cleared — other
        // prompt lines are live text the shell never rewrites. And the
        // cursor row only when the reflow displaced its content: bash
        // redraws the last prompt line on SIGWINCH but deferred to the
        // next input event, so clearing an undisturbed row blanks the
        // live prompt until a keypress — an empty tab reads as dead.
        ShellRedraw::Last => {
            if cursor_row_text(term) != pre_prompt_text {
                clear_rows(term, cursor, cursor + 1);
            }
        }
        ShellRedraw::True => {
            // The prompt's start is the last `133;A` row at or before
            // the cursor — the reference's `promptIterator(.left_up)`
            // walk; unmarked input rows under the cursor don't stop it.
            let history = grid.history_size() as i64;
            let cursor_abs = history + i64::from(cursor);
            let marks = prompt_marks.lock().unwrap();
            let Some(&start_abs) = marks.iter().rev().find(|&&m| m <= cursor_abs) else {
                return;
            };
            drop(marks);
            // An `A` scrolled into scrollback clamps to row 0: every
            // visible row is inside the prompt region it began.
            let start = (start_abs - history).clamp(0, i64::from(cursor)) as i32;
            let end = grid.screen_lines() as i32;
            tracing::debug!(cursor, start, "resize prompt clear");
            clear_rows(term, start, end);
        }
    }
}

/// The cursor row's trimmed text — the line `redraw=last` shells redraw
/// on WINCH, used to tell an undisturbed prompt from a displaced one.
fn cursor_row_text<T: EventListener>(term: &Term<T>) -> String {
    let grid = term.grid();
    let line = grid.cursor.point.line;
    let mut s = String::new();
    for col in 0..grid.columns() {
        s.push(grid[line][Column(col)].c);
    }
    s.trim_end().to_owned()
}

/// Resolve a process's short name by PID for `confirm-close` prompts.
#[cfg(target_os = "macos")]
fn process_name(pid: libc::pid_t) -> Option<String> {
    unsafe extern "C" {
        fn proc_name(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32) -> libc::c_int;
    }
    // macOS `proc_name` copies `p_name` (up to `2 * MAXCOMLEN` = 32 bytes)
    // NUL-terminated into `buf` and returns the byte length or <= 0 on error.
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
    let len = unsafe { proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    let slice = &buf[..(len as usize).min(buf.len())];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    let name = String::from_utf8_lossy(&slice[..end]).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// Resolve a process's short name by PID from `/proc/{pid}/comm`.
#[cfg(not(target_os = "macos"))]
fn process_name(pid: libc::pid_t) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(any(target_os = "macos", test))]
fn is_utf8_locale(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.contains("utf-8") || lower.contains("utf8")
}

#[cfg(any(target_os = "macos", test))]
fn is_unset_or_posix(val: Option<&str>) -> bool {
    matches!(val.map(str::trim), None | Some("" | "C" | "POSIX"))
}

/// Fallback UTF-8 locale overrides for macOS GUI launches (Finder/Dock/
/// Spotlight) where `LANG`/`LC_CTYPE`/`LC_ALL` are unset or `"C"`/`"POSIX"`.
#[cfg(any(target_os = "macos", test))]
fn macos_utf8_locale_fallback(
    lc_all: Option<&str>,
    lc_ctype: Option<&str>,
    lang: Option<&str>,
) -> Vec<(&'static str, &'static str)> {
    if lc_all.is_some_and(is_utf8_locale) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let lc_all_is_posix = matches!(lc_all.map(str::trim), Some("C" | "POSIX"));
    if lc_all_is_posix {
        // POSIX `setlocale` treats an empty `LC_ALL` as unset so `LANG` /
        // `LC_CTYPE` take effect in child shells.
        out.push(("LC_ALL", ""));
    }
    let lc_ctype_is_posix = matches!(lc_ctype.map(str::trim), Some("C" | "POSIX"));
    if lc_ctype_is_posix {
        out.push(("LC_CTYPE", "UTF-8"));
    }
    let has_utf8 = lc_ctype.is_some_and(is_utf8_locale) || lang.is_some_and(is_utf8_locale);
    if !has_utf8 {
        if is_unset_or_posix(lang) && is_unset_or_posix(lc_all) {
            out.push(("LANG", "en_US.UTF-8"));
        } else if !lc_ctype_is_posix {
            out.push(("LC_CTYPE", "UTF-8"));
        }
    }
    out
}

/// Return `-l` when launching a default login shell on macOS for shells that
/// accept `-l`. GUI launches on macOS do not inherit a login shell environment,
/// so default shells must run as login shells to source `/etc/zprofile`
/// (`path_helper`) and `~/.zprofile` (e.g. Homebrew `PATH`).
fn default_login_args(name: &str, login: bool) -> Vec<String> {
    if login && matches!(name, "zsh" | "bash" | "fish" | "sh" | "ksh" | "dash" | "nu") {
        vec!["-l".into()]
    } else {
        Vec::new()
    }
}

/// The user's `$SHELL` plus args/env that inject shell integration where
/// supported — bash gets `--rcfile <generated>`, zsh a `ZDOTDIR` with
/// chain-sourcing `.zshenv`/`.zprofile`/`.zshrc`/`.zlogin` shims, fish a
/// `-C` init command. All emit OSC 133 prompt marks and OSC 7 cwd.
/// `shell-integration` limits injection to one shell (`none` disables it
/// entirely, `detect` is all supported). On macOS, default shells launch as
/// login shells.
fn shell_with_integration(
    mode: crate::config::ShellIntegration,
    features: crate::config::ShellFeatures,
) -> (Shell, HashMap<String, String>) {
    let program = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let (program, args, env) =
        shell_command_with_integration(program, mode, features, cfg!(target_os = "macos"));
    (Shell::new(program, args), env)
}

fn shell_command_with_integration(
    program: String,
    mode: crate::config::ShellIntegration,
    features: crate::config::ShellFeatures,
    macos_login: bool,
) -> (String, Vec<String>, HashMap<String, String>) {
    use crate::config::ShellIntegration as SI;
    let name = program.rsplit('/').next().unwrap_or("");
    let login_args = default_login_args(name, macos_login);
    let wants = match mode {
        SI::Detect => Some(name),
        SI::Bash => Some("bash"),
        SI::Zsh => Some("zsh"),
        SI::Fish => Some("fish"),
        SI::None => None,
    };
    if wants != Some(name) {
        return (program, login_args, HashMap::new());
    }
    match name {
        "bash" => match bash_integration_rc(features, macos_login) {
            // GNU bash ignores `--rcfile` when `-l` is also passed, so when
            // `macos_login` is true `bash_rc` sources the login profile files.
            Some(rc) => (program, vec!["--rcfile".into(), rc], HashMap::new()),
            None => (program, login_args, HashMap::new()),
        },
        "zsh" => match zsh_integration_dir(features) {
            Some(dir) => {
                let env = zsh_integration_env(dir, std::env::var("ZDOTDIR").ok());
                (program, login_args, env)
            }
            None => (program, login_args, HashMap::new()),
        },
        "fish" => {
            let mut args = login_args;
            args.extend(["-C".into(), FISH_INTEGRATION.into()]);
            (program, args, HashMap::new())
        }
        _ => (program, login_args, HashMap::new()),
    }
}

/// Cache dir for generated integration files.
fn integration_base() -> Option<PathBuf> {
    let base = std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".cache")
        })
        .join("hydroterm");
    std::fs::create_dir_all(&base).ok()?;
    Some(base)
}

/// Write the bash integration rcfile to the cache dir; returns its path.
/// `features` (`shell-integration-features`) gates the optional blocks:
/// `title` drives the window/tab title from the prompt, `cursor` switches
/// the cursor to a bar while editing, `sudo` keeps the terminal's env
/// under sudo.
fn bash_rc(features: &crate::config::ShellFeatures, login: bool) -> String {
    let mut rc = String::new();
    if login {
        rc.push_str(include_str!("integration/bash-login.bash"));
    }
    rc.push_str(include_str!("integration/bash.bashrc"));
    if features.title {
        rc.push_str(include_str!("integration/bash-title.bash"));
    }
    if features.cursor {
        rc.push_str(include_str!("integration/bash-cursor.bash"));
    }
    if features.sudo {
        rc.push_str(include_str!("integration/bash-sudo.bash"));
    }
    rc
}

fn bash_integration_rc(features: crate::config::ShellFeatures, login: bool) -> Option<String> {
    let path = integration_base()?.join("shell-integration.bash");
    std::fs::write(&path, bash_rc(&features, login)).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Build the zsh `ZDOTDIR/.zshrc`: restores the user's original `ZDOTDIR`,
/// sources their `.zshrc`, hooks `precmd`/`preexec` for OSC 133 marks + OSC 7
/// cwd, and appends optional `shell-integration-features` (`title`, `cursor`,
/// `sudo`).
///
/// Prompt marks are embedded in PS1/PS2 (`%{ %}` zero-width escapes),
/// the reference zsh integration's approach (ghostty's
/// src/shell-integration/zsh/ghostty-integration:124-161): every zle
/// redisplay — reset-prompt, and the SIGWINCH repaint after a resize —
/// re-emits the `133;A` mark at the prompt's first cell and the `133;B`
/// mark at its end, so the terminal's prompt-region tracking survives
/// the repaint (precmd-emitted marks are never re-emitted and their
/// recorded row goes stale on the next reflow). `cl=line` matches the
/// reference's mark (ghostty-integration:124). Multi-line prompt
/// continuations get `133;P;k=s` (:172-175) and PS2 `k=s` too (:177-178).
/// A `133;P;k=i`+`B` fallback at zle-line-init covers a PS1 rewritten
/// after precmd (:269-281). zsh's $HOST is the short hostname.
///
/// `redraw=last` — not the reference's bare `133;A`: the reference
/// relies on zsh repainting the prompt on every SIGWINCH, but zsh's
/// WINCH repaint is deferred/coalesced (SIGWINCH is blocked while zle
/// is outside its inner poll — zsh Src/Zle/zle_main.c `winch_unblock()`
/// brackets only `poll()` — so pending WINCHes collapse and the handler
/// reads current-not-signaled size; a repaint per resize is never
/// guaranteed). That is the same deferred-repaint class as bash, for
/// which `redraw=last` exists (semantic_prompt.zig:303-322: `.last`
/// "because Bash only redraws the last line"). Declaring `last` clears
/// at most the displaced cursor row — the prompt region survives a
/// resize even when the repaint lands late or waits for the next
/// keystroke, and the eventual repaint still redraws the full prompt.
fn zsh_rc(features: &crate::config::ShellFeatures) -> String {
    let mut rc = include_str!("integration/zsh.zshrc").to_owned();
    if features.title {
        rc.push_str(include_str!("integration/zsh-title.zsh"));
    }
    if features.cursor {
        rc.push_str(include_str!("integration/zsh-cursor.zsh"));
    }
    if features.sudo {
        rc.push_str(include_str!("integration/zsh-sudo.zsh"));
    }
    rc
}

fn zsh_integration_env(dir: String, orig_zdotdir: Option<String>) -> HashMap<String, String> {
    let mut env = HashMap::new();
    if let Some(orig) = orig_zdotdir
        && orig != dir
    {
        env.insert("HYDROTERM_ORIG_ZDOTDIR".to_owned(), orig);
    }
    env.insert("ZDOTDIR".to_owned(), dir);
    env
}

fn write_zsh_integration_dir(
    dir: &std::path::Path,
    features: &crate::config::ShellFeatures,
) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(".zshenv"), include_str!("integration/zsh.zshenv"))?;
    std::fs::write(
        dir.join(".zprofile"),
        include_str!("integration/zsh.zprofile"),
    )?;
    std::fs::write(dir.join(".zshrc"), zsh_rc(features))?;
    std::fs::write(dir.join(".zlogin"), include_str!("integration/zsh.zlogin"))?;
    Ok(())
}

/// Write the zsh `ZDOTDIR` (`.zshenv`, `.zprofile`, `.zshrc`, `.zlogin` that
/// preserve `ZDOTDIR` and chain-source the user's real startup files); returns
/// the dir path.
fn zsh_integration_dir(features: crate::config::ShellFeatures) -> Option<String> {
    let dir = integration_base()?.join("zsh");
    write_zsh_integration_dir(&dir, &features).ok()?;
    Some(dir.to_string_lossy().into_owned())
}

/// Fish `-C` init command: `fish_postexec`/`fish_preexec` events carry
/// the marks; `fish_prompt` is wrapped — its sequential stdout is the
/// prompt, so `A`, the original prompt, and `B` print in order.
const FISH_INTEGRATION: &str = "function __hydro_postexec --on-event fish_postexec; printf '\\e]133;D;%s\\e\\\\\\e]7;file://%s%s\\e\\\\' $status (hostname) $PWD; end; \
function __hydro_preexec --on-event fish_preexec; printf '\\e]133;C\\e\\\\'; end; \
functions -c fish_prompt __hydro_orig_fish_prompt 2>/dev/null; or function __hydro_orig_fish_prompt; echo -n '> '; end; \
function fish_prompt; printf '\\e]133;A\\e\\\\'; __hydro_orig_fish_prompt; printf '\\e]133;B\\e\\\\'; end";

// -- Byte-stream tap ---------------------------------------------------------

/// PTY wrapper whose reader feeds an `OscScanner`, so sequences vte's
/// `osc_dispatch` drops (OSC 133, OSC 7, OSC 9/777, APC) still reach us.
/// The scanner segments staged reads at string boundaries, so [`IoLoop`]
/// can advance the parser right up to a mark and dispatch it with `&mut
/// Term` in hand at the string's exact stream position.
pub struct TapPty {
    inner: tty::Pty,
    reader: TapReader,
}

/// Reads the PTY and scans for the sequences the VT layer ignores. The I/O
/// loop drives `stage` + `scanner.take` directly so tap events keep their
/// segment pairing — each event is dispatched with `&mut Term` in hand at
/// the mark's exact stream position.
pub struct TapReader {
    file: std::fs::File,
    scanner: OscScanner,
    scratch: Vec<u8>,
    /// `HYDROTERM_INPUT_STATS` read once at spawn — enables the
    /// per-second reader-stage breakdown (`report_stats`).
    input_stats: bool,
    /// Nanoseconds spent feeding scanner bytes (`stage` inner call).
    stat_feed_ns: u64,
    /// Nanoseconds spent in `scanner.take` on the parser thread.
    stat_take_ns: u64,
    /// Nanoseconds spent in the PTY `read` syscall (`stage` outer call).
    stat_read_ns: u64,
    /// PTY bytes read since the last report.
    stat_bytes: u64,
    /// Time of the previous per-second report; the dump is skipped when
    /// a report went out inside the last second.
    stat_last_report: Option<Instant>,
}

impl TapPty {
    fn new(pty: tty::Pty) -> Self {
        let reader = TapReader {
            // `try_clone` yields a second fd onto the same open file
            // description: the reader consumes the identical byte stream the
            // poll registration watches on the inner file.
            file: pty.file().try_clone().expect("dup pty fd"),
            scanner: OscScanner::new(),
            scratch: vec![0; 65536],
            input_stats: std::env::var_os("HYDROTERM_INPUT_STATS").is_some(),
            stat_feed_ns: 0,
            stat_take_ns: 0,
            stat_read_ns: 0,
            stat_bytes: 0,
            stat_last_report: None,
        };
        Self { inner: pty, reader }
    }
}

impl TapReader {
    /// Stage more PTY bytes into the scanner; returns the raw read count.
    fn stage(&mut self) -> io::Result<usize> {
        let got = self.file.read(&mut self.scratch)?;
        if got > 0 {
            let t = Instant::now();
            self.scanner.feed(&self.scratch[..got]);
            self.stat_feed_ns += t.elapsed().as_nanos() as u64;
        }
        Ok(got)
    }

    /// With `HYDROTERM_INPUT_STATS`, emit the reader-stage breakdown
    /// once per second while bytes flow — the split between scanning
    /// and the syscall.
    fn report_stats(&mut self) {
        if !self.input_stats {
            return;
        }
        if self
            .stat_last_report
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(1))
        {
            return;
        }
        if self.stat_last_report.replace(Instant::now()).is_none() {
            return;
        }
        let (feed, take, rd, by) = (
            std::mem::take(&mut self.stat_feed_ns),
            std::mem::take(&mut self.stat_take_ns),
            std::mem::take(&mut self.stat_read_ns),
            std::mem::take(&mut self.stat_bytes),
        );
        tracing::debug!(
            target: "hydroterm::stats",
            bytes = by,
            feed_ms = feed as f64 / 1e6,
            take_ms = take as f64 / 1e6,
            read_ms = rd as f64 / 1e6,
            "rstats reader-stage breakdown"
        );
    }
}

impl Read for TapReader {
    /// `EventedReadWrite` requires an `io::Read` reader; the I/O loop never
    /// calls this — it drives `stage`/`take` so tap events keep their
    /// segment pairing (a plain `Read` would have to drop them).
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let (n, _events) = self.scanner.take(buf);
            if n > 0 {
                return Ok(n);
            }
            if self.stage()? == 0 {
                return Ok(0);
            }
        }
    }
}

impl EventedReadWrite for TapPty {
    type Reader = TapReader;
    type Writer = std::fs::File;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        interest: PollingEvent,
        poll_opts: PollMode,
    ) -> io::Result<()> {
        unsafe { self.inner.register(poll, interest, poll_opts) }
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        interest: PollingEvent,
        poll_opts: PollMode,
    ) -> io::Result<()> {
        self.inner.reregister(poll, interest, poll_opts)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.inner.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        &mut self.reader
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.inner.writer()
    }
}

impl EventedPty for TapPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.inner.next_child_event()
    }
}

impl OnResize for TapPty {
    fn on_resize(&mut self, window_size: WindowSize) {
        if std::env::var_os("HYDRO_SNIFF").is_some() {
            use std::os::unix::io::AsRawFd;
            let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
            unsafe {
                libc::ioctl(self.inner.file().as_raw_fd(), libc::TIOCGWINSZ, &mut ws);
            }
            debug!(
                target: "hydroterm::sniff",
                ms = sniff_ms(),
                old_rows = ws.ws_row,
                old_cols = ws.ws_col,
                new_rows = window_size.num_lines,
                new_cols = window_size.num_cols,
                "pty ioctl winsize"
            );
        }
        self.inner.on_resize(window_size);
    }
}

// -- Semantic prompt marks + the I/O loop -------------------------------------

/// What the cursor is currently writing — the semantic state an OSC 133
/// mark sets at its exact position in the stream (the reference terminal's
/// `cursor.semantic_content`; resize-time clearing reads the shared copy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SemKind {
    /// Ordinary command output — rows are never tagged.
    Output,
    /// Between `133;A` and `133;B` — the shell is drawing its prompt.
    Prompt,
    /// Between `133;B` and `133;C` — the user is editing the command line.
    Input,
}

/// Reader-side semantic state: which kind the cursor writes plus the
/// shared recorders the rest of the app reads (`prompt_marks`,
/// `last_output`, `redraw`).
struct Marks {
    sem: Arc<Mutex<SemKind>>,
    prompt_marks: Arc<std::sync::Mutex<Vec<i64>>>,
    last_output: Arc<Mutex<Option<OutputSpan>>>,
    redraw: Arc<Mutex<ShellRedraw>>,
    /// Set at `133;C`, consumed at `133;D` — feeds
    /// `notify-on-command-finish-after`.
    command_started_at: Arc<Mutex<Option<std::time::Instant>>>,
    sink: Sender<TermEvent>,
}

impl Marks {
    /// Apply a tap event at its stream position — runs with `&mut Term` in
    /// hand right after the parser consumed the sequence's bytes, so the
    /// cursor position is exactly where the shell placed the mark.
    fn dispatch<T: EventListener>(&mut self, term: &mut Term<T>, ev: &TapEvent) {
        let grid = term.grid();
        let abs = grid.history_size() as i64 + i64::from(grid.cursor.point.line.0);
        let mark_col = grid.cursor.point.column.0 + usize::from(grid.cursor.input_needs_wrap);
        match ev {
            TapEvent::PromptStart => {
                *self.sem.lock().unwrap() = SemKind::Prompt;
                let mut marks = self.prompt_marks.lock().unwrap();
                if marks.last() != Some(&abs) {
                    marks.push(abs);
                }
            }
            // A continuation/secondary prompt line is prompt content but
            // never the region's start row — flag the row, don't record.
            TapEvent::PromptSecondary => *self.sem.lock().unwrap() = SemKind::Prompt,
            TapEvent::PromptEnd => *self.sem.lock().unwrap() = SemKind::Input,
            TapEvent::CommandStart => {
                *self.sem.lock().unwrap() = SemKind::Output;
                *self.last_output.lock().unwrap() = Some(OutputSpan {
                    start: OutputMark {
                        abs_line: abs,
                        col: mark_col,
                    },
                    end: None,
                });
                *self.command_started_at.lock().unwrap() = Some(std::time::Instant::now());
            }
            TapEvent::CommandEnd(_) => {
                let mut out = self.last_output.lock().unwrap();
                // A `D` with no pending `C` keeps the stale span.
                if let Some(span) = out.as_mut()
                    && span.end.is_none()
                {
                    span.end = Some(OutputMark {
                        abs_line: abs,
                        col: mark_col,
                    });
                }
            }
            TapEvent::ShellRedraw(r) => *self.redraw.lock().unwrap() = *r,
            TapEvent::Apc(payload) => {
                let col = term.grid().cursor.point.column.0;
                let _ = self.sink.send(TermEvent::Apc(payload.clone(), abs, col));
                return;
            }
            _ => (),
        }
        let _ = self.sink.send(TermEvent::Tap(ev.clone()));
    }
}

/// `Handler` wrapper that stamps [`PROMPT_MARK`] on the cells each `input`
/// write touches, while the semantic state is prompt or input — the
/// reference terminal's model: the row kind is set by the write itself, so
/// scrolling can't displace it. `input` is the only `Handler` method that
/// writes printable cells; everything else forwards to `Term` unchanged.
struct MarkingTerm<'a, T: EventListener> {
    term: &'a mut Term<T>,
    marks: &'a mut Marks,
}

impl<T: EventListener> ansi::Handler for MarkingTerm<'_, T> {
    fn input(&mut self, c: char) {
        let before = self.term.grid().cursor.point;
        self.term.input(c);
        if !matches!(
            *self.marks.sem.lock().unwrap(),
            SemKind::Prompt | SemKind::Input
        ) || self.term.mode().contains(TermMode::ALT_SCREEN)
        {
            return;
        }
        let after = self.term.grid().cursor.point;
        if after.line.0 > before.line.0 {
            // The write wrapped to the next row — it touched the head of
            // `after.line` only (a pending-wrap `before` cell was stamped
            // by its own input call).
            for col in 0..after.column.0 {
                self.term.grid_mut()[after.line][Column(col)]
                    .flags
                    .insert(PROMPT_MARK);
            }
        } else if after.column.0 > before.column.0 {
            for col in before.column.0..after.column.0 {
                self.term.grid_mut()[before.line][Column(col)]
                    .flags
                    .insert(PROMPT_MARK);
            }
        } else if after.column.0 < before.column.0 {
            // Wrap + scroll at the bottom margin: the cursor stayed on the
            // last screen row but the write landed at its head.
            for col in 0..after.column.0 {
                self.term.grid_mut()[after.line][Column(col)]
                    .flags
                    .insert(PROMPT_MARK);
            }
        } else {
            // Autoprint at the last column: the cell was written and the
            // cursor stays pending-wrap on it.
            self.term.grid_mut()[before.line][before.column]
                .flags
                .insert(PROMPT_MARK);
        }
    }

    #[inline]
    fn set_title(&mut self, a0: Option<String>) {
        self.term.set_title(a0);
    }
    #[inline]
    fn set_cursor_style(&mut self, a0: Option<CursorStyle>) {
        self.term.set_cursor_style(a0);
    }
    #[inline]
    fn set_cursor_shape(&mut self, shape: CursorShape) {
        self.term.set_cursor_shape(shape);
    }
    #[inline]
    fn goto(&mut self, line: i32, col: usize) {
        self.term.goto(line, col);
    }
    #[inline]
    fn goto_line(&mut self, line: i32) {
        self.term.goto_line(line);
    }
    #[inline]
    fn goto_col(&mut self, col: usize) {
        self.term.goto_col(col);
    }
    #[inline]
    fn insert_blank(&mut self, a0: usize) {
        self.term.insert_blank(a0);
    }
    #[inline]
    fn move_up(&mut self, a0: usize) {
        self.term.move_up(a0);
    }
    #[inline]
    fn move_down(&mut self, a0: usize) {
        self.term.move_down(a0);
    }
    #[inline]
    fn identify_terminal(&mut self, intermediate: Option<char>) {
        self.term.identify_terminal(intermediate);
    }
    #[inline]
    fn device_status(&mut self, a0: usize) {
        self.term.device_status(a0);
    }
    #[inline]
    fn move_forward(&mut self, col: usize) {
        self.term.move_forward(col);
    }
    #[inline]
    fn move_backward(&mut self, col: usize) {
        self.term.move_backward(col);
    }
    #[inline]
    fn move_down_and_cr(&mut self, row: usize) {
        self.term.move_down_and_cr(row);
    }
    #[inline]
    fn move_up_and_cr(&mut self, row: usize) {
        self.term.move_up_and_cr(row);
    }
    #[inline]
    fn put_tab(&mut self, count: u16) {
        self.term.put_tab(count);
    }
    #[inline]
    fn backspace(&mut self) {
        self.term.backspace();
    }
    #[inline]
    fn carriage_return(&mut self) {
        self.term.carriage_return();
    }
    #[inline]
    fn linefeed(&mut self) {
        self.term.linefeed();
    }
    #[inline]
    fn bell(&mut self) {
        self.term.bell();
    }
    #[inline]
    fn substitute(&mut self) {
        self.term.substitute();
    }
    #[inline]
    fn newline(&mut self) {
        self.term.newline();
    }
    #[inline]
    fn set_horizontal_tabstop(&mut self) {
        self.term.set_horizontal_tabstop();
    }
    #[inline]
    fn scroll_up(&mut self, a0: usize) {
        self.term.scroll_up(a0);
    }
    #[inline]
    fn scroll_down(&mut self, a0: usize) {
        self.term.scroll_down(a0);
    }
    #[inline]
    fn insert_blank_lines(&mut self, a0: usize) {
        self.term.insert_blank_lines(a0);
    }
    #[inline]
    fn delete_lines(&mut self, a0: usize) {
        self.term.delete_lines(a0);
    }
    #[inline]
    fn erase_chars(&mut self, a0: usize) {
        self.term.erase_chars(a0);
    }
    #[inline]
    fn delete_chars(&mut self, a0: usize) {
        self.term.delete_chars(a0);
    }
    #[inline]
    fn move_backward_tabs(&mut self, count: u16) {
        self.term.move_backward_tabs(count);
    }
    #[inline]
    fn move_forward_tabs(&mut self, count: u16) {
        self.term.move_forward_tabs(count);
    }
    #[inline]
    fn save_cursor_position(&mut self) {
        self.term.save_cursor_position();
    }
    #[inline]
    fn restore_cursor_position(&mut self) {
        self.term.restore_cursor_position();
    }
    #[inline]
    fn clear_line(&mut self, mode: LineClearMode) {
        self.term.clear_line(mode);
    }
    #[inline]
    fn clear_screen(&mut self, mode: ClearMode) {
        self.term.clear_screen(mode);
    }
    #[inline]
    fn clear_tabs(&mut self, mode: TabulationClearMode) {
        self.term.clear_tabs(mode);
    }
    #[inline]
    fn set_tabs(&mut self, interval: u16) {
        self.term.set_tabs(interval);
    }
    #[inline]
    fn reset_state(&mut self) {
        self.term.reset_state();
    }
    #[inline]
    fn reverse_index(&mut self) {
        self.term.reverse_index();
    }
    #[inline]
    fn terminal_attribute(&mut self, attr: Attr) {
        self.term.terminal_attribute(attr);
    }
    #[inline]
    fn set_mode(&mut self, mode: Mode) {
        self.term.set_mode(mode);
    }
    #[inline]
    fn unset_mode(&mut self, mode: Mode) {
        self.term.unset_mode(mode);
    }
    #[inline]
    fn report_mode(&mut self, mode: Mode) {
        self.term.report_mode(mode);
    }
    #[inline]
    fn set_private_mode(&mut self, mode: PrivateMode) {
        self.term.set_private_mode(mode);
    }
    #[inline]
    fn unset_private_mode(&mut self, mode: PrivateMode) {
        self.term.unset_private_mode(mode);
    }
    #[inline]
    fn report_private_mode(&mut self, mode: PrivateMode) {
        self.term.report_private_mode(mode);
    }
    #[inline]
    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        self.term.set_scrolling_region(top, bottom);
    }
    #[inline]
    fn set_keypad_application_mode(&mut self) {
        self.term.set_keypad_application_mode();
    }
    #[inline]
    fn unset_keypad_application_mode(&mut self) {
        self.term.unset_keypad_application_mode();
    }
    #[inline]
    fn set_active_charset(&mut self, a0: CharsetIndex) {
        self.term.set_active_charset(a0);
    }
    #[inline]
    fn configure_charset(&mut self, a0: CharsetIndex, a1: StandardCharset) {
        self.term.configure_charset(a0, a1);
    }
    #[inline]
    fn set_color(&mut self, a0: usize, a1: Rgb) {
        self.term.set_color(a0, a1);
    }
    #[inline]
    fn dynamic_color_sequence(&mut self, a0: String, a1: usize, a2: &str) {
        self.term.dynamic_color_sequence(a0, a1, a2);
    }
    #[inline]
    fn reset_color(&mut self, a0: usize) {
        self.term.reset_color(a0);
    }
    #[inline]
    fn clipboard_store(&mut self, a0: u8, a1: &[u8]) {
        self.term.clipboard_store(a0, a1);
    }
    #[inline]
    fn clipboard_load(&mut self, a0: u8, a1: &str) {
        self.term.clipboard_load(a0, a1);
    }
    #[inline]
    fn decaln(&mut self) {
        self.term.decaln();
    }
    #[inline]
    fn push_title(&mut self) {
        self.term.push_title();
    }
    #[inline]
    fn pop_title(&mut self) {
        self.term.pop_title();
    }
    #[inline]
    fn text_area_size_pixels(&mut self) {
        self.term.text_area_size_pixels();
    }
    #[inline]
    fn text_area_size_chars(&mut self) {
        self.term.text_area_size_chars();
    }
    #[inline]
    fn set_hyperlink(&mut self, a0: Option<Hyperlink>) {
        self.term.set_hyperlink(a0);
    }
    #[inline]
    fn set_mouse_cursor_icon(&mut self, a0: ansi::cursor_icon::CursorIcon) {
        self.term.set_mouse_cursor_icon(a0);
    }
    #[inline]
    fn report_keyboard_mode(&mut self) {
        self.term.report_keyboard_mode();
    }
    #[inline]
    fn push_keyboard_mode(&mut self, mode: KeyboardModes) {
        self.term.push_keyboard_mode(mode);
    }
    #[inline]
    fn pop_keyboard_modes(&mut self, to_pop: u16) {
        self.term.pop_keyboard_modes(to_pop);
    }
    #[inline]
    fn set_keyboard_mode(&mut self, mode: KeyboardModes, behavior: KeyboardModesApplyBehavior) {
        self.term.set_keyboard_mode(mode, behavior);
    }
    #[inline]
    fn set_modify_other_keys(&mut self, mode: ModifyOtherKeys) {
        self.term.set_modify_other_keys(mode);
    }
    #[inline]
    fn report_modify_other_keys(&mut self) {
        self.term.report_modify_other_keys();
    }
    #[inline]
    fn set_scp(&mut self, char_path: ScpCharPath, update_mode: ScpUpdateMode) {
        self.term.set_scp(char_path, update_mode);
    }
}

/// Advance the parser with prompt/input tagging — the single call site the
/// I/O loop and tests share.
fn advance_tagged<T: EventListener>(
    parser: &mut ansi::Processor,
    marks: &mut Marks,
    term: &mut Term<T>,
    bytes: &[u8],
) {
    let mut handler = MarkingTerm { term, marks };
    parser.advance(&mut handler, bytes);
}

/// Channel endpoint handed to `Terminal` — mirrors the crate's
/// `EventLoopSender`: send a `Msg`, then wake the poller.
#[derive(Clone)]
struct IoSender {
    sender: Sender<Msg>,
    poll: Arc<Poller>,
}

impl IoSender {
    fn send(&self, msg: Msg) -> io::Result<()> {
        self.sender
            .send(msg)
            .map_err(|e| io::Error::new(ErrorKind::BrokenPipe, e.to_string()))?;
        self.poll.notify()
    }
}

/// `event::Notify` for `Event::PtyWrite` — the terminal asking to write
/// bytes back to the child (DSR/DA/device-attribute replies).
struct IoNotifier(IoSender);

impl Notify for IoNotifier {
    fn notify<B>(&self, bytes: B)
    where
        B: Into<Cow<'static, [u8]>>,
    {
        let bytes = bytes.into();
        // Terminal hangs if we send 0 bytes through.
        if bytes.is_empty() {
            return;
        }
        let _ = self.0.send(Msg::Input(bytes));
    }
}

/// Nonblocking channel receiver with a one-slot peek — mirrors the crate's
/// `PeekableReceiver` (crate-private upstream).
struct Peekable<T> {
    rx: Receiver<T>,
    peeked: Option<T>,
}

impl<T> Peekable<T> {
    fn new(rx: Receiver<T>) -> Self {
        Self { rx, peeked: None }
    }

    fn peek(&mut self) -> Option<&T> {
        if self.peeked.is_none() {
            self.peeked = self.rx.try_recv().ok();
        }
        self.peeked.as_ref()
    }

    fn recv(&mut self) -> Option<T> {
        self.peeked.take().or_else(|| self.rx.try_recv().ok())
    }
}

/// One buffered PTY write in flight (the upstream `Writing`).
struct Writing {
    source: Cow<'static, [u8]>,
    written: usize,
}

impl Writing {
    fn new(c: Cow<'static, [u8]>) -> Self {
        Self {
            source: c,
            written: 0,
        }
    }

    fn advance(&mut self, n: usize) {
        self.written += n;
    }

    fn remaining_bytes(&self) -> &[u8] {
        &self.source[self.written..]
    }

    fn finished(&self) -> bool {
        self.written >= self.source.len()
    }
}

/// Mutable I/O-loop state — the write queue (the upstream `State`, minus
/// the parser, which lives on the stack so marks and advances interleave).
#[derive(Default)]
struct IoState {
    write_list: VecDeque<Cow<'static, [u8]>>,
    writing: Option<Writing>,
}

impl IoState {
    fn ensure_next(&mut self) {
        if self.writing.is_none() {
            self.goto_next();
        }
    }

    fn goto_next(&mut self) {
        self.writing = self.write_list.pop_front().map(Writing::new);
    }

    fn take_current(&mut self) -> Option<Writing> {
        self.writing.take()
    }

    fn needs_write(&self) -> bool {
        self.writing.is_some() || !self.write_list.is_empty()
    }

    fn set_current(&mut self, new: Option<Writing>) {
        self.writing = new;
    }
}

/// The PTY I/O loop — a like-for-like port of `event_loop::EventLoop`'s
/// spawn body (poll on pty read/write + channel wake, child-exit drain,
/// sync-update timeout), with `pty_read` rewritten to feed the parser in
/// OSC-string-aligned segments so [`Marks`] can interleave `&mut Term`
/// work between advances.
struct IoLoop {
    poll: Arc<Poller>,
    pty: TapPty,
    rx: Peekable<Msg>,
    term: Arc<FairMutex<Term<EventProxy>>>,
    proxy: EventProxy,
    drain_on_exit: bool,
    marks: Marks,
    /// Rolling 5-byte window over PTY output — `CSI 21 t` (`title-report`)
    /// is swallowed by vte's own `('t', [])` dispatch, so it's matched on
    /// the raw byte stream before the parser sees it.
    csi21t_tail: u64,
    /// Collector for `\e[…h`/`\e[…l` — ANSI mode 2 (KAM keyboard lock)
    /// reaches the Handler as `Mode::Unknown(2)` and is dropped, so
    /// `vt-kam-allowed` needs the same raw-byte path as `title-report`.
    csi_mode_scan: CsiModeScan,
    /// Collector for `\e[8;rows;cols t` — vte's `('t', [])` arm only
    /// dispatches ops 14/18/22/23, so `vt-window-resize-allowed` sees
    /// op 8 on the raw bytes like the other scans.
    csi8t_scan: Csi8tScan,
}

/// Rolling `CSI <params> h|l` collector. `mode2_hit` reports whether the
/// completed sequence contained a bare `2` param (`\e[?2h` starts with
/// `?`, so private modes never match).
#[derive(Default)]
struct CsiModeScan {
    /// `ESC [` has been seen; collect param bytes until a final.
    collecting: bool,
    params: Vec<u8>,
}

/// Rolling `CSI 8 ; rows ; cols t` collector. `feed` returns
/// `Some((rows, cols))` on completion; a param of 0 or absent keeps
/// the current dimension (xterm semantics) — the consumer substitutes.
#[derive(Default)]
struct Csi8tScan {
    /// `ESC [` has been seen; collect param bytes until a final.
    collecting: bool,
    params: Vec<u8>,
}

impl Csi8tScan {
    fn feed(&mut self, b: u8) -> Option<(u16, u16)> {
        // ESC re-arms from any state.
        if b == 0x1b {
            self.collecting = false;
            self.params.clear();
            self.params.push(0x1b);
            return None;
        }
        if self.collecting {
            if (0x30..=0x3f).contains(&b) && self.params.len() < 16 {
                self.params.push(b);
                return None;
            }
            self.collecting = false;
            let hit = if b == b't' {
                parse_csi8t(&self.params)
            } else {
                None
            };
            self.params.clear();
            return hit;
        }
        if self.params.first() == Some(&0x1b) {
            if b == b'[' {
                self.collecting = true;
            }
            self.params.clear();
        }
        None
    }
}

/// `params` of a completed `CSI … t` — `8 ; rows ; cols` only;
/// `0`/missing params mean "keep that dimension".
fn parse_csi8t(params: &[u8]) -> Option<(u16, u16)> {
    let mut it = params.split(|&c| c == b';');
    if it.next()? != b"8" {
        return None;
    }
    let num = |p: Option<&[u8]>| -> u16 {
        p.unwrap_or(b"")
            .iter()
            .fold(0u32, |a, &c| {
                a.saturating_mul(10).saturating_add(u32::from(c - b'0'))
            })
            .min(u16::MAX as u32) as u16
    };
    let rows = num(it.next());
    let cols = num(it.next());
    (rows > 0 || cols > 0).then_some((rows, cols))
}

impl CsiModeScan {
    /// Feed one output byte; `Some(set)` when a KAM `\e[…2…]h` (set)
    /// or `l` (reset) completed.
    fn feed(&mut self, b: u8) -> Option<bool> {
        // ESC re-arms from any state — `ESC [ 2 ESC [ 2 h` still locks.
        if b == 0x1b {
            self.collecting = false;
            self.params.clear();
            self.params.push(0x1b);
            return None;
        }
        if self.collecting {
            if b == b'h' || b == b'l' {
                self.collecting = false;
                let hit = self.params.split(|&c| c == b';').any(|p| p == b"2");
                self.params.clear();
                return hit.then_some(b == b'h');
            }
            // params/intermediates only, and bounded — a giant or
            // malformed sequence abandons the collection.
            if (0x30..=0x3f).contains(&b) && self.params.len() < 32 {
                self.params.push(b);
            } else {
                self.collecting = false;
                self.params.clear();
            }
            return None;
        }
        if self.params.first() == Some(&0x1b) {
            if b == b'[' {
                self.collecting = true;
            }
            self.params.clear();
        }
        None
    }
}

impl IoLoop {
    fn new(
        terminal: Arc<FairMutex<Term<EventProxy>>>,
        event_proxy: EventProxy,
        pty: TapPty,
        drain_on_exit: bool,
        marks: Marks,
    ) -> io::Result<(Self, IoSender)> {
        let (tx, rx) = mpsc::channel();
        let poll: Arc<Poller> = Poller::new()?.into();
        let io = IoSender {
            sender: tx,
            poll: poll.clone(),
        };
        Ok((
            Self {
                poll,
                pty,
                rx: Peekable::new(rx),
                term: terminal,
                proxy: event_proxy,
                drain_on_exit,
                marks,
                csi21t_tail: 0,
                csi_mode_scan: CsiModeScan::default(),
                csi8t_scan: Csi8tScan::default(),
            },
            io,
        ))
    }

    /// Drain the control channel; `false` on Shutdown (mirrors upstream).
    fn drain_recv_channel(&mut self, state: &mut IoState) -> bool {
        while let Some(msg) = self.rx.recv() {
            match msg {
                Msg::Input(input) => state.write_list.push_back(input),
                Msg::Resize(window_size) => self.pty.on_resize(window_size),
                Msg::Shutdown => return false,
            }
        }
        true
    }

    /// Read+parse PTY output: stage raw bytes into the scanner, then advance
    /// the parser segment by segment — a tap event is dispatched with the
    /// lock held exactly where its string completed, and prompt/input rows
    /// are tagged right after each advance. Mirrors upstream `pty_read`'s
    /// lease + lock contention + wakeup accounting.
    fn pty_read(&mut self, parser: &mut ansi::Processor, seg: &mut [u8]) -> io::Result<()> {
        // Reserve the next terminal lock for PTY reading.
        let _terminal_lease = Some(self.term.lease());
        let mut terminal = None;
        let mut processed = 0;

        'fill: loop {
            // Drain every complete segment the scanner has staged.
            while self.pty.reader().scanner.has_pending() {
                let term = match &mut terminal {
                    Some(term) => term,
                    // Block for the lock rather than abandon the staged
                    // bytes: they were consumed from the fd already, so no
                    // fd readability will ever re-enter this loop for
                    // them — a small output (a paste echo) left here would
                    // strand until unrelated input arrived (#74). The
                    // lease held above bounds the wait to the current
                    // holder's critical section: no new fair lock can be
                    // acquired while it lives, so the holder is the only
                    // critical section ahead of us, and none of those
                    // waits on this thread. (Upstream's try-lock retry is
                    // a spin for the same wait; blocking is that latency
                    // without the burned core.)
                    None => terminal.insert(self.term.lock_unfair()),
                };

                let t = Instant::now();
                let (n, events) = self.pty.reader().scanner.take(seg);
                self.pty.reader().stat_take_ns += t.elapsed().as_nanos() as u64;
                if n == 0 && events.is_empty() {
                    break;
                }
                // `title-report` + `vt-kam-allowed`: `\x1b[21t` never
                // reaches the Handler (vte's `('t', [])` arm only
                // dispatches 14/18/22/23), and KAM `CSI 2 h`/`l`
                // arrives as `Mode::Unknown(2)` — both are matched on
                // the raw output bytes here.
                let title_scan = self.proxy.title_report_enabled();
                let kam_scan = self.proxy.kam_allowed();
                let resize_scan = self.proxy.window_resize_allowed();
                if title_scan || kam_scan || resize_scan {
                    for &b in &seg[..n] {
                        if title_scan {
                            self.csi21t_tail = (self.csi21t_tail << 8) | u64::from(b);
                            // `ESC [ 2 1 t`
                            if self.csi21t_tail & 0xff_ffff_ffff == 0x1b_5b_32_31_74 {
                                self.proxy.maybe_report_title();
                            }
                        }
                        if kam_scan && let Some(set) = self.csi_mode_scan.feed(b) {
                            self.proxy.set_kam_locked(set);
                        }
                        if resize_scan && let Some((rows, cols)) = self.csi8t_scan.feed(b) {
                            self.proxy.window_resize_request(rows, cols);
                        }
                    }
                }
                advance_tagged(parser, &mut self.marks, &mut *term, &seg[..n]);
                for ev in &events {
                    self.marks.dispatch(&mut *term, ev);
                }
                if std::env::var_os("HYDRO_SNIFF").is_some() && n > 0 {
                    use std::io::Write as _;
                    let mut f = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(format!("/tmp/sniff-{:?}.bin", std::thread::current().id()))
                        .unwrap();
                    let ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis();
                    let _ = f.write_all(format!("<<MS:{ms}>>").as_bytes());
                    let _ = f.write_all(&seg[..n]);
                    let _ = f.write_all(b"\n---SNIFF-SEG---\n");
                }
                processed += n;
                if processed >= MAX_LOCKED_READ {
                    break 'fill;
                }
            }

            // Stage more raw bytes.
            let t = Instant::now();
            match self.pty.reader().stage() {
                Ok(0) => break 'fill,
                Ok(got) => {
                    let reader = self.pty.reader();
                    reader.stat_read_ns += t.elapsed().as_nanos() as u64;
                    reader.stat_bytes += got as u64;
                    reader.report_stats();
                    continue 'fill;
                }
                Err(err) => match err.kind() {
                    ErrorKind::Interrupted | ErrorKind::WouldBlock => break 'fill,
                    _ => return Err(err),
                },
            }
        }

        // Queue terminal redraw unless all processed bytes were synchronized.
        if parser.sync_bytes_count() < processed && processed > 0 {
            self.proxy.send_event(Event::Wakeup);
        }

        Ok(())
    }

    /// Flush queued PTY writes — verbatim port of upstream `pty_write`.
    fn pty_write(&mut self, state: &mut IoState) -> io::Result<()> {
        state.ensure_next();

        'write_many: while let Some(mut current) = state.take_current() {
            'write_one: loop {
                match self.pty.writer().write(current.remaining_bytes()) {
                    Ok(0) => {
                        state.set_current(Some(current));
                        break 'write_many;
                    }
                    Ok(n) => {
                        current.advance(n);
                        if current.finished() {
                            state.goto_next();
                            break 'write_one;
                        }
                    }
                    Err(err) => {
                        state.set_current(Some(current));
                        match err.kind() {
                            ErrorKind::Interrupted | ErrorKind::WouldBlock => break 'write_many,
                            _ => return Err(err),
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn spawn(mut self) -> std::thread::JoinHandle<(Self, IoState)> {
        alacritty_terminal::thread::spawn_named("PTY reader", move || {
            let mut state = IoState::default();
            let mut parser = ansi::Processor::new();
            let mut seg = [0u8; 65536];

            let poll_opts = PollMode::Level;
            let mut interest = PollingEvent::readable(0);

            // Register TTY through EventedRW interface.
            if let Err(err) = unsafe { self.pty.register(&self.poll, interest, poll_opts) } {
                tracing::error!("io loop registration error: {err}");
                return (self, state);
            }

            let mut events = Events::with_capacity(NonZeroUsize::new(1024).unwrap());

            'event_loop: loop {
                // Bytes staged in the scanner but not yet parsed no longer
                // sit in the fd, so they produce no readability event: a
                // read quantum (MAX_LOCKED_READ) can end mid-stream after
                // the fd drained, and fd readiness for those bytes never
                // comes. They must neither let the loop sleep nor be read
                // as a synchronized-update timeout.
                let scanner_pending = self.pty.reader().scanner.has_pending();

                // Wakeup the loop when a synchronized update timeout hits.
                let handler: &ansi::StdSyncHandler = parser.sync_timeout();
                let timeout = if scanner_pending {
                    Some(std::time::Duration::ZERO)
                } else {
                    handler
                        .sync_timeout()
                        .map(|st| st.saturating_duration_since(Instant::now()))
                };

                events.clear();
                if let Err(err) = self.poll.wait(&mut events, timeout) {
                    match err.kind() {
                        ErrorKind::Interrupted => continue,
                        _ => {
                            tracing::error!("io loop polling error: {err}");
                            break 'event_loop;
                        }
                    }
                }

                // Handle synchronized update timeout — which a
                // scanner-pending wakeup is not: those bytes are still
                // flowing through the parser, so the program has not
                // abandoned its synchronized update.
                if events.is_empty() && self.rx.peek().is_none() && !scanner_pending {
                    parser.stop_sync(&mut *self.term.lock());
                    self.proxy.send_event(Event::Wakeup);
                    continue;
                }

                // Handle channel events, if there are any.
                if !self.drain_recv_channel(&mut state) {
                    break;
                }

                // Staged bytes drive the read exactly like fd readability.
                // One read per iteration either way, so the channel and
                // PTY writes stay serviced between quanta.
                let mut readable = scanner_pending;
                let mut writable = false;

                for event in events.iter() {
                    match event.key {
                        PTY_CHILD_EVENT_TOKEN => {
                            if let Some(ChildEvent::Exited(status)) = self.pty.next_child_event() {
                                if let Some(status) = status {
                                    self.proxy.send_event(Event::ChildExit(status));
                                }
                                if self.drain_on_exit {
                                    let _ = self.pty_read(&mut parser, &mut seg);
                                }
                                self.term.lock().exit();
                                self.proxy.send_event(Event::Wakeup);
                                break 'event_loop;
                            }
                        }
                        PTY_READ_WRITE_TOKEN => {
                            if event.is_interrupt() {
                                // Don't try to do I/O on a dead PTY.
                                continue;
                            }
                            readable |= event.readable;
                            writable |= event.writable;
                        }
                        _ => (),
                    }
                }

                if readable && let Err(err) = self.pty_read(&mut parser, &mut seg) {
                    // On Linux, a `read` on the master side of a PTY can
                    // fail with `EIO` if the client side hangs up. In that
                    // case, just loop back round for the inevitable
                    // `Exited` event — skipping the write, which would
                    // only fail the same way.
                    let dead_slave =
                        cfg!(target_os = "linux") && err.raw_os_error() == Some(libc::EIO);
                    if dead_slave {
                        writable = false;
                    } else {
                        tracing::error!("pty read error: {err}");
                        break 'event_loop;
                    }
                }

                if writable && let Err(err) = self.pty_write(&mut state) {
                    tracing::error!("pty write error: {err}");
                    break 'event_loop;
                }

                // Register write interest if necessary.
                let needs_write = state.needs_write();
                if needs_write != interest.writable {
                    interest.writable = needs_write;

                    // Re-register with new interest.
                    self.pty
                        .reregister(&self.poll, interest, poll_opts)
                        .unwrap();
                }
            }

            // The evented instances are not dropped here so deregister them explicitly.
            let _ = self.pty.deregister(&self.poll);

            (self, state)
        })
    }
}

/// Merge ZWJ-joined scalars into single cells.
///
/// `alacritty_terminal` stores each scalar of a ZWJ sequence in its own
/// cell: U+200D lands on the previous cell's zerowidth list, but the next
/// base scalar opens a new (usually wide) cell pair, so a family emoji such
/// as 👨‍👩‍👧 occupies six cells instead of the two its grapheme needs —
/// and every terminal reporting cursor or cell geometry disagrees with the
/// app that wrote it. Rejoin the sequence here: while a cell's zerowidth
/// chain still ends in U+200D, fold the following scalar cell into it, then
/// shift the row's remaining cells left so the cluster occupies exactly the
/// width of its head scalar. Runs over the display rows only, each pump —
/// a pathological program paying for all 24x(N) scans is still microseconds.
pub fn fixup_graphemes<T: EventListener>(term: &mut Term<T>) {
    use alacritty_terminal::index::Line;
    use alacritty_terminal::term::cell::Flags;

    let grid = term.grid_mut();
    let lines = grid.screen_lines();
    let columns = grid.columns();
    let cursor_line = grid.cursor.point.line;

    for l in 0..lines {
        let line = Line(l as i32);
        let row_len = grid[line].len();
        if row_len != columns {
            continue;
        }

        // Fast check: does any cell in this row end a zerowidth chain on
        // U+200D? Scanning zerowidth is cheaper than reconstructing rows.
        let has_zwj = (0..columns).any(|c| {
            grid[line][alacritty_terminal::index::Column(c)]
                .zerowidth()
                .is_some_and(|zw| zw.last() == Some(&'\u{200D}'))
        });
        if !has_zwj {
            continue;
        }

        // Compact the row: copy cells left to right into `out`; a cell whose
        // zerowidth chain ends in U+200D absorbs the following scalar cells
        // (each donating its base char and its own zerowidth list) until the
        // chain no longer asks for a continuation. Pair cells (wide-char
        // spacers) travel with their head cell; consumed donors contribute
        // nothing, and the row is padded out with cursor-template blanks.
        let mut out: Vec<alacritty_terminal::term::cell::Cell> = Vec::with_capacity(columns);
        // orig real-cell index of each consumed donor cell, for cursor fixup.
        let mut consumed: Vec<(usize, usize)> = Vec::new(); // (orig_col, cell_width)
        let mut col = 0usize;
        while col < columns {
            let cell = grid[line][alacritty_terminal::index::Column(col)].clone();
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let head_i = out.len();
            out.push(cell);

            // Copy the spacer that completes a wide pair.
            if wide && col + 1 < columns {
                out.push(grid[line][alacritty_terminal::index::Column(col + 1)].clone());
            }
            let mut next = col + if wide { 2 } else { 1 };

            // While the head's chain ends in U+200D, absorb the next scalar.
            loop {
                let ends_zwj = out[head_i]
                    .zerowidth()
                    .is_some_and(|zw| zw.last() == Some(&'\u{200D}'));
                if !ends_zwj || next >= columns {
                    break;
                }
                let donor_col = next;
                let donor = grid[line][alacritty_terminal::index::Column(donor_col)].clone();
                let donor_wide = donor.flags.contains(Flags::WIDE_CHAR);
                // Do not absorb a bare spacer or an untouched blank tail.
                if donor.c == ' ' && donor.zerowidth().is_none_or(|zw| zw.is_empty()) {
                    break;
                }
                let head = &mut out[head_i];
                head.push_zerowidth(donor.c);
                if let Some(zw) = donor.zerowidth() {
                    for c in zw {
                        head.push_zerowidth(*c);
                    }
                }
                consumed.push((donor_col, if donor_wide { 2 } else { 1 }));
                next = donor_col + if donor_wide { 2 } else { 1 };
            }
            col = next;
        }

        if consumed.is_empty() {
            continue;
        }

        // Pad the compacted row with blanks matching the cursor template.
        while out.len() < columns {
            out.push(grid.cursor.template.clone());
        }

        // Rewrite the row in place.
        for (c, cell) in out.into_iter().enumerate() {
            grid[line][alacritty_terminal::index::Column(c)] = cell;
        }

        // Re-anchor the cursor: the written prefix shrank by the cells the
        // merges consumed before the cursor's original column.
        if cursor_line == line {
            let old_col = grid.cursor.point.column.0;
            let shrink: usize = consumed
                .iter()
                .filter(|(c, _)| *c < old_col)
                .map(|(_, w)| *w)
                .sum();
            let new_col = old_col.saturating_sub(shrink);
            grid.cursor.point.column = alacritty_terminal::index::Column(new_col);
            grid.cursor.input_needs_wrap = grid.cursor.input_needs_wrap && new_col + 1 >= columns;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ShellFeatures;

    /// `vt-kam-allowed`: the raw-byte CSI scanner reports KAM set/reset
    /// on `\e[2h`/`\e[2l`, handles multi-param forms, and never matches
    /// DEC private mode `\e[?2h` or `CSI 21 t` (`title-report`).
    #[test]
    fn csi_mode_scan_kam() {
        let mut s = CsiModeScan::default();
        let mut feed = |bytes: &[u8]| {
            let mut out = None;
            for &b in bytes {
                if let Some(v) = s.feed(b) {
                    out = Some(v);
                }
            }
            out
        };
        assert_eq!(feed(b"\x1b[2h"), Some(true));
        assert_eq!(feed(b"\x1b[2l"), Some(false));
        // Multi-param: `\e[2;4h` sets both; `?2` (DECSET) is not KAM.
        assert_eq!(feed(b"\x1b[2;4h"), Some(true));
        assert_eq!(feed(b"\x1b[?2h"), None);
        assert_eq!(feed(b"\x1b[?2l"), None);
        assert_eq!(feed(b"\x1b[4h"), None);
        assert_eq!(feed(b"\x1b[12h"), None);
        assert_eq!(feed(b"\x1b[21t"), None);
        // Abandoned sequences never match.
        assert_eq!(feed(b"\x1b[2x\x1b[2h"), Some(true));
        // ESC-ESC-[ self-re-sync.
        assert_eq!(feed(b"\x1b\x1b[2l"), Some(false));
    }

    /// Prompt-mark escapes injected into PS1/PS0 must be wrapped in the
    /// shell's non-printing markers (`\[ \]` for bash, `%{ %}` for zsh) or
    /// readline counts the OSC bytes toward prompt width and corrupts
    /// multi-line redisplay (overwrites, stray cursor offsets).
    #[test]
    fn bash_prompt_marks_are_zero_width() {
        let rc = bash_rc(
            &ShellFeatures {
                title: false,
                cursor: false,
                sudo: false,
            },
            false,
        );
        assert!(rc.contains(r#"PS1='\[\e]133;B\e\\\]'"#));
        assert!(rc.contains(r#"PS0='\[\e]133;C\e\\\]'"#));
        // bash repaints only the last prompt row on SIGWINCH — match the
        // reference's `redraw=last` so resize clearing never blanks rows
        // the shell will not rewrite.
        assert!(rc.contains("133;A;redraw=last"));
    }

    #[test]
    fn bash_integration_feature_blocks() {
        let none = bash_rc(
            &ShellFeatures {
                title: false,
                cursor: false,
                sudo: false,
            },
            false,
        );
        assert!(!none.contains("\\e]0;"));
        assert!(!none.contains("sudo()"));
        assert!(!none.contains(".bash_profile"));
        let all = bash_rc(
            &ShellFeatures {
                title: true,
                cursor: true,
                sudo: true,
            },
            true,
        );
        assert!(all.contains("\\e]0;\\u@\\h:\\w\\a"));
        assert!(all.contains("\\e[5 q"));
        assert!(all.contains("sudo()"));
        assert!(all.contains(".bash_profile"));
    }

    #[test]
    fn macos_default_shells_launch_as_login_shells() {
        use crate::config::ShellIntegration;

        let features = ShellFeatures {
            title: true,
            cursor: true,
            sudo: true,
        };
        let (zsh_prog, zsh_args, zsh_env) = shell_command_with_integration(
            "/bin/zsh".into(),
            ShellIntegration::Detect,
            features,
            true,
        );
        assert_eq!(zsh_prog, "/bin/zsh");
        assert_eq!(zsh_args, ["-l"]);
        assert!(zsh_env.contains_key("ZDOTDIR"));

        let (_, zsh_none_args, zsh_none_env) = shell_command_with_integration(
            "/bin/zsh".into(),
            ShellIntegration::None,
            features,
            true,
        );
        assert_eq!(zsh_none_args, ["-l"]);
        assert!(zsh_none_env.is_empty());

        let (_, zsh_linux_args, _) = shell_command_with_integration(
            "/bin/zsh".into(),
            ShellIntegration::Detect,
            features,
            false,
        );
        assert!(zsh_linux_args.is_empty());

        let (_, fish_mac_args, _) = shell_command_with_integration(
            "/opt/homebrew/bin/fish".into(),
            ShellIntegration::Detect,
            features,
            true,
        );
        assert_eq!(fish_mac_args[0], "-l");
        assert_eq!(fish_mac_args[1], "-C");

        let (_, fish_linux_args, _) = shell_command_with_integration(
            "/usr/bin/fish".into(),
            ShellIntegration::Detect,
            features,
            false,
        );
        assert_eq!(fish_linux_args[0], "-C");

        let (_, bash_mac_none_args, _) = shell_command_with_integration(
            "/bin/bash".into(),
            ShellIntegration::None,
            features,
            true,
        );
        assert_eq!(bash_mac_none_args, ["-l"]);
    }

    #[test]
    fn zsh_prompt_marks_are_zero_width() {
        // The reference zsh integration embeds its marks in PS1 so every
        // zle redisplay — reset-prompt, the SIGWINCH repaint — re-emits
        // them (ghostty-integration:124-161): A at the head, B at the
        // tail, continuations via `133;P;k=s`. `redraw=last` declares
        // zsh's deferred WINCH repaint honestly (same class as bash's
        // `redraw=last`): only the displaced cursor row may be cleared.
        let rc = zsh_rc(&ShellFeatures {
            title: false,
            cursor: false,
            sudo: false,
        });
        assert!(rc.contains(r#"$'%{\e]133;A;cl=line;redraw=last\a%}'"#));
        assert!(rc.contains("${__hydro_markA}${PS1}${__hydro_markB}"));
        assert!(rc.contains(r#"$'%{\e]133;P;k=s\a%}'"#));
        assert!(rc.contains(r#"$'%{\e]133;B\a%}'"#));
        // A repainted prompt re-marks via `133;P;k=i` when PS1 was
        // rewritten after precmd (ghostty-integration:269-281).
        assert!(rc.contains("133;P;k=i"));
    }

    #[test]
    fn zsh_integration_feature_blocks() {
        let none = zsh_rc(&ShellFeatures {
            title: false,
            cursor: false,
            sudo: false,
        });
        assert!(!none.contains("__hydro_title_precmd"));
        assert!(!none.contains("__hydro_cursor_precmd"));
        assert!(!none.contains("sudo()"));

        let all = zsh_rc(&ShellFeatures {
            title: true,
            cursor: true,
            sudo: true,
        });
        assert!(all.contains("__hydro_title_precmd"));
        assert!(all.contains(r"\e]2;%n@%m:%~\a"));
        assert!(all.contains("__hydro_title_preexec"));
        assert!(all.contains("__hydro_cursor_precmd"));
        assert!(all.contains(r"\e[5 q"));
        assert!(all.contains(r"\e[0 q"));
        assert!(all.contains("sudo()"));
        assert!(all.contains("TERMINFO"));
    }

    #[test]
    fn zsh_integration_preserves_zdotdir_and_writes_shims() {
        let env_with_orig = zsh_integration_env(
            "/tmp/hydroterm/zsh".to_owned(),
            Some("/Users/test/.config/zsh".to_owned()),
        );
        assert_eq!(
            env_with_orig.get("ZDOTDIR").map(String::as_str),
            Some("/tmp/hydroterm/zsh")
        );
        assert_eq!(
            env_with_orig
                .get("HYDROTERM_ORIG_ZDOTDIR")
                .map(String::as_str),
            Some("/Users/test/.config/zsh")
        );

        let env_without_orig = zsh_integration_env("/tmp/hydroterm/zsh".to_owned(), None);
        assert_eq!(
            env_without_orig.get("ZDOTDIR").map(String::as_str),
            Some("/tmp/hydroterm/zsh")
        );
        assert!(!env_without_orig.contains_key("HYDROTERM_ORIG_ZDOTDIR"));

        let env_self = zsh_integration_env(
            "/tmp/hydroterm/zsh".to_owned(),
            Some("/tmp/hydroterm/zsh".to_owned()),
        );
        assert!(!env_self.contains_key("HYDROTERM_ORIG_ZDOTDIR"));

        let dir = std::env::temp_dir().join(format!(
            "hydroterm-zsh-test-{}-{}",
            std::process::id(),
            sniff_ms()
        ));
        let features = ShellFeatures {
            title: true,
            cursor: true,
            sudo: true,
        };
        write_zsh_integration_dir(&dir, &features).expect("write zsh integration dir");
        let zshenv = std::fs::read_to_string(dir.join(".zshenv")).unwrap();
        let zprofile = std::fs::read_to_string(dir.join(".zprofile")).unwrap();
        let zshrc = std::fs::read_to_string(dir.join(".zshrc")).unwrap();
        let zlogin = std::fs::read_to_string(dir.join(".zlogin")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(zshenv.contains("HYDROTERM_ORIG_ZDOTDIR"));
        assert!(zshenv.contains("${ZDOTDIR:-$HOME}/.zshenv"));
        assert!(zprofile.contains("HYDROTERM_ORIG_ZDOTDIR"));
        assert!(zprofile.contains("${ZDOTDIR:-$HOME}/.zprofile"));
        assert!(zshrc.contains("unset HYDROTERM_ORIG_ZDOTDIR"));
        assert!(zshrc.contains("unset ZDOTDIR"));
        assert!(zshrc.contains("${ZDOTDIR:-$HOME}/.zshrc"));
        assert!(zlogin.contains("unset HYDROTERM_ORIG_ZDOTDIR"));
        assert!(zlogin.contains("${ZDOTDIR:-$HOME}/.zlogin"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn zsh_integration_runs_and_restores_zdotdir_in_zsh() {
        use std::process::Command;

        let root = std::env::temp_dir().join(format!(
            "hydroterm-zsh-live-{}-{}",
            std::process::id(),
            sniff_ms()
        ));
        let hydro_zdotdir = root.join("hydro");
        let user_zdotdir = root.join("user");
        std::fs::create_dir_all(&user_zdotdir).unwrap();
        std::fs::write(user_zdotdir.join(".zshenv"), "USER_ZSHENV=1\n").unwrap();
        std::fs::write(user_zdotdir.join(".zprofile"), "USER_ZPROFILE=1\n").unwrap();
        std::fs::write(user_zdotdir.join(".zshrc"), "USER_ZSHRC=1\n").unwrap();
        std::fs::write(user_zdotdir.join(".zlogin"), "USER_ZLOGIN=1\n").unwrap();

        let features = ShellFeatures {
            title: true,
            cursor: true,
            sudo: true,
        };
        write_zsh_integration_dir(&hydro_zdotdir, &features).unwrap();

        // Interactive login shell with custom ZDOTDIR: every user file runs,
        // ZDOTDIR is restored to user_zdotdir, and HYDROTERM_ORIG_ZDOTDIR is unset.
        let out = Command::new("/bin/zsh")
            .args([
                "-il",
                "-c",
                "print -r -- \"env=$USER_ZSHENV prof=$USER_ZPROFILE rc=$USER_ZSHRC login=$USER_ZLOGIN zdot=${ZDOTDIR-UNSET} orig=${HYDROTERM_ORIG_ZDOTDIR-UNSET}\"",
            ])
            .env("HOME", &root)
            .env("ZDOTDIR", &hydro_zdotdir)
            .env("HYDROTERM_ORIG_ZDOTDIR", &user_zdotdir)
            .output()
            .expect("spawn /bin/zsh");
        assert!(
            out.status.success(),
            "zsh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(&format!(
                "env=1 prof=1 rc=1 login=1 zdot={} orig=UNSET",
                user_zdotdir.display()
            )),
            "unexpected zsh output: {stdout:?}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        // Interactive login shell with no prior ZDOTDIR: ZDOTDIR is unset and
        // $HOME startup files are sourced.
        std::fs::write(root.join(".zprofile"), "HOME_ZPROFILE=1\n").unwrap();
        let out = Command::new("/bin/zsh")
            .args([
                "-il",
                "-c",
                "print -r -- \"home_prof=$HOME_ZPROFILE zdot=${ZDOTDIR-UNSET} orig=${HYDROTERM_ORIG_ZDOTDIR-UNSET}\"",
            ])
            .env("HOME", &root)
            .env("ZDOTDIR", &hydro_zdotdir)
            .env_remove("HYDROTERM_ORIG_ZDOTDIR")
            .output()
            .expect("spawn /bin/zsh");
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            out.status.success(),
            "zsh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("home_prof=1 zdot=UNSET orig=UNSET"),
            "unexpected zsh output: {stdout:?}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_process_name_resolves_current_process() {
        let name = process_name(std::process::id() as libc::pid_t)
            .expect("current process name must resolve on macOS");
        assert!(!name.is_empty());
        assert!(!name.starts_with("process "));
        assert_eq!(process_name(-1), None);
    }

    #[test]
    fn macos_utf8_locale_fallback_cases() {
        assert_eq!(
            macos_utf8_locale_fallback(None, None, None),
            vec![("LANG", "en_US.UTF-8")]
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, None, Some("")),
            vec![("LANG", "en_US.UTF-8")]
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, None, Some("C")),
            vec![("LANG", "en_US.UTF-8")]
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, None, Some("POSIX")),
            vec![("LANG", "en_US.UTF-8")]
        );
        assert_eq!(
            macos_utf8_locale_fallback(Some("en_US.UTF-8"), Some("C"), Some("C")),
            Vec::new()
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, Some("UTF-8"), None),
            Vec::new()
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, None, Some("ja_JP.utf8")),
            Vec::new()
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, Some("C"), Some("en_US.UTF-8")),
            vec![("LC_CTYPE", "UTF-8")]
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, Some("POSIX"), None),
            vec![("LC_CTYPE", "UTF-8"), ("LANG", "en_US.UTF-8")]
        );
        assert_eq!(
            macos_utf8_locale_fallback(None, None, Some("fr_FR.ISO8859-1")),
            vec![("LC_CTYPE", "UTF-8")]
        );
        assert_eq!(
            macos_utf8_locale_fallback(Some("C"), None, None),
            vec![("LC_ALL", ""), ("LANG", "en_US.UTF-8")]
        );
    }

    #[test]
    fn last_output_marks_record_column_and_pending_wrap() {
        use crate::osctap::OscScanner;

        let mut term = Term::new(Config::default(), &Sz(6, 5), VoidListener);
        let (sink, _rx) = mpsc::channel();
        let mut marks = Marks {
            sem: Arc::new(Mutex::new(SemKind::Output)),
            prompt_marks: Arc::new(std::sync::Mutex::new(Vec::new())),
            last_output: Arc::new(Mutex::new(None)),
            redraw: Arc::new(Mutex::new(ShellRedraw::True)),
            command_started_at: Arc::new(Mutex::new(None)),
            sink,
        };
        let mut scanner = OscScanner::new();
        let mut parser: Processor = Processor::new();
        let mut seg = [0u8; 65536];

        let mut feed_bytes = |bytes: &[u8]| {
            scanner.feed(bytes);
            while scanner.has_pending() {
                let (n, events) = scanner.take(&mut seg);
                if n == 0 && events.is_empty() {
                    break;
                }
                advance_tagged(&mut parser, &mut marks, &mut term, &seg[..n]);
                for ev in &events {
                    marks.dispatch(&mut term, ev);
                }
            }
        };

        // Full 5-column row with no trailing newline sets pending wrap;
        // `D` must record col == 5 (past the last cell), not 4.
        feed_bytes(b"\x1b]133;C\x07abcde\x1b]133;D;0\x07");
        assert_eq!(
            *marks.last_output.lock().unwrap(),
            Some(OutputSpan {
                start: OutputMark {
                    abs_line: 0,
                    col: 0
                },
                end: Some(OutputMark {
                    abs_line: 0,
                    col: 5
                }),
            })
        );
    }

    // -- semantic marks ------------------------------------------------------

    /// One read chunk carrying `out\r\n` + `133;A` + `PS1$ ` + `133;B` must
    /// tag exactly the prompt row — the mark fires at the string's exact
    /// stream position, with the `Term` already advanced past the bytes
    /// that precede it in the same chunk (the r29 split-point property).
    #[test]
    fn prompt_mark_split_point() {
        use crate::osctap::OscScanner;

        let mut term = Term::new(Config::default(), &Sz(24, 80), VoidListener);
        let (sink, _rx) = mpsc::channel();
        let mut marks = Marks {
            sem: Arc::new(Mutex::new(SemKind::Output)),
            prompt_marks: Arc::new(std::sync::Mutex::new(Vec::new())),
            last_output: Arc::new(Mutex::new(None)),
            redraw: Arc::new(Mutex::new(ShellRedraw::True)),
            command_started_at: Arc::new(Mutex::new(None)),
            sink,
        };
        let mut scanner = OscScanner::new();
        let mut parser: Processor = Processor::new();
        let mut seg = [0u8; 65536];

        // A single read chunk: output line, the A mark, the prompt text,
        // then the B mark — all in one PTY buffer.
        scanner.feed(b"out\r\n\x1b]133;A\x07PS1$ \x1b]133;B\x07");
        while scanner.has_pending() {
            let (n, events) = scanner.take(&mut seg);
            if n == 0 && events.is_empty() {
                break;
            }
            advance_tagged(&mut parser, &mut marks, &mut term, &seg[..n]);
            for ev in &events {
                marks.dispatch(&mut term, ev);
            }
        }

        let row_marked = |term: &Term<VoidListener>, l: i32| {
            (0..80).any(|c| term.grid()[Line(l)][Column(c)].flags.contains(PROMPT_MARK))
        };
        // Exactly the cells the prompt write touched carry the mark.
        for c in 0..5 {
            assert!(term.grid()[Line(1)][Column(c)].flags.contains(PROMPT_MARK));
        }
        assert!(!term.grid()[Line(1)][Column(5)].flags.contains(PROMPT_MARK));
        assert!(!row_marked(&term, 0), "output row must stay untagged");
        assert!(row_marked(&term, 1), "prompt row must be tagged");
        assert!(!row_marked(&term, 2), "row below must stay untagged");
        // The mark row recorded at A is the prompt row, not the stale cursor.
        assert_eq!(marks.prompt_marks.lock().unwrap().as_slice(), &[1]);
    }

    /// Prompt on the bottom row, input wraps and scrolls the screen: the
    /// marks are set by the writes themselves, so the scrolled-up prompt
    /// row and the new input row — and only those — stay tagged.
    #[test]
    fn prompt_mark_scroll_wrap() {
        use crate::osctap::OscScanner;

        let mut term = Term::new(Config::default(), &Sz(4, 8), VoidListener);
        let (sink, _rx) = mpsc::channel();
        let mut marks = Marks {
            sem: Arc::new(Mutex::new(SemKind::Output)),
            prompt_marks: Arc::new(std::sync::Mutex::new(Vec::new())),
            last_output: Arc::new(Mutex::new(None)),
            redraw: Arc::new(Mutex::new(ShellRedraw::True)),
            command_started_at: Arc::new(Mutex::new(None)),
            sink,
        };
        let mut scanner = OscScanner::new();
        let mut parser: Processor = Processor::new();
        let mut seg = [0u8; 65536];

        let feed = |scanner: &mut OscScanner,
                    parser: &mut Processor,
                    marks: &mut Marks,
                    term: &mut Term<VoidListener>,
                    seg: &mut [u8],
                    bytes: &[u8]| {
            scanner.feed(bytes);
            while scanner.has_pending() {
                let (n, events) = scanner.take(seg);
                if n == 0 && events.is_empty() {
                    break;
                }
                advance_tagged(parser, marks, term, &seg[..n]);
                for ev in &events {
                    marks.dispatch(term, ev);
                }
            }
        };

        // Fill the screen so the prompt lands on the last row.
        feed(
            &mut scanner,
            &mut parser,
            &mut marks,
            &mut term,
            &mut seg,
            b"o1\r\no2\r\no3\r\n",
        );
        feed(
            &mut scanner,
            &mut parser,
            &mut marks,
            &mut term,
            &mut seg,
            b"\x1b]133;A\x07P$ \x1b]133;B\x07",
        );
        assert_eq!(term.grid().cursor.point.line.0, 3);
        // Input wraps past the last column → the screen scrolls.
        feed(
            &mut scanner,
            &mut parser,
            &mut marks,
            &mut term,
            &mut seg,
            b"abcdef",
        );

        // After the scroll: row 2 holds the prompt text, row 3 the wrapped
        // input tail — only those rows may carry a mark.
        let row_marked = |term: &Term<VoidListener>, l: i32| {
            (0..8).any(|c| term.grid()[Line(l)][Column(c)].flags.contains(PROMPT_MARK))
        };
        assert!(
            !row_marked(&term, 0),
            "scrolled output row must stay untagged"
        );
        assert!(
            !row_marked(&term, 1),
            "scrolled output row must stay untagged"
        );
        assert!(row_marked(&term, 2), "prompt row must be tagged");
        assert!(row_marked(&term, 3), "input row must be tagged");
    }

    /// Split-resize on a `redraw=last` shell (bash): only the cursor's row —
    /// the live prompt row — may be blanked; the wrapped input line, the
    /// command output and every row above must survive reflow.
    #[test]
    fn resize_last_redraw_keeps_content() {
        use crate::osctap::OscScanner;

        let mut term = Term::new(Config::default(), &Sz(15, 44), VoidListener);
        let (sink, _rx) = mpsc::channel();
        let mut marks = Marks {
            sem: Arc::new(Mutex::new(SemKind::Output)),
            prompt_marks: Arc::new(std::sync::Mutex::new(Vec::new())),
            last_output: Arc::new(Mutex::new(None)),
            redraw: Arc::new(Mutex::new(ShellRedraw::True)),
            command_started_at: Arc::new(Mutex::new(None)),
            sink,
        };
        let mut scanner = OscScanner::new();
        let mut parser: Processor = Processor::new();
        let mut seg = [0u8; 65536];

        let feed = |scanner: &mut OscScanner,
                    parser: &mut Processor,
                    marks: &mut Marks,
                    term: &mut Term<VoidListener>,
                    seg: &mut [u8],
                    bytes: &[u8]| {
            scanner.feed(bytes);
            while scanner.has_pending() {
                let (n, events) = scanner.take(seg);
                if n == 0 && events.is_empty() {
                    break;
                }
                advance_tagged(parser, marks, term, &seg[..n]);
                for ev in &events {
                    marks.dispatch(term, ev);
                }
            }
        };

        feed(&mut scanner, &mut parser, &mut marks, &mut term, &mut seg,
            b"\x1b]133;A\x07bash-5.3# \x1b]133;B\x07echo ONE111\x1b]133;C\x07\r\nONE111\r\n\x1b]133;D;0\x07");
        feed(
            &mut scanner,
            &mut parser,
            &mut marks,
            &mut term,
            &mut seg,
            b"\x1b]133;A;redraw=last\x07bash-5.3# \x1b]133;B\x07",
        );

        let text_of = |term: &Term<VoidListener>, l: i32| -> String {
            let grid = term.grid();
            (0..grid.columns())
                .map(|c| {
                    let cell = &grid[Line(l)][Column(c)];
                    if cell.c == ' ' || cell.c == '\0' {
                        ' '
                    } else {
                        cell.c
                    }
                })
                .collect::<String>()
                .trim_end()
                .to_string()
        };
        assert_eq!(text_of(&term, 0), "bash-5.3# echo ONE111");
        assert_eq!(text_of(&term, 1), "ONE111");
        assert_eq!(text_of(&term, 2), "bash-5.3#");

        // The split halves the pane: 44 -> 20 columns.
        let pre = cursor_row_text(&term);
        term.resize(TermSize {
            cols: 20,
            lines: 15,
        });
        clear_prompt_for_redraw(
            &mut term,
            marks.sem.as_ref(),
            &marks.prompt_marks,
            ShellRedraw::Last,
            pre,
        );

        let mut rows = Vec::new();
        let hs = term.grid().history_size() as i32;
        for l in -hs..term.grid().screen_lines() as i32 {
            let t = text_of(&term, l);
            let marked = row_has_mark(term.grid(), 20, l);
            rows.push(format!("{l}: {t:?} marked={marked}"));
        }
        let dump = rows.join("\n");
        // The wrapped input head may be pushed to scrollback by the
        // reflow (the wrap adds a row); the tail stays onscreen at the
        // same logical line. Content must survive in history OR on
        // screen — it must not be erased.
        assert!(
            dump.contains("bash-5.3# echo ONE"),
            "input head lost:\n{dump}"
        );
        assert!(dump.contains("ONE111"), "output lost:\n{dump}");
    }

    /// `redraw=last` clear is gated on displacement: bash's WINCH repaint
    /// is deferred to the next input event, so blanking a prompt row the
    /// reflow left identical would hide the live prompt until a keypress
    /// (an empty tab reads dead). The clear must still fire when reflow
    /// did displace the row's content.
    #[test]
    fn resize_last_redraw_gate_on_displacement() {
        use crate::osctap::OscScanner;

        let mut term = Term::new(Config::default(), &Sz(15, 44), VoidListener);
        let (sink, _rx) = mpsc::channel();
        let mut marks = Marks {
            sem: Arc::new(Mutex::new(SemKind::Output)),
            prompt_marks: Arc::new(std::sync::Mutex::new(Vec::new())),
            last_output: Arc::new(Mutex::new(None)),
            redraw: Arc::new(Mutex::new(ShellRedraw::True)),
            command_started_at: Arc::new(Mutex::new(None)),
            sink,
        };
        let mut scanner = OscScanner::new();
        let mut parser: Processor = Processor::new();
        let mut seg = [0u8; 65536];
        let feed = |scanner: &mut OscScanner,
                    parser: &mut Processor,
                    marks: &mut Marks,
                    term: &mut Term<VoidListener>,
                    seg: &mut [u8],
                    bytes: &[u8]| {
            scanner.feed(bytes);
            while scanner.has_pending() {
                let (n, events) = scanner.take(seg);
                if n == 0 && events.is_empty() {
                    break;
                }
                advance_tagged(parser, marks, term, &seg[..n]);
                for ev in &events {
                    marks.dispatch(term, ev);
                }
            }
        };
        let text_of = |term: &Term<VoidListener>, l: i32| -> String {
            let grid = term.grid();
            (0..grid.columns())
                .map(|c| {
                    let cell = &grid[Line(l)][Column(c)];
                    if cell.c == ' ' || cell.c == '\0' {
                        ' '
                    } else {
                        cell.c
                    }
                })
                .collect::<String>()
                .trim_end()
                .to_string()
        };

        // Short prompt at the bottom: shrink leaves its row identical —
        // the clear must NOT fire (bash would not repaint until a key).
        feed(&mut scanner, &mut parser, &mut marks, &mut term, &mut seg,
            b"o1\r\no2\r\no3\r\no4\r\no5\r\no6\r\no7\r\no8\r\no9\r\no10\r\no11\r\no12\r\no13\r\no14\r\n");
        feed(
            &mut scanner,
            &mut parser,
            &mut marks,
            &mut term,
            &mut seg,
            b"\x1b]133;A;redraw=last\x07bash-5.3# \x1b]133;B\x07",
        );
        assert_eq!(text_of(&term, 14), "bash-5.3#");
        let pre = cursor_row_text(&term);
        term.resize(TermSize {
            cols: 20,
            lines: 15,
        });
        clear_prompt_for_redraw(
            &mut term,
            marks.sem.as_ref(),
            &marks.prompt_marks,
            ShellRedraw::Last,
            pre,
        );
        assert_eq!(
            text_of(&term, 14),
            "bash-5.3#",
            "undisturbed prompt must survive"
        );

        // Input long enough to wrap at the new width: shrink displaces
        // the cursor row's content — the clear fires (bash repaints the
        // last line on its next input event).
        feed(
            &mut scanner,
            &mut parser,
            &mut marks,
            &mut term,
            &mut seg,
            b"abcdefghijklmnopqrstuvwxyzabcdef",
        );
        let pre = cursor_row_text(&term);
        term.resize(TermSize {
            cols: 16,
            lines: 15,
        });
        clear_prompt_for_redraw(
            &mut term,
            marks.sem.as_ref(),
            &marks.prompt_marks,
            ShellRedraw::Last,
            pre,
        );
        assert_eq!(
            text_of(&term, 14),
            "",
            "displaced prompt row must be cleared"
        );
    }

    // -- grapheme fixup -----------------------------------------------------

    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::vte::ansi::Processor;
    use waterui::log::info;

    #[derive(Clone, Copy)]
    struct Sz(usize, usize);
    impl Dimensions for Sz {
        fn total_lines(&self) -> usize {
            self.0
        }
        fn screen_lines(&self) -> usize {
            self.0
        }
        fn columns(&self) -> usize {
            self.1
        }
    }

    fn feed(term: &mut Term<VoidListener>, bytes: &str) {
        let mut p: Processor = Processor::new();
        p.advance(term, bytes.as_bytes());
    }

    /// Split bench for the reader-thread pipeline (r16): the same 50 MB
    /// payload through (a) alacritty `Processor::advance` alone, (b) the
    /// `OscScanner` feed/take alone, (c) the combined pipeline — at the
    /// real grid size and 64 KiB chunks, no rendering anywhere. Run with
    /// `--release --nocapture`; debug numbers are reported separately.
    #[test]
    fn bench_parse_pipeline() {
        use crate::osctap::OscScanner;
        use std::time::Instant;

        const BYTES: usize = 50 * 1024 * 1024;
        let line = b"log payload xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n";
        let mut data = Vec::with_capacity(BYTES + line.len());
        while data.len() < BYTES {
            data.extend_from_slice(line);
        }
        data.truncate(BYTES);
        let mb = || BYTES as f64 / 1e6;

        // (a) advance alone.
        let mut term = Term::new(Config::default(), &Sz(26, 69), VoidListener);
        let mut p: Processor = Processor::new();
        let t = Instant::now();
        for chunk in data.chunks(65536) {
            p.advance(&mut term, chunk);
        }
        let dt = t.elapsed().as_secs_f64();
        info!(seconds = dt, mb_per_sec = mb() / dt, "bench advance-only");

        // (b) scanner feed+take alone.
        let mut s = OscScanner::new();
        let mut out = vec![0u8; 65536];
        let t = Instant::now();
        for chunk in data.chunks(65536) {
            s.feed(chunk);
            loop {
                let (n, _) = s.take(&mut out);
                if n == 0 {
                    break;
                }
            }
        }
        let dt = t.elapsed().as_secs_f64();
        info!(seconds = dt, mb_per_sec = mb() / dt, "bench scanner-only");

        // (c) the combined reader pipeline: scan -> take -> advance.
        let mut term = Term::new(Config::default(), &Sz(26, 69), VoidListener);
        let mut p: Processor = Processor::new();
        let mut s = OscScanner::new();
        let t = Instant::now();
        for chunk in data.chunks(65536) {
            s.feed(chunk);
            loop {
                let (n, _) = s.take(&mut out);
                if n == 0 {
                    break;
                }
                p.advance(&mut term, &out[..n]);
            }
        }
        let dt = t.elapsed().as_secs_f64();
        info!(seconds = dt, mb_per_sec = mb() / dt, "bench pipeline");
    }

    /// Row text reconstructed as the renderer sees it: each cell's base char
    /// followed by its zerowidth list, blanks as '.'.
    fn row_text<L: EventListener>(term: &Term<L>, line: i32) -> String {
        use alacritty_terminal::index::{Column, Line};
        let mut out = String::new();
        for c in 0..term.columns() {
            let cell = &term.grid()[Line(line)][Column(c)];
            out.push(if cell.c == ' ' { '.' } else { cell.c });
            if let Some(zw) = cell.zerowidth() {
                for c in zw {
                    out.push(*c);
                }
            }
        }
        out
    }

    /// A ZWJ sequence occupies exactly its head scalar's cells: the whole
    /// cluster lands in one cell's zerowidth list, following text stays
    /// adjacent, and the cursor anchors to the cluster's logical end.
    #[test]
    fn zwj_cluster_occupies_two_cells() {
        let mut term = Term::new(Config::default(), &Sz(24, 80), VoidListener);
        feed(&mut term, "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}ok");
        // Before fixup alacritty spreads the scalars over six cells.
        fixup_graphemes(&mut term);
        let text = row_text(&term, 0);
        assert!(
            text.starts_with("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}.ok"),
            "cluster not merged into one cell: {text:?}"
        );
        assert_eq!(term.grid().cursor.point.column.0, 4, "cursor not anchored");
    }

    /// The same join works mid-row and for longer families.
    #[test]
    fn zwj_cluster_mid_row() {
        let mut term = Term::new(Config::default(), &Sz(24, 80), VoidListener);
        feed(
            &mut term,
            "x\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}y",
        );
        fixup_graphemes(&mut term);
        let text = row_text(&term, 0);
        assert!(
            text.starts_with("x\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}.y"),
            "{text:?}"
        );
        assert_eq!(term.grid().cursor.point.column.0, 4);
    }

    /// `wait-after-command` plumbing: an instant-exit child's last
    /// output must reach the grid (drain_on_exit) and ChildExit/Exit
    /// must be queued — the path that used to leave a zombie window.
    #[test]
    fn instant_exit_drains_output_and_queues_exit() {
        let terminal = Terminal::spawn(
            Config::default(),
            80,
            24,
            (9, 18),
            SpawnOpts {
                cwd: None,
                shell: Some(Shell::new(
                    "/bin/echo".to_owned(),
                    vec!["WAITMARK_DRAIN".to_owned()],
                )),
                term_name: "xterm-256color",
                env_extra: &[],
                shell_integration: crate::config::ShellIntegration::Detect,
                shell_features: crate::config::ShellFeatures {
                    cursor: true,
                    sudo: true,
                    title: true,
                },
            },
        )
        .unwrap();
        // `Exit` is emitted only after the child-exit arm has already run the
        // drain-on-exit read, so it is the test's readiness signal. The deadline
        // is only a brokenness bound; process startup and CI scheduling latency
        // are not part of the behavior under test.
        let events = terminal.events.lock().unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let mut child_exit = false;
        let mut exited = false;
        while !exited {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match events.recv_timeout(remaining) {
                Ok(TermEvent::ChildExit(_)) => child_exit = true,
                Ok(TermEvent::Exit) => exited = true,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        drop(events);
        assert!(child_exit, "child-exit event missing");
        assert!(exited, "terminal exit event missing");

        let text = {
            let t = terminal.term.lock();
            (0..24)
                .map(|i| row_text(&t, i))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(
            text.contains("WAITMARK_DRAIN"),
            "drained output missing after terminal exit:\n{text}"
        );
    }

    /// Plain wide emoji without ZWJ are left untouched.
    #[test]
    fn plain_emoji_untouched() {
        let mut term = Term::new(Config::default(), &Sz(24, 80), VoidListener);
        feed(&mut term, "\u{1F600}\u{1F601}");
        fixup_graphemes(&mut term);
        let text = row_text(&term, 0);
        assert!(text.starts_with("\u{1F600}.\u{1F601}."), "{text:?}");
        assert_eq!(term.grid().cursor.point.column.0, 4);
    }

    /// Regression test for water-rs/hydroterm#74: output the io thread
    /// staged into the scanner while the render side held the term lock
    /// must still be processed once the lock releases — the bytes no
    /// longer sit in the PTY fd, so no poll event would ever re-trigger
    /// the loop (a paste echo stranded this way stayed invisible until
    /// unrelated input arrived). The hold covers the whole staging
    /// window, so the defective interleaving is guaranteed: the io
    /// thread cannot acquire the lock while it lasts.
    #[test]
    fn echo_staged_behind_render_lock_is_not_stranded() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let terminal = Terminal::spawn(
            Config::default(),
            80,
            24,
            (9, 18),
            SpawnOpts {
                cwd: None,
                shell: Some(Shell::new("/bin/cat".to_owned(), Vec::new())),
                term_name: "xterm-256color",
                env_extra: &[],
                shell_integration: crate::config::ShellIntegration::Detect,
                shell_features: ShellFeatures {
                    cursor: true,
                    sudo: true,
                    title: true,
                },
            },
        )
        .unwrap();

        let wakes = Arc::new(AtomicUsize::new(0));
        let wake_count = wakes.clone();
        let _epoch = terminal.proxy.set_wake(move || {
            wake_count.fetch_add(1, Ordering::SeqCst);
        });

        // Hold the term lock exactly as the render pass does across a
        // frame, and produce the echo inside the hold. The input carries
        // no newline on purpose: the line discipline echoes it at once
        // but `cat` never reads a complete line, so this echo is the
        // ONLY output the session ever produces — once it is staged the
        // fd is drained for good and nothing can re-trigger the loop.
        // (A trailing newline would add cat's own output as a second
        // burst; those bytes would sit in the fd and rescue the stranded
        // echo through level-triggered readability, masking the defect.)
        {
            let guard = terminal.term.lock();
            terminal.write(b"strand-marker".to_vec());
            std::thread::sleep(std::time::Duration::from_millis(1000));
            let staged: String = (0..24)
                .map(|i| row_text(&guard, i))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !staged.contains("strand-marker"),
                "output processed while the lock was held — the test did not exercise the race:\n{staged}"
            );
        }
        let before = wakes.load(Ordering::SeqCst);

        // After the release the echo must land with no further input: on
        // the defective loop it stays in the scanner forever, the fd
        // already drained, so nothing re-wakes the io thread.
        let deadline = Instant::now() + std::time::Duration::from_millis(2000);
        let mut text = String::new();
        while Instant::now() < deadline {
            {
                let t = terminal.term.lock();
                text = (0..24)
                    .map(|i| row_text(&t, i))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            if text.contains("strand-marker") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            text.contains("strand-marker"),
            "staged echo stranded — never processed without further input:\n{text}"
        );
        assert!(
            wakes.load(Ordering::SeqCst) > before,
            "no wakeup produced for the staged echo"
        );
    }

    /// A burst far past the read quantum (`MAX_LOCKED_READ`) must be
    /// parsed to its end in bounded time: each quantum exit re-enters
    /// the read — by fd readability or, for bytes already staged in the
    /// scanner, by the scanner-driven trigger — without unrelated input.
    #[test]
    fn bulk_output_past_read_quantum_completes() {
        let terminal = Terminal::spawn(
            Config::default(),
            80,
            24,
            (9, 18),
            SpawnOpts {
                cwd: None,
                shell: Some(Shell::new(
                    "/bin/sh".to_owned(),
                    vec![
                        "-c".to_owned(),
                        "yes xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx | head -c 200000; sleep 30".to_owned(),
                    ],
                )),
                term_name: "xterm-256color",
                env_extra: &[],
                shell_integration: crate::config::ShellIntegration::Detect,
                shell_features: ShellFeatures {
                    cursor: true,
                    sudo: true,
                    title: true,
                },
            },
        )
        .unwrap();

        // 200000 bytes of `x\n` pairs scroll the 80x24 grid full: when the
        // burst is fully processed every screen row is x cells.
        let deadline = Instant::now() + std::time::Duration::from_millis(3000);
        let mut count = 0;
        while Instant::now() < deadline {
            {
                let t = terminal.term.lock();
                count = (0..24)
                    .map(|i| row_text(&t, i))
                    .collect::<String>()
                    .chars()
                    .filter(|&c| c == 'x')
                    .count();
            }
            if count >= 80 * 20 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        terminal.shutdown();
        assert!(
            count >= 80 * 20,
            "bulk burst incomplete — only {count} x cells reached the grid"
        );
    }
}
