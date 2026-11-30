use super::*;

/// The payload a tab-chip drag carries. An in-process `Transferable`, so a
/// chip dragged onto a pane detaches the tab while a chip that leaves the
/// window writes nothing to the pasteboard — the text payload never reaches
/// a pane's file-drop handler as shell text.
#[derive(Clone)]
pub(super) struct TabDrag {
    pub(super) tab_id: u64,
}

impl_constant!(TabDrag);
impl Transferable for TabDrag {}

/// Shared per-session UI state: the bindings a pane surface reads, plus
/// the owning `Terminal` (PTY + grid).
/// OSC 52 clipboard-read reply formatter (alacritty's `fmt` closure).
pub(super) type ClipboardReply = std::sync::Arc<dyn Fn(&str) -> String + Sync + Send>;

pub struct Session {
    pub id: u64,
    /// The terminal (Term + I/O loop + PTY channel).
    pub terminal: Arc<Terminal>,
    /// OSC-set title (propagates to the tab when the pane is focused).
    pub title: Binding<Str>,
    /// Last OSC 0/2 title — restored when a 🔔 notification badge clears.
    pub base_title: std::sync::Mutex<Str>,
    /// A 🔔 badge is currently overriding the title.
    pub notify_badge: std::sync::Mutex<bool>,
    /// Current font size in points.
    pub font_size: Binding<f32>,
    /// Child process exited.
    pub exited: Binding<bool>,
    /// When the PTY child was spawned — `abnormal-command-exit-runtime`
    /// compares a death's elapsed time against this.
    pub spawned_at: std::time::Instant,
    /// `(exit_code, time_since_spawn)` recorded on `ChildExit`;
    /// `None` code = killed by a signal.
    pub child_exit: std::sync::Mutex<Option<(Option<i32>, std::time::Duration)>>,
    /// `abnormal-command-exit-runtime` notice text held over the dead
    /// pane — `Some` while the notice card is mounted.
    pub abnormal_notice: Binding<Option<Str>>,
    /// Latest working directory reported via OSC 7.
    pub cwd: std::sync::Mutex<Option<std::path::PathBuf>>,
    /// Search bar visible above the pane (Ctrl+Shift+F toggles).
    pub search_open: Binding<bool>,
    /// Live search query — bound to the WaterUI `TextField`.
    pub search_query: Binding<Str>,
    /// Focus target of the bar's `TextField` (water-rs/waterui#1265):
    /// `Some(())` while the field owns keyboard focus.
    pub search_field_focus: Binding<Option<()>>,
    /// Match summary shown next to the field ("3 matches" / "").
    pub search_status: Binding<Str>,
    /// kitty graphics placements transmitted on this session.
    pub kitty: Rc<RefCell<crate::kitty::KittyStore>>,
    /// Actions queued by the command palette — drained by the surface on
    /// the next frame (keeps one dispatch path for every action).
    pub pending_actions: Rc<RefCell<Vec<TermAction>>>,
    /// Active Ghostty key tables, outermost→innermost; the flag marks
    /// `activate_key_table_once` one-shot layers. Lives on the session,
    /// not the `TermSurface`, because a layout write (`sizes`, `zoomed`,
    /// `tree`) rebuilds the pane view — the stack must survive that.
    pub key_tables: RefCell<Vec<(String, bool)>>,
    /// Pending `>` trigger sequence (Ghostty leader keys): presses
    /// collected so far. Session-owned — pending state is per-surface.
    pub pending_seq: RefCell<Vec<crate::config::SeqPress>>,
    /// `toggle_mouse_reporting` — while set, pointer input is captured
    /// locally instead of producing DEC mouse reports. Session-owned for
    /// the same rebuild-survival reason as `key_tables`.
    pub mouse_reporting_off: Cell<bool>,
    /// `toggle_readonly` — while set the surface accepts no input (key
    /// bytes, committed text, pastes, `text:`/`csi:`/`esc:` payloads);
    /// protocol replies and keybinds still run. Session-owned so a
    /// rebuild keeps it.
    pub readonly: Cell<bool>,
    /// The program currently holds mouse reporting (DECSET 1000/1002/
    /// 1006) — while on, secondary clicks belong to it and the context
    /// menu is suppressed (signal-driven `.context_menu` items).
    pub mouse_reporting: Binding<bool>,
    /// Configured `font-family` preference — hot-reload re-resolves the
    /// shaping stack when it changes.
    pub font_family: Binding<Str>,
    /// Clipboard text awaiting paste-protection confirmation.
    pub pending_paste: Binding<Option<Str>>,
    /// Live scrollback limit (the alacritty field is private — tracked
    /// here so config hot-reload can compare and `set_options`).
    pub scrollback: std::sync::Mutex<usize>,
    /// `word-select-chars` the session spawned with — same
    /// compare-and-`set_options` live-reload path as scrollback.
    pub word_chars: std::sync::Mutex<String>,
    /// Cursor style the session spawned with — preserved across
    /// `set_options` live reloads.
    pub cursor_style: std::sync::Mutex<CursorStyle>,
    /// Current kitty-keyboard flag state source (kept for set_options).
    pub kitty_keyboard: bool,
    /// The window's snackbar manager, captured by the pane's `on_appear` —
    /// used to show (and dismiss) the paste-protection confirmation.
    pub snackbar: RefCell<Option<SnackbarManager>>,
    /// `unfocused-split-opacity` — alpha applied when this pane is not
    /// the tab's focused split; live-reloaded via `poll_config`.
    pub unfocused_opacity: Binding<f32>,
    /// `right-click-action = context-menu` — the pane's `.context_menu`
    /// items exist only for the menu action; copy/paste/ignore deliver
    /// the secondary click to the scene instead.
    pub context_menu_enabled: Binding<bool>,
    /// Snapshot taken when a secondary press opens the context menu —
    /// the link under the click, whether a selection is live, whether
    /// the clipboard has text. Drives the menu's conditional rows and
    /// item enablement.
    pub menu_ctx: Binding<MenuCtx>,
    /// cols×rows text while resizing (Ghostty `resize-overlay`);
    /// `None` when no recent size change.
    pub resize_label: Binding<Option<Str>>,
    /// Last logical size (points) the scene builder handed this pane —
    /// feeds the split-divider drag, which needs real pixel extents.
    pub pane_px: Binding<(f32, f32)>,
    /// `confirm-close` prompt: `Some((program_label, scope))` while a
    /// modal [`Dialog`] asks before killing a busy pane/tab/window/app.
    pub pending_close: Binding<Option<(Str, CloseScope)>>,
    /// Oneshot reply sender when `pending_close` was opened by an OS
    /// `on_close_request` or `on_quit_request`.
    pub pending_close_reply: RefCell<Option<async_channel::Sender<bool>>>,
    /// Spawned with `command`/`-e` — `wait-after-command` holds this
    /// surface open on child exit instead of closing the tab.
    pub ran_command: bool,
    /// `clipboard-read = ask`: an OSC 52 `?` request waits for Allow /
    /// Enter; the response formatter is stashed alongside.
    pub pending_clipboard_read: Binding<bool>,
    /// The OSC 52 reply formatter captured while the prompt is up.
    pub pending_clipboard_fmt: Rc<RefCell<Option<ClipboardReply>>>,
    /// Ghostty `prompt_title` — the rename prompt is open over the pane.
    pub title_prompt_open: Binding<bool>,
    /// Live rename text — bound to the prompt's `TextField`; seeded
    /// with the current title when the prompt opens.
    pub title_query: Binding<Str>,
    /// Focus target of the prompt's `TextField` (same #1265 contract).
    pub title_field_focus: Binding<Option<()>>,
    /// Ghostty `inspector` — a chip reports the attributes of the cell
    /// under the terminal cursor, refreshed every rendered frame.
    pub inspector_open: Binding<bool>,
    /// Text of the inspector chip — rewritten each frame while open.
    pub inspector_label: Binding<Str>,
    /// Live cell metrics in points — set by `sync_size`; `split_pane` and
    /// `new_tab` read it to size a new pane's PTY at birth so the first
    /// `sync_size` is a same-size no-op (no ioctl, no SIGWINCH, no
    /// prompt-clear that a never-sent repaint can't refill).
    pub cell_px: std::cell::Cell<(f32, f32)>,
    /// A zoom action (`increase_font_size` / `decrease_font_size` /
    /// `set_font_size`) overrode the config size — config reloads must
    /// not clobber it (Ghostty: `font-size` applies to terminals that
    /// never changed it; `reset_font_size` clears the flag).
    pub font_size_override: std::cell::Cell<bool>,
    /// Which title the open rename prompt writes (`prompt_surface_title`
    /// / `prompt_tab_title` / `prompt_window_title`).
    pub title_prompt_target: std::cell::Cell<TitleTarget>,
    /// The rename prompt's label line ("surface" / "tab" / "window"),
    /// set when the prompt is armed.
    pub title_prompt_label: Binding<Str>,
    /// `link-hover` — target URL of the hovered link, shown in a
    /// bottom-left chip while the open-link modifier is held and the
    /// pointer is over a link; empty when hidden.
    pub link_hover_text: Binding<Str>,
    /// `progress-style` — the pane's latest OSC 9;4 report
    /// (`(state, percent)`; state 1 normal, 2 error, 3 indeterminate,
    /// 4 warning). `None` clears the bottom-edge progress bar.
    pub progress: Binding<Option<(u8, u8)>>,
    /// `toggle_mark` rows — absolute grid rows (`history_size + screen
    /// line`, the same convention `prompt_marks` uses; rows drift when
    /// scrollback overflows and drops its oldest lines). Invisible —
    /// Ghostty renders no marker.
    pub marks: std::sync::Mutex<Vec<i64>>,
    /// Live shader uniform bindings (`iMouse`, `iDate`, cursor rects/colors,
    /// `iTimeCursorChange`, `iFocus`) for `#53` and `#54`.
    pub shader: SessionShaderParams,
}

/// Scope of an active `confirm-close-surface` confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseScope {
    Pane,
    Tab,
    Window,
    Quit,
}

/// Pointer-time snapshot for the pane context menu — the URL under the
/// pointer and selection liveness — so the menu's Computed can pick
/// conditional rows and `disabled` states. The framework claims the
/// secondary button for the menu itself, so the surface refreshes this
/// on pointer moves (delivered before the claim) and grid scrolls; the
/// menu reads clipboard non-emptiness itself at snapshot time.
#[derive(Debug, Clone, Default)]
pub struct MenuCtx {
    pub url: Option<Str>,
    pub sel: bool,
}

/// Which title the rename prompt edits (`prompt_surface_title` /
/// `prompt_tab_title` / `prompt_window_title` — Ghostty's three title
/// targets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TitleTarget {
    /// The session's own title (OSC 0/1/2 target).
    #[default]
    Surface,
    /// The owning tab's chip label.
    Tab,
    /// The OS window title.
    Window,
}

impl Session {
    /// Queue an action the surface drains on its next frame — shared by
    /// the command palette and the pane's context menu.
    pub fn push_action(&self, action: TermAction) {
        self.pending_actions.borrow_mut().push(action);
        self.terminal.proxy.request_frame();
    }

    pub fn set_shader_focused(&self, focused: bool) {
        self.shader.set_focused(focused);
    }

    pub fn note_shader_mouse_move(&self, x: f32, y: f32, pane_w: f32, pane_h: f32) {
        self.shader.note_mouse_move(x, y, pane_w, pane_h);
    }

    pub fn note_shader_mouse_button(
        &self,
        x: f32,
        y: f32,
        pressed: bool,
        pane_w: f32,
        pane_h: f32,
    ) {
        self.shader.note_mouse_button(x, y, pressed, pane_w, pane_h);
    }

    pub fn note_shader_cursor(&self, cursor: Option<(Rect, Rgb)>, pane_w: f32, pane_h: f32) {
        self.shader.note_cursor(cursor, pane_w, pane_h);
    }

    pub(super) fn spawn(
        id: u64,
        cwd: Option<std::path::PathBuf>,
        cfg: &AppConfig,
        initial_size: Option<(usize, usize, (u16, u16))>,
        boot_epoch: Instant,
    ) -> Self {
        let config = Config {
            scrolling_history: cfg.scrollback,
            // Loads reach the app's `clipboard-read` policy (allow/ask/deny)
            // instead of alacritty denying them upstream.
            osc52: alacritty_terminal::term::Osc52::CopyPaste,
            kitty_keyboard: true,
            default_cursor_style: CursorStyle {
                shape: cfg.cursor_shape,
                // Program-set DECSCUSR styles still override at draw
                // time unless `cursor-style-blink` is set (Ghostty).
                blinking: cfg.cursor_blink.unwrap_or(true),
            },
            // `word-select-chars` — double-click word separators
            // (alacritty `semantic_escape_chars`).
            semantic_escape_chars: cfg.word_select_chars.clone(),
            ..Default::default()
        };
        // `-e` > `shell =` > auto-injected shell integration.
        let shell = if let Some(cmd) = &cfg.command {
            Some(Shell::new(cmd[0].clone(), cmd[1..].to_vec()))
        } else {
            cfg.shell
                .as_ref()
                .map(|s| Shell::new(s.clone(), Vec::<String>::new()))
        };
        // Born at the pane's expected grid size when the caller knows it
        // (split/tab spawn). When it doesn't (the launch surface) the
        // child is deferred to the first real layout — the shell is born
        // at the surface's true winsize, so launch involves no resize and
        // no launch-time SIGWINCH prompt-clear at all.
        let spawn_opts = crate::terminal::SpawnOpts {
            cwd,
            shell,
            term_name: &cfg.term,
            env_extra: &cfg.env,
            shell_integration: cfg.shell_integration,
            shell_features: cfg.shell_features,
        };
        let terminal = match initial_size {
            Some((cols, lines, cell_px)) => {
                Terminal::spawn(config.clone(), cols, lines, cell_px, spawn_opts)
                    .expect("failed to spawn PTY — is a shell available?")
            }
            None => Terminal::deferred(config.clone(), spawn_opts),
        };
        // `enquiry-response` — configured DA answer, live-updated on reload.
        terminal
            .proxy
            .set_enquiry_response(cfg.enquiry_response.clone());
        // `title-report` — allow `CSI 21 t` only when configured on.
        terminal.proxy.set_title_report(cfg.title_report);
        // `vt-kam-allowed` — let `CSI 2 h` lock the keyboard at all.
        terminal.proxy.set_kam_allowed(cfg.vt_kam_allowed);
        // `vt-window-resize-allowed` — let `CSI 8 ; r ; c t` resize.
        terminal
            .proxy
            .set_window_resize_allowed(cfg.vt_window_resize_allowed);
        Self {
            id,
            terminal: Arc::new(terminal),
            title: binding(Str::from(
                cfg.title.clone().unwrap_or_else(|| "Shell".into()),
            )),
            base_title: std::sync::Mutex::new(Str::from(
                cfg.title.clone().unwrap_or_else(|| "Shell".into()),
            )),
            notify_badge: std::sync::Mutex::new(false),
            font_size: binding(cfg.font_size),
            exited: binding(false),
            spawned_at: std::time::Instant::now(),
            child_exit: std::sync::Mutex::new(None),
            abnormal_notice: Binding::default(),
            cwd: std::sync::Mutex::new(None),
            search_open: binding(false),
            search_query: binding(Str::from("")),
            search_field_focus: Binding::default(),
            search_status: binding(Str::from("")),
            link_hover_text: binding(Str::from("")),
            progress: Binding::default(),
            kitty: Rc::new(RefCell::new(crate::kitty::KittyStore::default())),
            key_tables: RefCell::new(Vec::new()),
            pending_seq: RefCell::new(Vec::new()),
            mouse_reporting_off: Cell::new(false),
            readonly: Cell::new(false),
            pending_actions: Rc::new(RefCell::new(Vec::new())),
            mouse_reporting: binding(false),
            font_family: binding(Str::from(cfg.font_family.clone())),
            pending_paste: Binding::default(),
            scrollback: std::sync::Mutex::new(cfg.scrollback),
            word_chars: std::sync::Mutex::new(cfg.word_select_chars.clone()),
            unfocused_opacity: binding(cfg.unfocused_split_opacity),
            context_menu_enabled: binding(
                cfg.right_click_action == crate::config::RightClickAction::ContextMenu,
            ),
            menu_ctx: Binding::default(),
            resize_label: Binding::default(),
            cell_px: std::cell::Cell::new((0.0, 0.0)),
            cursor_style: std::sync::Mutex::new(config.default_cursor_style),
            kitty_keyboard: config.kitty_keyboard,
            ran_command: cfg.command.is_some(),
            snackbar: RefCell::new(None),
            pane_px: Binding::default(),
            pending_close: Binding::default(),
            pending_close_reply: RefCell::new(None),
            pending_clipboard_read: Binding::default(),
            pending_clipboard_fmt: Rc::new(RefCell::new(None)),
            title_prompt_open: binding(false),
            title_query: binding(Str::from("")),
            title_field_focus: Binding::default(),
            inspector_open: binding(false),
            inspector_label: binding(Str::from("")),
            font_size_override: std::cell::Cell::new(false),
            title_prompt_target: std::cell::Cell::new(TitleTarget::Surface),
            title_prompt_label: binding(Str::from("")),
            marks: std::sync::Mutex::new(Vec::new()),
            shader: SessionShaderParams::new(boot_epoch),
        }
    }
}

/// A closed tab restorable by `undo` (Ghostty): the tab title, the
/// split shape, and per-pane cwd + SGR-serialized grid bytes.
#[derive(Clone)]
pub struct ClosedTab {
    pub(super) title: String,
    pub(super) panes: Vec<ClosedPane>,
    pub(super) tree: ClosedNode,
    /// `undo-timeout` expiry — entries older than this can't be undone.
    pub(super) closed_at: Instant,
}

#[derive(Clone)]
pub struct ClosedPane {
    pub(super) cwd: Option<std::path::PathBuf>,
    pub(super) dump: Vec<u8>,
}

/// `SplitNode` shape with leaves as indexes into `ClosedTab::panes`.
#[derive(Clone)]
pub(super) enum ClosedNode {
    Leaf(usize),
    Split {
        dir: SplitDir,
        sizes: Vec<f32>,
        children: Vec<ClosedNode>,
    },
}

/// Extractor key for a pane's session — a local newtype because the
/// orphan rule won't let `Extractor` (foreign) be implemented for
/// `Rc<Session>` (also foreign). Per-pane `.state(&PaneSession(..))` lets
/// context-menu items and bar buttons take the session from the env.
#[state]
#[derive(Clone)]
pub struct PaneSession(pub Rc<Session>);

impl std::ops::Deref for PaneSession {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.0
    }
}
