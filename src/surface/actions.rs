use super::*;

impl SurfaceShared {
    pub(super) fn write(&self, bytes: impl Into<std::borrow::Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
            let escaped = String::from_utf8_lossy(&bytes).escape_debug().to_string();
            log::debug!(
                target: "hydroterm::input",
                bytes = bytes.len(),
                escaped = %escaped,
                "pty write"
            );
        }
        self.session.terminal.write(bytes);
    }

    /// Clipboard text → PTY, with bracketed-paste markers when armed.
    /// Multi-line pastes route through the paste-protection confirm
    /// overlay (Ghostty `clipboard-paste-protection`) unless the program
    /// armed bracketed paste — wrapped text can't execute mid-paste.
    pub(super) fn paste_clipboard(&self) {
        // The read is a burst: the guard drops before any signal write
        // (the paste-protection prompt binding or `paste_text`).
        let text = {
            let guard = self.clipboard.borrow();
            guard
                .as_ref()
                .and_then(|clip| pollster::block_on(clip.text()).ok().flatten())
        };
        if let Some(text) = text {
            let _ = self.paste_with_protection(&text);
        }
    }

    /// Already-read paste text → PTY or the paste-protection prompt.
    /// Returns true when the prompt opened or the paste snapped the
    /// viewport; plain PTY passthrough needs no immediate frame.
    pub(super) fn paste_with_protection(&self, text: &str) -> bool {
        let bracketed = self
            .session
            .terminal
            .term
            .lock()
            .mode()
            .contains(TermMode::BRACKETED_PASTE);
        let unsafe_text = text.contains('\n') || text.contains('\r');
        if unsafe_text && !bracketed && self.app.config(|c| c.paste_protection) {
            self.session
                .pending_paste
                .set_from(Some(text.to_owned().into()));
            return true;
        }
        self.paste_text(text, bracketed)
    }

    /// Current CLIPBOARD contents (empty when the backend is absent).
    pub(super) fn clipboard_text(&self) -> String {
        self.clipboard
            .borrow()
            .as_ref()
            .and_then(|c| pollster::block_on(c.text()).ok().flatten())
            .unwrap_or_default()
    }

    /// Current PRIMARY contents, `None` when unowned or unsupported.
    #[cfg(target_os = "linux")]
    pub(super) fn primary_text(&self) -> Option<String> {
        self.primary
            .borrow()
            .as_ref()
            .and_then(|p| pollster::block_on(p.text()).ok().flatten())
    }

    /// `clipboard-read = ask` answer: [Allow]/Enter replies with the
    /// clipboard, Escape replies empty and drops the request.
    pub(super) fn clipboard_read_confirm(&self, accept: bool) {
        let fmt = self.session.pending_clipboard_fmt.borrow_mut().take();
        self.session.pending_clipboard_read.set(false);
        if let Some(manager) = self.session.snackbar.borrow().as_ref() {
            manager.dismiss();
        }
        self.app.refocus(self.session.id);
        if let Some(fmt) = fmt {
            let text = if accept {
                self.clipboard_text()
            } else {
                String::new()
            };
            self.write(fmt(&text).into_bytes());
        }
    }

    /// Write `text` to the PTY as a (possibly bracketed) paste.
    /// Returns true when the paste snapped the viewport.
    pub(super) fn paste_text(&self, text: &str, bracketed: bool) -> bool {
        // `toggle_readonly` — pastes are input too; the surface drops
        // them whole.
        if self.session.readonly.get() {
            return false;
        }
        let mut out = String::with_capacity(text.len() + 12);
        if bracketed {
            out.push_str("\x1b[200~");
        }
        // `clipboard-paste-bracketed-safe` — true (default) strips
        // literal ESC so the pasted text cannot escape the bracket;
        // false passes bytes verbatim (Ghostty's paranoia-off mode).
        if self.app.config(|c| c.paste_bracketed_safe) {
            out.push_str(&text.replace('\x1b', ""));
        } else {
            out.push_str(text);
        }
        if bracketed {
            out.push_str("\x1b[201~");
        }
        self.write(out.into_bytes());
        self.snap_to_cursor_if_scrolled()
    }

    /// Paste-protection overlay answer: write the stashed text
    /// (Enter/[Paste]) or drop it (Escape/[Cancel]).
    pub(super) fn paste_confirm(&self, accept: bool) {
        let text = self.session.pending_paste.snapshot().map(|t| t.to_string());
        self.session.pending_paste.set(None);
        if let Some(manager) = self.session.snackbar.borrow().as_ref() {
            manager.dismiss();
        }
        self.app.refocus(self.session.id);
        if accept && let Some(text) = text {
            let bracketed = self
                .session
                .terminal
                .term
                .lock()
                .mode()
                .contains(TermMode::BRACKETED_PASTE);
            self.paste_text(&text, bracketed);
        }
    }

    /// `clipboard-trim` — strip whitespace at the ends of copied text
    /// (the per-line trailing pads are already gone); then
    /// `clipboard-codepoint-map` rewrites mapped codepoints (first
    /// matching range wins).
    pub(super) fn trimmed_copy(&self, text: String) -> String {
        let text = if self.app.config(|c| c.clipboard_trim) {
            text.trim().to_owned()
        } else {
            text
        };
        let map = self.app.config(|c| c.clipboard_codepoint_map.clone());
        if map.is_empty() {
            return text;
        }
        let mut out = String::with_capacity(text.len());
        for ch in text.chars() {
            let cp = ch as u32;
            match map.iter().find(|(lo, hi, _)| cp >= *lo && cp <= *hi) {
                Some((_, _, repl)) => out.push_str(repl),
                None => out.push(ch),
            }
        }
        out
    }

    /// The explicit Copy action writes CLIPBOARD only — PRIMARY
    /// continues to hold the last selection (kitty/xterm semantics).
    pub(super) fn copy_selection(&self) {
        let text = self.session.terminal.term.lock().selection_to_string();
        if let Some(text) = text {
            let text = self.trimmed_copy(text);
            if let Some(clip) = self.clipboard.borrow_mut().as_mut()
                && let Err(e) = clip.set_text(&text)
            {
                log::warn!(bytes = text.len(), error = %e, "clipboard write failed");
            }
            // `app-notifications = clipboard-copy` — the copy toast.
            if self.app.config(|c| c.app_notify_clipboard_copy)
                && let Some(manager) = self.session.snackbar.borrow().as_ref()
            {
                manager.show(Snackbar::new("Copied to clipboard"));
            }
            // `selection-clear-on-copy` — explicit copies clear the
            // selection; `copy-on-select` goes through `copy_on_select`
            // and never lands here.
            if self.app.config(|c| c.selection_clear_on_copy) {
                self.session.terminal.term.lock().selection = None;
            }
        }
    }

    /// Selection-end copy: `copy-on-select` routes the just-made
    /// selection (Ghostty: `true`/default → selection clipboard only,
    /// `clipboard` → system + selection).
    pub(super) fn copy_on_select(&self, mode: crate::config::CopyOnSelect) {
        use crate::config::CopyOnSelect as CoS;
        let text = self.session.terminal.term.lock().selection_to_string();
        if let Some(text) = text {
            let text = self.trimmed_copy(text);
            if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                #[cfg(target_os = "linux")]
                let has_primary = self.primary.borrow().is_some();
                #[cfg(not(target_os = "linux"))]
                let has_primary = false;
                log::debug!(
                    target: "hydroterm::input",
                    ?mode,
                    ?text,
                    clip = self.clipboard.borrow().is_some(),
                    primary = has_primary,
                    "copy selection"
                );
            }
            if matches!(mode, CoS::Both)
                && let Some(clip) = self.clipboard.borrow_mut().as_mut()
                && let Err(e) = clip.set_text(&text)
            {
                log::warn!(bytes = text.len(), error = %e, "clipboard write failed");
            }
            // PRIMARY tracks the last selection — a middle click
            // anywhere pastes what was last selected.
            #[cfg(target_os = "linux")]
            if matches!(mode, CoS::Primary | CoS::Both)
                && let Some(primary) = self.primary.borrow_mut().as_mut()
            {
                let r = primary.set_text(&text);
                if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                    log::debug!(target: "hydroterm::input", ?r, "primary set_text");
                }
            }
        }
    }

    /// Apply a chord action (copy/paste/tabs/font/search).
    /// `keybind = all:` — apply the per-surface part of the action to
    /// every session (Ghostty: an `all:` bind fires on all surfaces).
    /// Session-model actions apply to each session; anything else runs
    /// once through `do_action`.
    pub(super) fn do_action_all(&self, action: TermAction) {
        match action {
            TermAction::FontReset => {
                let configured = self.app.config(|c| c.font_size);
                for s in self.app.all_sessions().iter() {
                    s.font_size_override.set(false);
                    s.font_size.set(configured);
                }
            }
            TermAction::IncreaseFontSize(pts) | TermAction::DecreaseFontSize(pts) => {
                let delta = if matches!(action, TermAction::DecreaseFontSize(_)) {
                    -pts as f32
                } else {
                    pts as f32
                };
                for s in self.app.all_sessions().iter() {
                    let cur = s.font_size.snapshot();
                    s.font_size_override.set(true);
                    s.font_size.set((cur + delta).clamp(6.0, 96.0));
                }
            }
            TermAction::SetFontSize(pt) => {
                for s in self.app.all_sessions().iter() {
                    s.font_size_override.set(true);
                    s.font_size.set(pt.clamp(6.0, 96.0));
                }
            }
            TermAction::ClearScrollback => {
                for s in self.app.all_sessions().iter() {
                    let mut term = s.terminal.term.lock();
                    term.grid_mut().clear_history();
                    term.scroll_display(Scroll::Bottom);
                }
            }
            TermAction::ClearScreen => {
                for s in self.app.all_sessions().iter() {
                    let mut term = s.terminal.term.lock();
                    let mut p: Processor = Processor::new();
                    p.advance(&mut *term, b"\x1b[3J\x1b[2J\x1b[H");
                    term.scroll_display(Scroll::Bottom);
                }
            }
            TermAction::Reset => {
                for s in self.app.all_sessions().iter() {
                    let mut term = s.terminal.term.lock();
                    let mut p: Processor = Processor::new();
                    p.advance(&mut *term, b"\x1bc");
                    term.scroll_display(Scroll::Bottom);
                }
            }
            // `all:` on a sequence applies each member's all-surface
            // semantics (font/scrollback actions hit every pane).
            TermAction::Sequence(actions) => {
                for a in actions {
                    self.do_action_all(a);
                }
            }
            // `all:close_window` (and the deprecated
            // `close_all_windows`): the reference applies close_window
            // to every surface — every window holding one closes. The
            // sweep covers every AppState window, not just this one.
            TermAction::CloseWindow | TermAction::CloseAllWindows => {
                self.app.close_all_windows();
            }
            _ => self.do_action(action),
        }
    }

    pub(super) fn do_action(&self, action: TermAction) {
        match action {
            TermAction::Copy => self.copy_selection(),
            TermAction::Paste => self.paste_clipboard(),
            TermAction::PasteConfirm => self.paste_confirm(true),
            TermAction::PasteCancel => self.paste_confirm(false),
            TermAction::DropText(text) => self.drop_text(&text),
            TermAction::DropFiles(files) => self.paste_drop(&drop_file_payload(&files)),
            TermAction::NewTab => {
                self.app.new_tab();
            }
            TermAction::CloseTab => {
                if let Some(tab_id) = self.app.tab_id_of(self.session.id) {
                    self.app.try_close_tab(tab_id);
                }
            }
            TermAction::CloseSurface => self.app.try_close_pane(self.session.id),
            TermAction::NewWindow => self.app.new_window(),
            TermAction::ToggleQuickTerminal => self.app.toggle_quick(),
            TermAction::LastTab => self.app.select_last_tab(),
            TermAction::CloseWindow => self.app.close_window(),
            TermAction::CloseAllWindows => self.app.close_all_windows(),
            TermAction::CloseAllTabs => self.app.close_all_tabs(),
            TermAction::CloseOtherTabs => self.app.close_other_tabs(),
            TermAction::ToggleTabBar => self.app.toggle_tab_bar(),
            TermAction::NextTab => self.app.cycle_tab(1),
            TermAction::PrevTab => self.app.cycle_tab(-1),
            TermAction::SelectTab(n) => self.app.select_tab(n),
            TermAction::FontReset => {
                self.session.font_size_override.set(false);
                self.session.font_size.set(self.app.config(|c| c.font_size));
            }
            TermAction::IncreaseFontSize(pts) | TermAction::DecreaseFontSize(pts) => {
                let cur = self.session.font_size.snapshot();
                let delta = if matches!(action, TermAction::DecreaseFontSize(_)) {
                    -pts as f32
                } else {
                    pts as f32
                };
                self.session.font_size_override.set(true);
                self.session.font_size.set((cur + delta).clamp(6.0, 96.0));
            }
            TermAction::SetFontSize(pt) => {
                self.session.font_size_override.set(true);
                self.session.font_size.set(pt.clamp(6.0, 96.0));
            }
            TermAction::ClearScrollback => {
                let mut term = self.session.terminal.term.lock();
                term.grid_mut().clear_history();
                term.scroll_display(Scroll::Bottom);
            }
            TermAction::ClearScreen => {
                // Ghostty `clear_screen`: erase display + scrollback,
                // cursor to origin — run through the VT parser so cell
                // flags, damage and wrap state stay consistent.
                let mut term = self.session.terminal.term.lock();
                let mut p: Processor = Processor::new();
                p.advance(&mut *term, b"\x1b[3J\x1b[2J\x1b[H");
                term.scroll_display(Scroll::Bottom);
            }
            TermAction::Reset => {
                // Ghostty `reset` == RIS: reset every mode and erase
                // screen + scrollback through the parser.
                let mut term = self.session.terminal.term.lock();
                let mut p: Processor = Processor::new();
                p.advance(&mut *term, b"\x1bc");
                term.scroll_display(Scroll::Bottom);
            }
            TermAction::Search => {
                self.session.search_open.toggle();
                let open = self.session.search_open.snapshot();
                self.session.search_field_focus.set(open.then_some(()));
                if !open {
                    self.app.refocus(self.session.id);
                }
            }
            TermAction::StartSearch => {
                self.session.search_open.set(true);
                self.session.search_field_focus.set(Some(()));
            }
            TermAction::EndSearch => {
                self.session.search_open.set(false);
                self.session.search_field_focus.set(None);
                self.session.search_query.set_from("");
                self.app.refocus(self.session.id);
            }
            TermAction::SearchSelection => {
                let text = self.session.terminal.term.lock().selection_to_string();
                if let Some(text) = text.filter(|t| !t.is_empty()) {
                    self.session.search_query.set_from(text);
                    self.session.search_open.set(true);
                    self.session.search_field_focus.set(Some(()));
                }
            }
            // `search:text` — set the query (the bar only needs to open
            // when a non-empty query is set); empty cancels the search
            // without hiding the bar (the reference's semantics).
            TermAction::SearchFor(text) => {
                if text.is_empty() {
                    self.session.search_query.set_from("");
                } else {
                    self.session.search_query.set_from(text);
                    self.session.search_open.set(true);
                    self.session.search_field_focus.set(Some(()));
                }
            }
            TermAction::JumpToPrompt(n) => {
                let dir = n.signum();
                for _ in 0..n.abs() {
                    let before = self.session.terminal.term.lock().grid().display_offset();
                    self.jump_prompt(dir);
                    // A markless direction ends the loop early.
                    if self.session.terminal.term.lock().grid().display_offset() == before {
                        break;
                    }
                }
            }
            // `sequence:` — run each member through this dispatch.
            TermAction::Sequence(actions) => {
                for a in actions {
                    self.do_action(a);
                }
            }
            TermAction::Undo => self.app.undo_close(),
            TermAction::Redo => self.app.redo_close(),
            TermAction::ToggleMark => self.toggle_mark(),
            TermAction::JumpToMark(dir) => self.jump_mark(dir),
            TermAction::CursorKey(dir) => self.send_cursor_key(dir),
            TermAction::HideAllWindows => self.app.hide_all_windows(),
            TermAction::SelectAll => {
                let mut term = self.session.terminal.term.lock();
                let history = term.grid().history_size();
                let lines = term.grid().screen_lines();
                let cols = term.grid().columns();
                let start = Point::new(Line(-(history as i32)), Column(0));
                let end = Point::new(Line(lines as i32 - 1), Column(cols - 1));
                term.selection = Some(Selection::new(SelectionType::Simple, start, Side::Left));
                if let Some(sel) = &mut term.selection {
                    sel.update(end, Side::Right);
                }
            }
            TermAction::StartSelection => {
                // Keyboard selection mode: anchor at the cursor's cell;
                // navigation keys extend, Enter copies, Escape cancels.
                let mut term = self.session.terminal.term.lock();
                let cur = term.grid().cursor.point;
                term.selection = Some(Selection::new(SelectionType::Simple, cur, Side::Left));
                if let Some(sel) = &mut term.selection {
                    sel.update(cur, Side::Right);
                }
                drop(term);
                self.keysel.set(Some((cur, cur)));
            }
            TermAction::ScrollToTop => {
                self.session
                    .terminal
                    .term
                    .lock()
                    .scroll_display(Scroll::Top);
            }
            TermAction::ScrollToBottom => {
                self.session
                    .terminal
                    .term
                    .lock()
                    .scroll_display(Scroll::Bottom);
            }
            TermAction::ScrollPageUp => {
                let mut term = self.session.terminal.term.lock();
                // Positive delta moves the viewport up into scrollback —
                // same sign convention as the wheel path.
                let page = term.grid().screen_lines().saturating_sub(1) as i32;
                term.scroll_display(Scroll::Delta(page));
            }
            TermAction::ScrollPageDown => {
                let mut term = self.session.terminal.term.lock();
                let page = term.grid().screen_lines().saturating_sub(1) as i32;
                term.scroll_display(Scroll::Delta(-page));
            }
            // `scroll_page_lines:N` — positive N scrolls down
            // (toward the live edge), matching the negative delta.
            TermAction::ScrollPageLines(n) => {
                if n != 0 {
                    self.session
                        .terminal
                        .term
                        .lock()
                        .scroll_display(Scroll::Delta(-n));
                }
            }
            // `scroll_page_fractional:f` — positive f scrolls down.
            TermAction::ScrollPageFractional(f) => {
                let mut term = self.session.terminal.term.lock();
                let page = term.grid().screen_lines().saturating_sub(1) as f64;
                let delta = (-f * page).round() as i32;
                if delta != 0 {
                    term.scroll_display(Scroll::Delta(delta));
                }
            }
            TermAction::MoveTab(n) => self.app.move_tab(n as isize),
            TermAction::FocusPaneDir {
                horizontal,
                forward,
            } => {
                self.app.focus_pane_dir(horizontal, forward);
            }
            TermAction::ResizePane {
                horizontal,
                forward,
                px,
            } => {
                self.app.resize_pane_dir(horizontal, forward, px);
            }
            TermAction::UrlHints => self.url_hints(),
            TermAction::CopyLastOutput => self.copy_last_output(),
            TermAction::OpenScrollbackEditor => self.open_scrollback_editor(),
            TermAction::WriteScreenFile(sink) => {
                if let Some(text) = self.screen_text() {
                    self.write_buffer_sink(text, "screen", sink);
                }
            }
            TermAction::WriteScrollbackFile(sink) => {
                if let Some(text) = self.scrollback_text() {
                    self.write_buffer_sink(text, "scrollback", sink);
                }
            }
            TermAction::WriteSelectionFile(sink) => {
                if let Some(text) = self.selection_text_dump() {
                    self.write_buffer_sink(text, "selection", sink);
                }
            }
            TermAction::WriteLastOutputFile(sink) => {
                if let Some(text) = self.last_output_text() {
                    self.write_buffer_sink(text, "last-output", sink);
                }
            }
            TermAction::OpenConfig => self.open_config(),
            TermAction::ScrollToSelection => {
                let mut term = self.session.terminal.term.lock();
                let (history, offset) = (term.grid().history_size(), term.grid().display_offset());
                if let Some(range) = term.selection.as_ref().and_then(|s| s.to_range(&term)) {
                    let delta = scroll_to_selection_delta(range.start.line.0, history, offset);
                    term.scroll_display(Scroll::Delta(delta));
                }
            }
            TermAction::ClearSelection => {
                self.session.terminal.term.lock().selection = None;
                self.keysel.set(None);
            }
            TermAction::NavigateSearch(dir) => self.search_step(dir),
            TermAction::Quit => self.app.quit(),
            TermAction::SplitAuto => {
                let (w, h) = self.session.pane_px.snapshot();
                self.app
                    .split_pane(crate::app::auto_split_dir(w, h), self.session.id, false);
            }
            TermAction::SplitRight => {
                self.app
                    .split_pane(crate::app::SplitDir::Row, self.session.id, false);
            }
            TermAction::SplitDown => {
                self.app
                    .split_pane(crate::app::SplitDir::Column, self.session.id, false);
            }
            TermAction::SplitLeft => {
                self.app
                    .split_pane(crate::app::SplitDir::Row, self.session.id, true);
            }
            TermAction::SplitUp => {
                self.app
                    .split_pane(crate::app::SplitDir::Column, self.session.id, true);
            }
            TermAction::PaneZoom => self.app.toggle_pane_zoom(),
            TermAction::EqualizeSplits => self.app.equalize_splits(),
            TermAction::GotoSplit(index) => self.app.goto_split(index),
            TermAction::ReloadConfig => self.app.reload_config(),
            TermAction::ClipboardReadConfirm => self.clipboard_read_confirm(true),
            TermAction::ClipboardReadDeny => self.clipboard_read_confirm(false),
            TermAction::FocusNextPane => self.app.cycle_pane(1),
            TermAction::FocusPrevPane => self.app.cycle_pane(-1),
            TermAction::Fullscreen => self.app.toggle_fullscreen(),
            TermAction::ToggleMaximize => self.app.toggle_maximize(),
            TermAction::ToggleWindowFloatOnTop => self.app.toggle_window_float_on_top(),
            TermAction::ToggleWindowDecorations => self.app.toggle_window_decorations(),
            TermAction::ToggleBackgroundOpacity => self.app.toggle_background_opacity(),
            TermAction::Palette => self.app.toggle_palette(),
            TermAction::Settings => self.app.toggle_settings(),
            // `text:`/`esc:`/`csi:` payloads — literal bytes on the pty,
            // same write path as typed input.
            TermAction::TypeText(s) => {
                // `toggle_readonly` — `text:`/`esc:`/`csi:` payloads
                // are input too; a read-only surface drops them.
                if !self.session.readonly.get() {
                    self.write(s.into_bytes());
                }
            }
            TermAction::EscSeq(s) => {
                if !self.session.readonly.get() {
                    let mut b = vec![b'\x1b'];
                    b.extend_from_slice(s.as_bytes());
                    self.write(b);
                }
            }
            TermAction::CsiSeq(s) => {
                if !self.session.readonly.get() {
                    let mut b = vec![b'\x1b', b'['];
                    b.extend_from_slice(s.as_bytes());
                    self.write(b);
                }
            }
            TermAction::PasteFromSelection => {
                #[cfg(target_os = "linux")]
                {
                    let bracketed = self
                        .session
                        .terminal
                        .term
                        .lock()
                        .mode()
                        .contains(TermMode::BRACKETED_PASTE);
                    if let Some(t) = self.primary_text() {
                        self.paste_text(&t, bracketed);
                    }
                }
            }
            // Ghostty counts the target down from the scrollback top
            // (`scroll_to_fraction:0` = oldest line, `1` = live edge;
            // `scroll_to_row:n` puts scrollback row `n` at the viewport
            // top); alacritty's `display_offset` counts up from the
            // bottom, so the desired offset is `history - target`.
            TermAction::ScrollToFraction(f) => {
                let mut term = self.session.terminal.term.lock();
                let history = term.grid().history_size();
                let target = (history as f64 * (1.0 - f)).round() as usize;
                let delta = target as i32 - term.grid().display_offset() as i32;
                if delta != 0 {
                    term.scroll_display(Scroll::Delta(delta));
                }
            }
            TermAction::ScrollToRow(n) => {
                let mut term = self.session.terminal.term.lock();
                let history = term.grid().history_size();
                let target = history.saturating_sub(n);
                let delta = target as i32 - term.grid().display_offset() as i32;
                if delta != 0 {
                    term.scroll_display(Scroll::Delta(delta));
                }
            }
            TermAction::PromptTitle => {
                self.session
                    .title_prompt_target
                    .set(crate::app::TitleTarget::Surface);
                self.session
                    .title_prompt_label
                    .set_from("Rename surface title");
                self.session.title_query.set(self.session.title.snapshot());
                self.session.title_prompt_open.set(true);
                self.session.title_field_focus.set(Some(()));
            }
            TermAction::PromptTabTitle => {
                self.session
                    .title_prompt_target
                    .set(crate::app::TitleTarget::Tab);
                self.session.title_prompt_label.set_from("Rename tab title");
                let seed = self
                    .app
                    .tab_title_of(self.session.id)
                    .unwrap_or_else(|| self.session.title.snapshot());
                self.session.title_query.set(seed);
                self.session.title_prompt_open.set(true);
                self.session.title_field_focus.set(Some(()));
            }
            TermAction::PromptWindowTitle => {
                self.session
                    .title_prompt_target
                    .set(crate::app::TitleTarget::Window);
                self.session
                    .title_prompt_label
                    .set_from("Rename window title");
                self.session
                    .title_query
                    .set(self.app.window_title.snapshot());
                self.session.title_prompt_open.set(true);
                self.session.title_field_focus.set(Some(()));
            }
            TermAction::SetWindowTitle(title) => {
                self.app
                    .window_title
                    .set(self.app.title_with_subtitle(&title));
            }
            TermAction::MoveTabToNewWindow => {
                self.app.detach_session_tab(self.session.id);
            }
            TermAction::ToggleMouseReporting => {
                self.session
                    .mouse_reporting_off
                    .set(!self.session.mouse_reporting_off.get());
            }
            TermAction::ToggleReadonly => {
                // Ghostty `toggle_readonly` — flip the surface's input
                // block; the snackbar confirms the new state.
                let on = !self.session.readonly.get();
                self.session.readonly.set(on);
                if let Some(manager) = self.session.snackbar.borrow().as_ref() {
                    manager.show(Snackbar::new(if on {
                        "Read-only: input blocked"
                    } else {
                        "Read-only off"
                    }));
                }
            }
            TermAction::Cancel => {
                // Dismiss the innermost open transient (Ghostty
                // `cancel`): URL hints → keyboard selection → rename
                // prompt → paste confirm → search → palette. The
                // dismissed overlay may own keyboard focus, so the
                // field's focus binding is cleared and the pane
                // re-grabbed — without it the next keys go orphaned.
                let dismissed = if self.hints.borrow().is_some() {
                    *self.hints.borrow_mut() = None;
                    true
                } else if self.keysel.get().is_some() {
                    self.keysel.set(None);
                    self.session.terminal.term.lock().selection = None;
                    true
                } else if self.session.title_prompt_open.snapshot() {
                    self.session.title_prompt_open.set(false);
                    self.session.title_field_focus.set(None);
                    true
                } else if self.session.pending_paste.snapshot().is_some() {
                    self.session.pending_paste.set(None);
                    true
                } else if self.search.borrow().is_some() {
                    *self.search.borrow_mut() = None;
                    self.session.search_open.set(false);
                    self.session.search_field_focus.set(None);
                    true
                } else if self.app.palette_open.snapshot() {
                    self.app.palette_open.set(false);
                    self.app.palette_field_focus.set(None);
                    true
                } else {
                    false
                };
                if dismissed {
                    self.app.refocus(self.session.id);
                }
            }
            TermAction::OpenUrlUnderCursor => {
                let (x, y) = self.pointer_at.get();
                self.open_link_at(self.grid_point(x, y));
            }
            TermAction::ActivateKeyTable(name) => {
                // Ghostty: re-activating the innermost table is ignored;
                // otherwise push (a table may repeat higher in the stack).
                let mut kt = self.session.key_tables.borrow_mut();
                if kt.last().map(|(n, _)| n.as_str()) != Some(name.as_str()) {
                    kt.push((name, false));
                }
            }
            TermAction::ActivateKeyTableOnce(name) => {
                let mut kt = self.session.key_tables.borrow_mut();
                if kt.last().map(|(n, _)| n.as_str()) != Some(name.as_str()) {
                    kt.push((name, true));
                }
            }
            TermAction::DeactivateKeyTable => {
                self.session.key_tables.borrow_mut().pop();
            }
            TermAction::DeactivateAllKeyTables => {
                self.session.key_tables.borrow_mut().clear();
            }
            TermAction::EndKeySequence => {
                // Bound as a plain trigger or inside a `sequence:` list
                // there is no pending `>` prefix to flush — the pending
                // path handles the real case before dispatch reaches
                // here.
            }
            TermAction::SetSurfaceTitle(title) => {
                self.app
                    .set_session_title(self.session.id, Str::from(title));
            }
            TermAction::SetTabTitle(title) => {
                self.app
                    .set_tab_title(self.session.id, (!title.is_empty()).then_some(title));
            }
            TermAction::Inspector => {
                let s = &self.session;
                s.inspector_open.set(!s.inspector_open.snapshot());
            }
            TermAction::InspectorSet(open) => {
                self.session.inspector_open.set(open);
            }
            TermAction::Ignore => {}
            // Ghostty `crash:<cause>` — an intentional fatal crash for
            // exercising the host's crash reporter. SIGABRT, matching
            // the reference's abort semantics.
            TermAction::Crash => std::process::abort(),
            TermAction::CopyUrlToClipboard => {
                let (x, y) = self.pointer_at.get();
                if let Some(uri) = self.link_at(self.grid_point(x, y))
                    && let Some(clip) = self.clipboard.borrow_mut().as_mut()
                    && let Err(e) = clip.set_text(&uri)
                {
                    log::warn!(bytes = uri.len(), error = %e, "clipboard write failed");
                }
            }
            TermAction::OpenUrl(uri) => {
                self.open_uri(&uri);
            }
            TermAction::CopyTitleToClipboard => {
                let title = self.session.title.snapshot();
                if let Some(clip) = self.clipboard.borrow_mut().as_mut()
                    && let Err(e) = clip.set_text(title.as_ref())
                {
                    log::warn!(bytes = title.len(), error = %e, "clipboard write failed");
                }
            }
            TermAction::ToggleMouseVisibility => {
                // Ghostty `toggle_mouse_visibility` — manual hide/show
                // that survives pointer motion until toggled back.
                self.pointer_hidden.set(!self.pointer_hidden.get());
                self.sync_hover_cursor();
            }
            // Ghostty `adjust_selection:dir` — drive the keyboard
            // selection from a keybind: no active selection starts one
            // anchored at the cursor; `escape` clears and exits.
            TermAction::AdjustSelection(dir) => {
                use crate::keys::AdjustSel as D;
                if dir == D::Escape {
                    self.session.terminal.term.lock().selection = None;
                    self.keysel.set(None);
                    return;
                }
                if self.keysel.get().is_none() {
                    let cur = self.session.terminal.term.lock().grid().cursor.point;
                    self.keysel.set(Some((cur, cur)));
                }
                let key = match dir {
                    D::Left => Key::Named(NamedKey::ArrowLeft),
                    D::Right => Key::Named(NamedKey::ArrowRight),
                    D::Up => Key::Named(NamedKey::ArrowUp),
                    D::Down => Key::Named(NamedKey::ArrowDown),
                    D::Home => Key::Named(NamedKey::Home),
                    D::End => Key::Named(NamedKey::End),
                    D::PageUp => Key::Named(NamedKey::PageUp),
                    D::PageDown => Key::Named(NamedKey::PageDown),
                    D::Escape => unreachable!(),
                };
                self.keysel_key(&key);
            }
        }
    }

    /// Scroll so the OSC 133 prompt mark sits at the viewport top.
    /// `dir` -1 = previous prompt, +1 = next (one mark per call).
    pub(super) fn jump_prompt(&self, dir: i32) {
        let marks = self.session.terminal.prompt_marks.lock().unwrap();
        if marks.is_empty() {
            return;
        }
        let mut term = self.session.terminal.term.lock();
        let history = term.grid().history_size() as i64;
        let offset = term.grid().display_offset() as i64;
        // Raw row index shown at screen row 0.
        let top = history - offset;
        let target = if dir < 0 {
            marks
                .iter()
                .copied()
                .filter(|&m| m < top)
                .max()
                // At the bottom, every mark is on screen; jump to the one
                // before the prompt the user is typing at.
                .or_else(|| (offset == 0 && marks.len() >= 2).then(|| marks[marks.len() - 2]))
        } else {
            marks.iter().copied().filter(|&m| m > top).min()
        };
        let Some(abs) = target else { return };
        let want = (history - abs).clamp(0, history) as i32;
        let delta = want - offset as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
        }
    }

    /// `toggle_mark` — toggle a mark on the cursor's absolute row
    /// (`history_size + screen line`, the `prompt_marks` convention;
    /// Ghostty marks are invisible — no glyph is drawn).
    pub(super) fn toggle_mark(&self) {
        let term = self.session.terminal.term.lock();
        let abs = term.grid().history_size() as i64 + term.grid().cursor.point.line.0 as i64;
        drop(term);
        let mut marks = self.session.marks.lock().unwrap();
        if let Some(pos) = marks.iter().position(|&m| m == abs) {
            marks.remove(pos);
        } else {
            marks.push(abs);
            marks.sort_unstable();
        }
    }

    /// `jump_to_mark:previous|next` — scroll so the nearest toggled mark
    /// sits at the viewport top (same math as `jump_prompt`).
    pub(super) fn jump_mark(&self, dir: i32) {
        let marks = self.session.marks.lock().unwrap();
        let mut term = self.session.terminal.term.lock();
        let history = term.grid().history_size() as i64;
        let offset = term.grid().display_offset() as i64;
        if marks.is_empty() {
            return;
        }
        let top = history - offset;
        let target = if dir < 0 {
            marks.iter().copied().filter(|&m| m < top).max()
        } else {
            marks.iter().copied().filter(|&m| m > top).min()
        };
        let Some(abs) = target else { return };
        let want = (history - abs).clamp(0, history) as i32;
        let delta = want - offset as i32;
        if delta != 0 {
            term.scroll_display(Scroll::Delta(delta));
        }
    }

    /// `cursor_key:<key>` — emit the sequence a physical keypress would
    /// send. Arrows and Home/End flip to SS3 under DECCKM application
    /// cursor mode; PageUp/PageDown are CSI `~` in both modes.
    pub(super) fn send_cursor_key(&self, dir: crate::keys::CursorKeyDir) {
        use crate::keys::CursorKeyDir as D;
        let app = self
            .session
            .terminal
            .term
            .lock()
            .mode()
            .contains(TermMode::APP_CURSOR);
        let seq: &[u8] = match (dir, app) {
            (D::Up, true) => b"\x1bOA",
            (D::Up, false) => b"\x1b[A",
            (D::Down, true) => b"\x1bOB",
            (D::Down, false) => b"\x1b[B",
            (D::Right, true) => b"\x1bOC",
            (D::Right, false) => b"\x1b[C",
            (D::Left, true) => b"\x1bOD",
            (D::Left, false) => b"\x1b[D",
            (D::Home, true) => b"\x1bOH",
            (D::Home, false) => b"\x1b[H",
            (D::End, true) => b"\x1bOF",
            (D::End, false) => b"\x1b[F",
            (D::PageUp, _) => b"\x1b[5~",
            (D::PageDown, _) => b"\x1b[6~",
        };
        self.write(seq.to_vec());
    }

    /// Drag-and-drop: paste the dropped item's path into this pane
    /// (Ghostty/kitty drop behaviour — `file://` URIs decoded, each path
    /// shell-quoted so it lands as one argument).
    pub fn drop_text(&self, text: &str) {
        self.paste_drop(&drop_payload(text));
    }

    pub(super) fn paste_drop(&self, out: &str) {
        if out.is_empty() {
            return;
        }
        let bracketed = self
            .session
            .terminal
            .term
            .lock()
            .mode()
            .contains(TermMode::BRACKETED_PASTE);
        self.paste_text(out, bracketed);
    }

    /// The text between the last command's OSC 133 `C` and `D` marks
    /// (`last_output`, reader-thread recorded). A still-running command
    /// has no `D` — the span runs to the live bottom.
    pub(super) fn last_output_text(&self) -> Option<String> {
        let span = (*self.session.terminal.last_output.lock().unwrap())?;
        let mut term = self.session.terminal.term.lock();
        extract_output_text(&mut term, span)
    }

    /// Copy the last command's output to the clipboard.
    pub(super) fn copy_last_output(&self) {
        if let (Some(text), Some(clip)) = (
            self.last_output_text(),
            self.clipboard.borrow_mut().as_mut(),
        ) && !text.is_empty()
            && let Err(e) = clip.set_text(&text)
        {
            tracing::warn!(bytes = text.len(), error = %e, "clipboard write failed");
        }
    }

    /// `open_config` — open the live config file in `$VISUAL`/`$EDITOR`
    /// in a new tab (Ghostty action).
    pub(super) fn open_config(&self) {
        let path = self.app.cfg.borrow().path.clone();
        let editor = std::env::var("VISUAL")
            .or_else(|_| std::env::var("EDITOR"))
            .unwrap_or_else(|_| "vi".to_string());
        let mut cmd: Vec<String> = editor.split_whitespace().map(str::to_string).collect();
        cmd.push(path.to_string_lossy().into_owned());
        self.app.new_tab_command(cmd);
    }

    /// Dump scrollback + screen to a temp file and open `$VISUAL`/`$EDITOR`
    /// on it in a fresh tab (kitty `scrollback_pager`/WezTerm parity).
    pub(super) fn open_scrollback_editor(&self) {
        if let Some(text) = self.scrollback_text() {
            self.write_buffer_sink(text, "scrollback", FileSink::Open);
        }
    }

    /// `write_scrollback_file`/`open_scrollback_editor` region:
    /// scrollback + screen.
    pub(super) fn scrollback_text(&self) -> Option<String> {
        let term = self.session.terminal.term.lock();
        let grid = term.grid();
        let history = grid.history_size() as i32;
        Some(term.bounds_to_string(
            Point::new(Line(-history), Column(0)),
            Point::new(Line(grid.screen_lines() as i32 - 1), grid.last_column()),
        ))
    }

    /// `write_screen_file` region — the visible viewport only.
    pub(super) fn screen_text(&self) -> Option<String> {
        let term = self.session.terminal.term.lock();
        let grid = term.grid();
        Some(term.bounds_to_string(
            Point::new(Line(0), Column(0)),
            Point::new(Line(grid.screen_lines() as i32 - 1), grid.last_column()),
        ))
    }

    /// `write_selection_file` region — the current selection's text.
    pub(super) fn selection_text_dump(&self) -> Option<String> {
        self.session.terminal.term.lock().selection_to_string()
    }

    /// `write_*_file[:action]` — dump `text` to a temp file, then
    /// `open` it in the editor tab, `copy` the path to the clipboard,
    /// or `paste` the path at the cursor (Ghostty's action suffix).
    pub(super) fn write_buffer_sink(&self, text: String, kind: &str, sink: FileSink) {
        if text.trim().is_empty() {
            return;
        }
        let path = std::env::temp_dir().join(format!(
            "hydroterm-{kind}-{}-{}.txt",
            std::process::id(),
            self.session.id
        ));
        if std::fs::write(&path, text).is_err() {
            return;
        }
        let path = path.to_string_lossy().into_owned();
        match sink {
            FileSink::Open => {
                let editor = std::env::var("VISUAL")
                    .or_else(|_| std::env::var("EDITOR"))
                    .unwrap_or_else(|_| "vi".to_string());
                let mut cmd: Vec<String> = editor.split_whitespace().map(str::to_string).collect();
                cmd.push(path);
                self.app.new_tab_command(cmd);
            }
            FileSink::Copy => {
                if let Some(clip) = self.clipboard.borrow_mut().as_mut()
                    && let Err(e) = clip.set_text(&path)
                {
                    log::warn!(bytes = path.len(), error = %e, "clipboard write failed");
                }
            }
            FileSink::Paste => {
                let bracketed = self
                    .session
                    .terminal
                    .term
                    .lock()
                    .mode()
                    .contains(TermMode::BRACKETED_PASTE);
                self.paste_text(&path, bracketed);
            }
        }
    }
}

/// Dropped text → the line written to the PTY: each whitespace-separated
/// item is URI-decoded and shell-quoted, joined with spaces.
pub(super) fn drop_payload(text: &str) -> String {
    drop_items(text.split_whitespace())
}

pub(super) fn drop_file_payload(files: &[String]) -> String {
    drop_items(files.iter().map(String::as_str))
}

pub(super) fn drop_items<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for item in items {
        let path = file_uri_to_path(item);
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&shell_quote(&path));
    }
    out
}

/// `scroll_to_selection` — the `Scroll::Delta` that puts the
/// selection's start line at the top of the viewport: `start.line` is
/// grid-relative (negative in scrollback) and `display_offset` counts
/// lines scrolled above the live view, so the target offset is
/// `-start.line` clamped to the scrollback bounds.
pub(super) fn scroll_to_selection_delta(
    start_line: i32,
    history: usize,
    display_offset: usize,
) -> i32 {
    let target = i64::from(-start_line).clamp(0, history as i64);
    (target - display_offset as i64) as i32
}

/// `cursor-click-to-move` — `delta` = click_col − cursor_col: positive
/// emits `delta` right-arrow sequences (`CSI C`), negative left (`CSI D`).
/// Individual arrows so line editors move their input cursor naturally.
pub(super) fn cursor_click_seq(delta: i64) -> Vec<u8> {
    let mut out = Vec::new();
    let seq: &[u8] = if delta > 0 { b"\x1b[C" } else { b"\x1b[D" };
    for _ in 0..delta.abs() {
        out.extend_from_slice(seq);
    }
    out
}

/// Shell-quote a path so a dropped filename survives as one argument:
/// alnum and `._/~-` stay bare, anything else wraps in single quotes
/// with `'`\'' escaping (the POSIX idiom).
pub(super) fn shell_quote(path: &str) -> String {
    if path
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '/' | '~' | '-'))
    {
        return path.to_string();
    }
    format!("'{}'", path.replace('\'', "'\\''"))
}

pub(super) fn extract_output_text<T>(
    term: &mut alacritty_terminal::term::Term<T>,
    span: crate::terminal::OutputSpan,
) -> Option<String> {
    let cols = term.grid().columns();
    if cols == 0 {
        return None;
    }
    let last_col = cols - 1;
    let history = term.grid().history_size() as i64;
    let screen_lines = term.grid().screen_lines() as i64;
    let min_abs = 0_i64;
    let max_abs = history + screen_lines - 1;

    let (end_abs, end_col) = match span.end {
        Some(end) => {
            if end.col == 0 {
                // `D` landed at column 0 of the next prompt row (after the
                // command's trailing newline, or immediately after `C` with no
                // output). Exclude that prompt row completely.
                (end.abs_line.checked_sub(1)?, last_col)
            } else {
                // Command emitted no trailing newline; `D` arrived on the same
                // row right after the last output cell.
                (end.abs_line, (end.col - 1).min(last_col))
            }
        }
        None => (max_abs, last_col),
    };

    let start_abs = span.start.abs_line;
    let start_col = span.start.col.min(last_col);
    if end_abs < start_abs || (end_abs == start_abs && end_col < start_col) {
        return None;
    }

    let clamped_start_abs = start_abs.clamp(min_abs, max_abs);
    let clamped_end_abs = end_abs.clamp(min_abs, max_abs);
    let clamped_start_col = if clamped_start_abs > start_abs {
        0
    } else {
        start_col
    };

    let saved = term.selection.take();
    let start = Point::new(
        Line((clamped_start_abs - history) as i32),
        Column(clamped_start_col),
    );
    let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
    sel.update(
        Point::new(Line((clamped_end_abs - history) as i32), Column(end_col)),
        Side::Right,
    );
    term.selection = Some(sel);
    let text = term.selection_to_string();
    term.selection = saved;
    text
}

pub(super) fn open_url(uri: &str) {
    let uri = uri.to_string();
    spawn_local(async move {
        if let Err(err) = waterkit_deeplink::open_url(&uri).await {
            log::warn!(uri = %uri, error = %err, "failed to open url");
        }
    })
    .detach();
}

/// OSC 9/777 → cross-platform desktop notification through async
/// `waterkit-notification`.
pub(super) fn notify_desktop(title: &str, body: &str) {
    let title = if title.is_empty() { "hydroterm" } else { title }.to_string();
    let body = body.to_string();
    spawn_local(async move {
        if let Err(err) = waterkit_notification::Notification::new()
            .title(title)
            .body(body)
            .app_name("hydroterm")
            .show()
            .await
        {
            log::debug!(error = %err, "desktop notification unavailable");
        }
    })
    .detach();
}
