use super::*;

/// The semantic `Modifiers` bit a physical modifier `Code` contributes
/// when unmapped (the `key-remap` fallback).
pub(super) fn natural_mod(code: Code) -> Modifiers {
    match code {
        Code::ShiftLeft | Code::ShiftRight => Modifiers::SHIFT,
        Code::ControlLeft | Code::ControlRight => Modifiers::CONTROL,
        Code::AltLeft | Code::AltRight => Modifiers::ALT,
        Code::MetaLeft | Code::MetaRight => Modifiers::META,
        _ => Modifiers::empty(),
    }
}

impl InputState {
    /// `key-remap` (Ghostty): translate the held physical modifier
    /// keys through the config map into the effective `Modifiers`.
    /// Bits the event reports but no tracked key explains (a press we
    /// never saw) pass through untouched.
    pub(super) fn effective_mods(&self, mods: Modifiers) -> Modifiers {
        if self.held_mod_codes.borrow().is_empty() {
            return mods;
        }
        let held_codes: Vec<Code> = self.held_mod_codes.borrow().iter().copied().collect();
        self.app.config(|c| {
            let remap = &c.key_remap;
            if remap.is_empty() {
                return mods;
            }
            let mut seen = Modifiers::empty();
            let mut out = Modifiers::empty();
            for &code in &held_codes {
                let natural = natural_mod(code);
                seen |= natural;
                out |= remap
                    .iter()
                    .find(|(rc, _)| *rc == code)
                    .map(|(_, m)| *m)
                    .unwrap_or(natural);
            }
            out | (mods & !seen)
        })
    }

    /// Whether `Modifiers::ALT` should emit `ESC`-prefixed bytes for printable
    /// characters on this press. Always true off macOS; on macOS, governed by
    /// `macos-option-as-alt` and the currently held Option key(s).
    pub(super) fn option_acts_as_alt(&self, mods: Modifiers) -> bool {
        #[cfg(not(target_os = "macos"))]
        {
            mods.contains(Modifiers::ALT)
        }
        #[cfg(target_os = "macos")]
        {
            mods.contains(Modifiers::ALT)
                && self
                    .app
                    .config(|c| c.macos_option_as_alt)
                    .matches_held(&self.held_mod_codes.borrow())
        }
    }

    /// Track a held/released physical modifier `Code` (no-op for
    /// non-modifier keys). Runs at the top of `on_key` so the updated
    /// set is what `effective_mods` sees for this same event.
    pub(super) fn track_held_modifier(&self, pressed: bool, code: Code) {
        if natural_mod(code).is_empty() {
            return;
        }
        if pressed {
            self.held_mod_codes.borrow_mut().insert(code);
        } else {
            self.held_mod_codes.borrow_mut().remove(&code);
        }
    }

    pub(super) fn on_key(&self, pressed: bool, key: &Key, code: Code, mods: Modifiers) -> bool {
        if pressed {
            self.clear_notify_badge();
        }
        self.track_held_modifier(pressed, code);
        let mods = self.effective_mods(mods);
        // Overlay pages capture keys first: palette query, settings
        // commit/close, then the search bar's query.
        if pressed && self.app.palette_open.snapshot() && self.palette_key(key, mods) {
            return true;
        }
        if pressed && self.app.settings_open.snapshot() && self.settings_key(key, mods) {
            return true;
        }
        if pressed && self.search.borrow().is_some() && self.search_key(key, mods) {
            return true;
        }
        if pressed && self.session.title_prompt_open.snapshot() && self.title_prompt_key(key, mods)
        {
            return true;
        }
        // Paste-protection overlay captures Enter/Escape; other keys
        // fall through so the pending paste can't swallow input.
        if pressed && self.session.pending_paste.snapshot().is_some() {
            match key {
                Key::Named(NamedKey::Enter) => {
                    self.paste_confirm(true);
                    return true;
                }
                Key::Named(NamedKey::Escape) => {
                    self.paste_confirm(false);
                    return true;
                }
                _ => {}
            }
        }
        // `clipboard-read = ask` prompt: Enter allows, Escape denies —
        // and the paired text of any printable key is swallowed with it.
        if pressed && self.session.pending_clipboard_read.snapshot() {
            match key {
                Key::Named(NamedKey::Enter) => self.clipboard_read_confirm(true),
                Key::Named(NamedKey::Escape) => self.clipboard_read_confirm(false),
                _ => {}
            }
            self.suppress_key_text.set(true);
            return true;
        }
        // `confirm-close` snackbar: Enter closes, Escape cancels —
        // swallow everything while it waits so no stray byte hits the
        // program we're about to kill.
        if pressed && self.session.pending_close.snapshot().is_some() {
            match key {
                Key::Named(NamedKey::Enter) => {
                    self.app.confirm_close(self.session.id);
                    self.app.refocus(self.session.id);
                }
                Key::Named(NamedKey::Escape) => {
                    self.app.cancel_close_prompt(self.session.id);
                    self.app.refocus(self.session.id);
                }
                _ => {}
            }
            return true;
        }
        // URL hint mode captures keys: digits/Backspace feed the buffer,
        // Enter opens, Escape cancels — everything else cancels and falls
        // through to normal handling.
        if pressed && self.hints.borrow().is_some() && self.hint_key(key) {
            self.suppress_key_text.set(true);
            return true;
        }
        // Keyboard selection mode (`start_selection`): navigation keys
        // extend the mark, Enter copies, Escape cancels; any other key
        // exits and falls through to normal handling.
        if pressed && self.keysel.get().is_some() && self.keysel_key(key) {
            self.suppress_key_text.set(true);
            return true;
        }
        let mode = *self.session.terminal.term.lock().mode();
        if pressed {
            // Config keybinds first — they may re-map or disable defaults.
            // `unbind` skips the default chord table too but still falls
            // through to literal bytes — the reference's semantics: an
            // unbound keypress reaches the shell as its raw escape.
            let mut unbound = false;
            // `unconsumed:` — the bind fires and the press still encodes
            // to the program, skipping the default chord table (the
            // user's bind occupies this slot). `global:`/`all:` always
            // consume (Ghostty).
            let mut fired_unconsumed = false;
            // Key tables (Ghostty 1.3): the active stack is searched
            // innermost-first; an `unbind` in an active table shadows
            // the default map too.
            let table_names: Vec<String> = self
                .session
                .key_tables
                .borrow()
                .iter()
                .map(|(n, _)| n.clone())
                .collect();
            // `>` trigger sequences (Ghostty leader keys): the presses
            // collected so far plus this one form the probe candidate.
            // A bound sequence shadows a plain bind on its prefix chord
            // — the press is captured and waits (`seq_probe` Continue).
            let mut cand = self.session.pending_seq.borrow().clone();
            cand.push(SeqPress {
                key: key.clone(),
                code,
                mods,
            });
            let probe = self.app.config(|c| c.seq_probe(&cand, &table_names));
            if !matches!(probe, SeqProbe::Miss) || cand.len() > 1 {
                return self.seq_resolve(probe, cand, mode);
            }
            match self
                .app
                .config(|c| c.lookup_keybind_tabled(key, code, mods, &table_names))
            {
                Some((trig, Some(action), hit_table)) => {
                    // `performable:` — an unperformable bind does not
                    // consume the press; it falls through to the default
                    // chord table and literal bytes (Ghostty).
                    if trig.performable && !self.action_performable(&action) {
                        // fall through
                    } else {
                        if trig.all {
                            self.do_action_all(action);
                        } else {
                            self.do_action(action);
                        }
                        // One-shot tables retire once any of their
                        // bindings is invoked. `pos` is bound outside the
                        // `if let` so the shared borrow drops before the
                        // mutable one.
                        if let Some(name) = hit_table {
                            let pos = self
                                .session
                                .key_tables
                                .borrow()
                                .iter()
                                .rposition(|(n, once)| *once && *n == name);
                            if let Some(pos) = pos {
                                self.session.key_tables.borrow_mut().remove(pos);
                            }
                        }
                        if trig.unconsumed && !trig.all && !trig.global {
                            fired_unconsumed = true;
                        } else {
                            self.suppress_key_text.set(true);
                            return true;
                        }
                    }
                }
                Some((_, None, _)) => unbound = true, // explicitly disabled
                None => {}
            }
            // `keybind = clear` suppresses the built-in chord table —
            // only configured binds fire (Ghostty).
            if !unbound
                && !fired_unconsumed
                && !self.app.config(|c| c.keybinds_cleared)
                && let Some(action) = action_chord(key, mods).or_else(|| tab_chord(key, code, mods))
            {
                // The builtin table obeys the same performable rule as
                // configured binds on macOS: an action that can't perform
                // (bare Escape with no open search) falls through to
                // literal bytes — except under super, where an
                // unperformable Cmd+key is consumed like an unbound one.
                #[cfg(target_os = "macos")]
                if !self.action_performable(&action) && !mods.contains(Modifiers::META) {
                    // fall through
                } else {
                    self.do_action(action);
                    self.suppress_key_text.set(true);
                    return true;
                }
                #[cfg(not(target_os = "macos"))]
                {
                    self.do_action(action);
                    self.suppress_key_text.set(true);
                    return true;
                }
            }
            let option_as_alt = self.option_acts_as_alt(mods);
            if let Some(bytes) = key_to_bytes(key, code, mods, mode, option_as_alt) {
                // Suppress paired `TextInput` whenever a character key already
                // emitted encoded bytes (e.g. Option+B under
                // `macos-option-as-alt = true` or Alt+char off macOS) so the
                // composed character is never written alongside the ESC bytes.
                if matches!(key, Key::Character(_)) {
                    self.suppress_key_text.set(true);
                }
                // ANSI KAM (`CSI 2 h`, gated by `vt-kam-allowed`):
                // the program holds the keyboard lock — key bytes are
                // dropped, not queued. App keybinds above still fire.
                // `toggle_readonly` drops the same bytes (the surface
                // takes no input) — both consume the key either way.
                if self.session.terminal.proxy.kam_locked() || self.session.readonly.get() {
                    return true;
                }
                self.write(bytes);
                self.clear_selection_on_input();
                self.hide_cursor_on_typing();
                return self.snap_to_bottom_if_scrolled();
            }
            false
        } else if !self.session.pending_seq.borrow().is_empty() {
            // A `>` sequence is collecting — a mid-sequence release
            // produces no bytes.
            true
        } else if let Some(bytes) = key_release_bytes(key, mods, mode) {
            if !self.session.terminal.proxy.kam_locked() && !self.session.readonly.get() {
                self.write(bytes);
                self.clear_selection_on_input();
            }
            false
        } else {
            false
        }
    }

    /// Resolve a `>` sequence probe (Ghostty leader keys). `cand` is the
    /// pending presses plus the current press. Continue keeps
    /// collecting; Fire runs the bound action (`end_key_sequence`
    /// flushes only the prior prefix — the completing press is the
    /// bind's own, and `unconsumed:`/`performable:` miss semantics
    /// flush every press); a broken sequence encodes every captured
    /// press to the program unless a `catch_all` bind ignores the
    /// breaking key.
    pub(super) fn seq_resolve(&self, probe: SeqProbe, cand: Vec<SeqPress>, mode: TermMode) -> bool {
        match probe {
            SeqProbe::Continue => {
                *self.session.pending_seq.borrow_mut() = cand;
                self.suppress_key_text.set(true);
                true
            }
            SeqProbe::Miss => self.seq_flush(cand, mode),
            SeqProbe::Fire(trig, action, hit_table) => {
                self.session.pending_seq.borrow_mut().clear();
                let action = match action {
                    Some(a) => a,
                    // A sequence `unbind` deletes the bind at parse — a
                    // None action reaching here is defensive.
                    None => return self.seq_flush(cand, mode),
                };
                if matches!(action, TermAction::EndKeySequence) {
                    self.write_seq_presses(&cand[..cand.len().saturating_sub(1)], mode);
                    self.suppress_key_text.set(true);
                    return true;
                }
                if trig.performable && !self.action_performable(&action) {
                    // Unperformable mid-sequence: the bind does not
                    // fire; the whole typed prefix flushes through.
                    return self.seq_flush_raw(cand, mode);
                }
                if trig.unconsumed && !trig.all && !trig.global {
                    self.write_seq_presses(&cand, mode);
                }
                if trig.all {
                    self.do_action_all(action);
                } else {
                    self.do_action(action);
                }
                if let Some(name) = hit_table {
                    let pos = self
                        .session
                        .key_tables
                        .borrow()
                        .iter()
                        .rposition(|(n, once)| *once && *n == name);
                    if let Some(pos) = pos {
                        self.session.key_tables.borrow_mut().remove(pos);
                    }
                }
                self.suppress_key_text.set(true);
                true
            }
        }
    }

    /// Broken sequence (Ghostty): encode every captured press to the
    /// program as if no keybind existed — unless a `catch_all` bind
    /// ignoring the breaking key drops the sequence silently.
    pub(super) fn seq_flush(&self, cand: Vec<SeqPress>, mode: TermMode) -> bool {
        let tables: Vec<String> = self
            .session
            .key_tables
            .borrow()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        let ignored = cand.last().is_some_and(|p| {
            matches!(
                self.app.config(|c| c.lookup_catch_all(p.mods, &tables)),
                Some((_, Some(TermAction::Ignore), _))
            )
        });
        self.session.pending_seq.borrow_mut().clear();
        if ignored {
            self.suppress_key_text.set(true);
            return true;
        }
        self.seq_flush_raw(cand, mode)
    }

    /// Encode every press in `cand` and write it to the PTY.
    pub(super) fn seq_flush_raw(&self, cand: Vec<SeqPress>, mode: TermMode) -> bool {
        self.write_seq_presses(&cand, mode);
        self.clear_selection_on_input();
        self.hide_cursor_on_typing();
        self.suppress_key_text.set(true);
        let _ = self.snap_to_bottom_if_scrolled();
        true
    }

    /// Encode a slice of captured presses through the normal key
    /// encoder and write each to the PTY. A plain `Key::Character`
    /// whose text would normally arrive on the following TextInput
    /// event writes its own bytes — that TextInput is suppressed while
    /// the sequence resolves.
    pub(super) fn write_seq_presses(&self, presses: &[SeqPress], mode: TermMode) {
        for p in presses {
            let option_as_alt = self.option_acts_as_alt(p.mods);
            if let Some(bytes) = key_to_bytes(&p.key, p.code, p.mods, mode, option_as_alt) {
                self.write(bytes);
            } else if let Key::Character(text) = &p.key {
                self.write(text.as_bytes().to_vec());
            }
        }
    }

    /// Feed one key into the open command palette. Enter runs the top
    /// match, Escape closes, plain characters edit the query (the surface
    /// keeps keyboard focus — the TextField can't be focused
    /// programmatically, water-rs/hydrolysis#90 — so the binding is driven
    /// from here; a focused field also writes the same binding directly).
    pub(super) fn palette_key(&self, key: &Key, mods: Modifiers) -> bool {
        match key {
            Key::Named(NamedKey::Enter) => {
                let sel = self.app.palette_sel.snapshot().unwrap_or(0);
                self.app.run_palette_at(sel);
                self.app.refocus(self.session.id);
                true
            }
            Key::Named(NamedKey::ArrowDown) => {
                let query = self.app.palette_query.snapshot().to_string();
                let n = crate::app::palette_matches(&self.app, &query).len();
                if n > 0 {
                    self.app.palette_sel.with_mut(|s| {
                        let cur = s.unwrap_or(0);
                        *s = Some((cur + 1).min(n - 1));
                    });
                    self.app
                        .palette_scroll
                        .scroll_to(self.app.palette_sel.snapshot().unwrap_or(0));
                }
                true
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.app.palette_sel.with_mut(|s| {
                    let cur = s.unwrap_or(0);
                    *s = Some(cur.saturating_sub(1));
                });
                self.app
                    .palette_scroll
                    .scroll_to(self.app.palette_sel.snapshot().unwrap_or(0));
                true
            }
            Key::Named(NamedKey::Escape) => {
                self.app.palette_open.set(false);
                self.app.palette_field_focus.set(None);
                self.app.refocus(self.session.id);
                true
            }
            Key::Named(NamedKey::Backspace) if mods.is_empty() => {
                let mut q = self.app.palette_query.snapshot().to_string();
                q.pop();
                self.app.palette_query.set_from(q);
                self.app.palette_sel.set(Some(0));
                self.app.palette_scroll.scroll_to(0);
                true
            }
            // Printable keys: consume here — the text itself arrives via
            // `SurfaceInputEvent::TextInput` (see `on_text`). Mod-chords
            // (Ctrl+Shift+P to close, etc.) fall through to the chord path.
            Key::Character(_)
                if !mods.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::META) =>
            {
                true
            }
            _ => false,
        }
    }

    /// `prompt_title` keys: Enter renames, Escape cancels, Backspace
    /// edits; text arrives via `on_text` (same unfocusable-TextField
    /// caveat as the palette — hydrolysis#90 — so the binding is
    /// driven here).
    pub(super) fn title_prompt_key(&self, key: &Key, mods: Modifiers) -> bool {
        match key {
            Key::Named(NamedKey::Enter) => {
                let q = self.session.title_query.snapshot();
                match self.session.title_prompt_target.get() {
                    crate::app::TitleTarget::Tab => {
                        self.app.set_tab_title(self.session.id, Some(q.to_string()));
                    }
                    crate::app::TitleTarget::Window => {
                        self.app.window_title.set(self.app.title_with_subtitle(&q));
                    }
                    crate::app::TitleTarget::Surface => {
                        self.app.set_session_title(self.session.id, q);
                    }
                }
                self.session.title_prompt_open.set(false);
                self.session.title_field_focus.set(None);
                self.app.refocus(self.session.id);
                true
            }
            Key::Named(NamedKey::Escape) => {
                self.session.title_prompt_open.set(false);
                self.session.title_field_focus.set(None);
                self.app.refocus(self.session.id);
                true
            }
            Key::Named(NamedKey::Backspace) if mods.is_empty() => {
                let mut q = self.session.title_query.snapshot().to_string();
                q.pop();
                self.session.title_query.set_from(q);
                true
            }
            // Printable chars are consumed here so no PTY bytes escape;
            // their text arrives via `on_text`.
            Key::Character(_)
                if !mods.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::META) =>
            {
                true
            }
            _ => false,
        }
    }

    /// Feed one key into search state. Returns true when consumed.
    pub(super) fn search_key(&self, key: &Key, mods: Modifiers) -> bool {
        match key {
            Key::Named(NamedKey::Enter) => {
                // Enter: next match; Shift+Enter: previous.
                self.search_step(if mods.contains(Modifiers::SHIFT) {
                    -1
                } else {
                    1
                });
                true
            }
            Key::Named(NamedKey::Escape) => {
                self.session.search_open.set(false);
                self.session.search_field_focus.set(None);
                self.app.refocus(self.session.id);
                true
            }
            Key::Named(NamedKey::Backspace) => {
                let mut q = self.session.search_query.snapshot().to_string();
                q.pop();
                self.session.search_query.set_from(q);
                true
            }
            Key::Named(NamedKey::ArrowUp)
            | Key::Named(NamedKey::ArrowDown)
            | Key::Named(NamedKey::ArrowLeft)
            | Key::Named(NamedKey::ArrowRight)
            | Key::Named(NamedKey::PageUp)
            | Key::Named(NamedKey::PageDown)
            | Key::Named(NamedKey::Tab)
            | Key::Named(NamedKey::F1)
            | Key::Named(NamedKey::F2)
            | Key::Named(NamedKey::F3)
            | Key::Named(NamedKey::F4)
            | Key::Named(NamedKey::F5)
            | Key::Named(NamedKey::F6)
            | Key::Named(NamedKey::F7)
            | Key::Named(NamedKey::F8)
            | Key::Named(NamedKey::F9)
            | Key::Named(NamedKey::F10)
            | Key::Named(NamedKey::F11)
            | Key::Named(NamedKey::F12) => false,
            // Printable keys append to the query — TextInput also arrives,
            // so here we only consume to suppress the PTY path. Mod-chords
            // (Ctrl+Shift+P, Ctrl+C, …) fall through to the chord path.
            Key::Character(_)
                if !mods.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::META) =>
            {
                true
            }
            _ => false,
        }
    }

    /// Feed one key into the open settings page: Enter applies, Escape
    /// closes, printable keys are swallowed (edits go through the
    /// controls' own focus/pointer path).
    pub(super) fn settings_key(&self, key: &Key, mods: Modifiers) -> bool {
        match key {
            Key::Named(NamedKey::Enter) => {
                self.app.apply_settings();
                self.app.refocus(self.session.id);
                true
            }
            Key::Named(NamedKey::Escape) => {
                self.app.settings_open.set(false);
                self.app.refocus(self.session.id);
                true
            }
            // Printable keys: swallowed (controls own their own editing);
            // mod-chords like Ctrl+Shift+, fall through to close/toggle.
            Key::Character(_)
                if !mods.intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::META) =>
            {
                true
            }
            _ => false,
        }
    }

    /// `performable:` keybind gate — whether the action can be
    /// performed right now (Ghostty): an unperformable bind does not
    /// consume the keypress and the event falls through to normal
    /// input as if the bind were absent.
    pub(super) fn action_performable(&self, action: &TermAction) -> bool {
        match action {
            // Selection-scoped actions need a live selection.
            TermAction::Copy
            | TermAction::ClearSelection
            | TermAction::SearchSelection
            | TermAction::ScrollToSelection
            | TermAction::WriteSelectionFile(_) => {
                self.session.terminal.term.lock().selection.is_some()
            }
            // Last-output copy needs the OSC 133 mark trail.
            TermAction::CopyLastOutput | TermAction::WriteLastOutputFile(_) => !self
                .session
                .terminal
                .prompt_marks
                .lock()
                .unwrap()
                .is_empty(),
            // URL copy needs a link under the pointer.
            TermAction::CopyUrlToClipboard => {
                let (x, y) = self.pointer_at.get();
                self.link_at(self.grid_point(x, y)).is_some()
            }
            // Paste reads each clipboard synchronously.
            TermAction::Paste => !self.clipboard_text().is_empty(),
            #[cfg(target_os = "linux")]
            TermAction::PasteFromSelection => self.primary_text().is_some(),
            #[cfg(not(target_os = "linux"))]
            TermAction::PasteFromSelection => false,
            // Scroll actions need scrollback to move through.
            TermAction::ScrollPageUp
            | TermAction::ScrollPageDown
            | TermAction::ScrollPageLines(_)
            | TermAction::ScrollPageFractional(_)
            | TermAction::ScrollToTop
            | TermAction::ScrollToBottom
            | TermAction::ScrollToRow(_)
            | TermAction::ScrollToFraction(_)
            | TermAction::JumpToPrompt(_)
            | TermAction::ClearScrollback => {
                self.session.terminal.term.lock().grid().history_size() > 0
            }
            TermAction::NavigateSearch(_) | TermAction::EndSearch => self.search.borrow().is_some(),
            // Everything else is performable whenever dispatched.
            _ => true,
        }
    }

    /// `mouse-hide-while-typing`: hide the pointer on real typed input via
    /// `CursorStyle::Hidden`.
    pub(super) fn hide_cursor_on_typing(&self) {
        if !self.app.config(|c| c.mouse_hide_typing) {
            return;
        }
        self.typing_hidden.set(true);
        self.sync_hover_cursor();
    }

    /// Append typed text — palette query while open, search query when
    /// searching, else PTY. Returns true when the text changed scene or
    /// UI state (needs a frame); PTY passthrough returns false.
    pub(super) fn on_text(&self, text: &str) -> bool {
        if self.app.settings_open.snapshot() {
            return true;
        }
        if self.app.palette_open.snapshot() {
            let mut q = self.app.palette_query.snapshot().to_string();
            q.push_str(text);
            self.app.palette_query.set_from(q);
            self.app.palette_sel.set(Some(0));
            self.app.palette_scroll.scroll_to(0);
            return true;
        }
        if self.session.title_prompt_open.snapshot() {
            let mut q = self.session.title_query.snapshot().to_string();
            q.push_str(text);
            self.session.title_query.set_from(q);
            return true;
        }
        if self.search.borrow().is_some() {
            let mut q = self.session.search_query.snapshot().to_string();
            q.push_str(text);
            self.session.search_query.set_from(q);
            return true;
        }
        // Text arriving while a paste is pending is the user's real
        // input — the overlay is modal on the paste, not on typing.
        if self.session.pending_paste.snapshot().is_some()
            || self.session.pending_close.snapshot().is_some()
        {
            return true;
        }
        // Hint-mode digits are already consumed by `hint_key`'s Character
        // arm — swallow the paired TextInput so nothing reaches the PTY.
        if self.hints.borrow().is_some() {
            return true;
        }
        // ANSI KAM: committed text (the IME/composition path — xdotool
        // and IME input land here, not in `on_key`) is dropped while
        // the program holds the keyboard lock. `toggle_readonly` drops
        // the same text.
        if self.session.terminal.proxy.kam_locked() || self.session.readonly.get() {
            return true;
        }
        self.write(text.as_bytes().to_vec());
        self.clear_selection_on_input();
        self.hide_cursor_on_typing();
        self.snap_to_bottom_if_scrolled()
    }

    pub(super) fn on_pointer_move(&self, x: f64, y: f64) {
        // `focus-follows-mouse`: entering this pane records it as the
        // tab's focused split (app-level record — GUI key focus still
        // needs a press until hydrolysis#126).
        if self.app.config(|c| c.focus_follows_mouse) {
            self.app.focus_pane(self.session.id);
        }
        let (col, row) = self.viewport_cell(x, y);
        let mode = self.mouse_mode();

        // `mouse-shift-capture`: under mouse reporting a shifted press/
        // drag bypasses the program and selects locally — unless
        // `always`, which reports the event (shift bit included).
        let shift_override = self.modifiers.get().contains(Modifiers::SHIFT)
            && self
                .app
                .config(|c| c.mouse_shift_capture != MouseShiftCapture::Always);
        if mode.intersects(TermMode::MOUSE_MODE) && !shift_override {
            // Drag while held, else any-cell motion tracking (1003) isn't in
            // TermMode — only report while a button is held (button-motion).
            if let Some(button) = self.held_button.get() {
                if let Some(bytes) = mouse::encode(
                    MouseAction::Drag(button),
                    CellPos { col, row },
                    self.modifiers.get(),
                    mode,
                ) {
                    self.write(bytes);
                }
            } else if let Some(bytes) = mouse::encode(
                MouseAction::Motion,
                CellPos { col, row },
                self.modifiers.get(),
                mode,
            ) {
                self.write(bytes);
            }
        }

        self.update_hover(x, y);

        if self.selecting.get() {
            let point = self.grid_point(x, y);
            let side = self.cell_side(x);
            let mut term = self.session.terminal.term.lock();
            if let Some(sel) = &mut term.selection {
                sel.update(point, side);
            }
        }
    }

    /// The term's mode as the mouse path sees it — `toggle_mouse_reporting`
    /// and `mouse-reporting = false` both mask the program's DEC mouse
    /// bits (1000/1002/1003 + encodings) so pointer events stay local.
    pub(super) fn mouse_mode(&self) -> TermMode {
        let mode = *self.session.terminal.term.lock().mode();
        if self.session.mouse_reporting_off.get() || !self.app.config(|c| c.mouse_reporting) {
            mode & !TermMode::MOUSE_MODE
        } else {
            mode
        }
    }

    /// The `open-link-modifier` config as a `Modifiers` flag.
    pub(super) fn link_modifier(&self) -> Modifiers {
        match self.app.config(|c| c.open_link_modifier) {
            crate::config::LinkMod::Ctrl => Modifiers::CONTROL,
            crate::config::LinkMod::Shift => Modifiers::SHIFT,
            crate::config::LinkMod::Alt => Modifiers::ALT,
            crate::config::LinkMod::Super => Modifiers::META,
        }
    }

    /// Refresh the context menu's pointer-time snapshot — the link
    /// under the pointer and selection liveness. The framework claims
    /// the secondary button for the menu itself (`hit_test.rs` delivers
    /// `pointer_move` but not `pointer_button` when a `.context_menu`
    /// encloses the surface), so this runs on every pointer move — the
    /// press's move arrives before the claim — and on grid scrolls,
    /// which re-map the cell under a still pointer.
    pub(super) fn refresh_menu_ctx(&self) {
        let (x, y) = self.pointer_at.get();
        let ctx = crate::app::MenuCtx {
            url: self.link_at(self.grid_point(x, y)).map(Str::from),
            sel: self.session.terminal.term.lock().selection.is_some(),
        };
        self.session.menu_ctx.set(ctx);
    }

    /// Link-hover affordance: while the `open-link-modifier` is held,
    /// underline the link under the pointer and switch the cursor to a
    /// pointing hand. Re-runs on pointer moves and on modifier-chord
    /// changes.
    pub(super) fn update_hover(&self, x: f64, y: f64) {
        self.pointer_at.set((x, y));
        if self
            .app
            .config(|c| c.right_click_action == crate::config::RightClickAction::ContextMenu)
        {
            self.refresh_menu_ctx();
        }
        // `link-hover = false` disables the whole hover response —
        // underline, pointer cursor and preview chip (Ghostty).
        let segs = if self.modifiers.get().contains(self.link_modifier())
            && self.app.config(|c| c.link_hover)
        {
            self.link_span_at(self.grid_point(x, y))
        } else {
            Vec::new()
        };
        if segs != *self.hover_link.borrow() {
            *self.hover_link.borrow_mut() = segs;
        }
        // `link-previews` — the hovered link's target in the pane's
        // status chip; `osc8` previews only stored hyperlinks, since a
        // detected URL's text may differ from its target (Ghostty).
        let hover_text = if self.hover_link.borrow().is_empty()
            || self.app.config(|c| c.link_previews) == crate::config::LinkPreviews::False
        {
            String::new()
        } else {
            let point = self.grid_point(x, y);
            let is_osc8 = {
                let term = self.session.terminal.term.lock();
                term.grid()[point].hyperlink().is_some()
            };
            if is_osc8 || self.app.config(|c| c.link_previews) == crate::config::LinkPreviews::True
            {
                self.link_at(point).unwrap_or_default()
            } else {
                String::new()
            }
        };
        if self.session.link_hover_text.snapshot().as_str() != hover_text.as_str() {
            self.session.link_hover_text.set_from(hover_text);
        }
        self.sync_hover_cursor();
    }

    /// Link span under `point` for the Ctrl+hover affordance: the OSC8
    /// run with the same uri on this row first, else the plain-text URL
    /// on the logical line mapped back to viewport segments.
    pub(super) fn link_span_at(&self, point: Point) -> Vec<(usize, usize, usize)> {
        let term = self.session.terminal.term.lock();
        let grid = term.grid();
        let osc8 = self.app.config(|c| c.link_osc8);
        let uri_at = |p: Point| {
            osc8.then(|| grid[p].hyperlink().map(|h| h.uri().to_string()))
                .flatten()
        };
        if let Some(uri) = uri_at(point) {
            let line = point.line.0;
            let same =
                |c: usize| uri_at(Point::new(Line(line), Column(c))).is_some_and(|u| u == uri);
            let mut c0 = point.column.0;
            let mut c1 = c0 + 1;
            while c0 > 0 && same(c0 - 1) {
                c0 -= 1;
            }
            while c1 < grid.columns() && same(c1) {
                c1 += 1;
            }
            let row = line + grid.display_offset() as i32;
            return if row >= 0 {
                vec![(c0, c1, row as usize)]
            } else {
                Vec::new()
            };
        }
        // `link-url = false` disables detected URLs; OSC8 hyperlinks
        // (explicit markup) still resolve above, like Ghostty — and
        // `link = <regex>` patterns still apply.
        let (url_on, patterns) = self.app.config(|c| (c.link_url, c.link_patterns.clone()));
        if !url_on && patterns.is_empty() {
            return Vec::new();
        }
        let lm = logical_line_at(grid, point.line.0);
        let cols = grid.columns();
        let offset = grid.display_offset() as i32;
        let screen = grid.screen_lines() as i32;
        let Some(idx) = lm
            .marks
            .iter()
            .rfind(|m| m.1 == point.line.0 && m.2 <= point.column.0)
            .map(|m| m.0)
        else {
            return Vec::new();
        };
        for (s, e) in url_spans(&lm.chars, &patterns, url_on) {
            if idx >= s && idx < e {
                return span_segments(&lm, s, e, cols)
                    .into_iter()
                    .filter_map(|(c0, c1, l)| {
                        let r = l + offset;
                        (r >= 0 && r < screen).then_some((c0, c1, r as usize))
                    })
                    .collect();
            }
        }
        Vec::new()
    }

    pub(super) fn on_pointer_button(
        &self,
        pressed: bool,
        button: SurfacePointerButton,
        x: f64,
        y: f64,
    ) {
        let (col, row) = self.viewport_cell(x, y);
        let mode = self.mouse_mode();

        // `mouse-shift-capture`: same gate as motion — shift bypasses
        // reporting unless `always`.
        let shift_override = self.modifiers.get().contains(Modifiers::SHIFT)
            && self
                .app
                .config(|c| c.mouse_shift_capture != MouseShiftCapture::Always);
        if mode.intersects(TermMode::MOUSE_MODE) && !shift_override {
            let action = if pressed {
                let b = mouse::press_button(button);
                self.held_button.set(Some(b));
                MouseAction::Press(b)
            } else {
                self.held_button.set(None);
                MouseAction::Release
            };
            if let Some(bytes) =
                mouse::encode(action, CellPos { col, row }, self.modifiers.get(), mode)
            {
                self.write(bytes);
            }
            return;
        }

        if pressed {
            self.clear_notify_badge();
            match button {
                SurfacePointerButton::Primary => {
                    // <open-link-modifier>+click opens a link.
                    if self.modifiers.get().contains(self.link_modifier())
                        && self.open_link_at(self.grid_point(x, y))
                    {
                        return;
                    }
                    // Alt+drag = block selection; otherwise multi-click by timing.
                    let now = Instant::now();
                    let count = self
                        .last_click
                        .get()
                        .filter(|(t, r, c, _)| {
                            now.duration_since(*t)
                                < Duration::from_millis(self.app.config(|c| c.click_interval))
                                && r.abs_diff(row) <= MULTI_CLICK_RANGE
                                && c.abs_diff(col) <= MULTI_CLICK_RANGE
                        })
                        .map(|(_, _, _, n)| n + 1)
                        .unwrap_or(1);
                    self.click_count_reset(count);
                    let ty = if self.modifiers.get().contains(Modifiers::ALT) {
                        SelectionType::Block
                    } else {
                        match count {
                            2 => SelectionType::Semantic,
                            3.. => SelectionType::Lines,
                            _ => SelectionType::Simple,
                        }
                    };
                    let point = self.grid_point(x, y);
                    let side = self.cell_side(x);
                    let mut term = self.session.terminal.term.lock();
                    term.selection = Some(Selection::new(ty, point, side));
                    drop(term);
                    self.selecting.set(true);
                    self.last_click.set(Some((now, row, col, count)));
                }
                SurfacePointerButton::Middle => {
                    // `middle-click-action`: `primary-paste` pastes the
                    // selection clipboard — following `copy-on-select`:
                    // `clipboard` (Both) makes it read the standard
                    // clipboard instead (Ghostty middle-click semantics).
                    match self.app.config(|c| c.middle_click_action) {
                        crate::config::MiddleClickAction::PrimaryPaste => {
                            if matches!(
                                self.app.config(|c| c.copy_on_select),
                                crate::config::CopyOnSelect::Both
                            ) {
                                self.paste_clipboard();
                            }
                            #[cfg(target_os = "linux")]
                            {
                                if let Some(text) = self.primary_text() {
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
                        }
                        // `clipboard-paste` — the standard clipboard.
                        crate::config::MiddleClickAction::ClipboardPaste => self.paste_clipboard(),
                        crate::config::MiddleClickAction::Ignore => {}
                    }
                }
                SurfacePointerButton::Secondary => {
                    match self.app.config(|c| c.right_click_action) {
                        crate::config::RightClickAction::Ignore => {}
                        crate::config::RightClickAction::Copy => {
                            self.copy_selection();
                        }
                        crate::config::RightClickAction::Paste => {
                            self.paste_clipboard();
                        }
                        crate::config::RightClickAction::CopyOrPaste => {
                            // Ghostty `copy-or-paste`: copy when a
                            // selection is live, paste otherwise.
                            let has_sel = {
                                let term = self.session.terminal.term.lock();
                                term.selection.as_ref().is_some_and(|s| !s.is_empty())
                            };
                            if has_sel {
                                self.copy_selection();
                            } else {
                                self.paste_clipboard();
                            }
                        }
                        crate::config::RightClickAction::ContextMenu => {
                            // The framework's `.context_menu` claims the
                            // secondary button before it reaches the
                            // surface (the menu acts on the focused
                            // surface), so no press-side work is possible
                            // here — the menu's `menu_ctx` snapshot is
                            // refreshed on pointer moves instead
                            // (`refresh_menu_ctx`).
                        }
                    }
                }
                _ => {}
            }
        } else if button == SurfacePointerButton::Primary {
            self.selecting.set(false);
            let mut term = self.session.terminal.term.lock();
            if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                // Click without drag (tiny movement) clears the selection.
                term.selection = None;
                // `cursor-click-to-move`: a click on the cursor's row
                // emits left/right arrows so the line editor moves its
                // input cursor (Ghostty `cursor-click-to-move`).
                if self.app.config(|c| c.cursor_click_to_move) && term.grid().display_offset() == 0
                {
                    let cur = term.grid().cursor.point;
                    if row as i64 == i64::from(cur.line.0) && col != cur.column.0 {
                        let delta = col as i64 - cur.column.0 as i64;
                        let bytes = cursor_click_seq(delta);
                        drop(term);
                        self.write(bytes);
                    }
                }
            } else {
                let mode = self.app.config(|c| c.copy_on_select);
                if mode != crate::config::CopyOnSelect::Disabled {
                    drop(term);
                    self.copy_on_select(mode);
                }
            }
        }
    }

    pub(super) fn click_count_reset(&self, count: u8) {
        // Beyond triple-click the count wraps back to a simple drag.
        if count > 3 {
            self.last_click.set(None);
        }
    }

    pub(super) fn on_scroll(&self, x: f64, y: f64, _dx: f64, dy: f64, unit: ScrollUnit) {
        let (col, row) = self.viewport_cell(x, y);
        let mode = self.mouse_mode();

        let lines_delta = match unit {
            ScrollUnit::Line => dy,
            ScrollUnit::Pixel => {
                let h = self.geometry.get().metrics.cell_h as f64;
                let accum = self.scroll_accum_px.get() + dy;
                let lines = (accum / h).trunc();
                self.scroll_accum_px.set(accum - lines * h);
                lines
            }
        } * f64::from(self.app.config(|c| c.mouse_scroll_multiplier));

        let shift_override = self.modifiers.get().contains(Modifiers::SHIFT)
            && self
                .app
                .config(|c| c.mouse_shift_capture != MouseShiftCapture::Always);
        if mode.intersects(TermMode::MOUSE_MODE) && !shift_override {
            if let Some((btn, count)) = mouse::wheel_button(lines_delta) {
                for _ in 0..count {
                    if let Some(bytes) = mouse::encode(
                        MouseAction::Wheel(btn),
                        CellPos { col, row },
                        self.modifiers.get(),
                        mode,
                    ) {
                        self.write(bytes);
                    }
                }
            }
            return;
        }

        // Alternate scroll: in the alt screen send arrow keys instead.
        if mode.contains(TermMode::ALTERNATE_SCROLL) && mode.contains(TermMode::ALT_SCREEN) {
            let key = if dy > 0.0 { b"\x1bOB" } else { b"\x1bOA" };
            let app_cursor = mode.contains(TermMode::APP_CURSOR);
            let seq: &[u8] = if !app_cursor && dy > 0.0 {
                b"\x1b[B"
            } else if !app_cursor {
                b"\x1b[A"
            } else {
                key
            };
            for _ in 0..lines_delta.abs().max(1.0) as usize {
                self.write(seq.to_vec());
            }
            return;
        }

        *self.hints.borrow_mut() = None; // viewport moved — stale chips would mislead
        let mut term = self.session.terminal.term.lock();
        term.scroll_display(Scroll::Delta(-lines_delta as i32));
        drop(term);
        // The cell under a still pointer changed with the viewport.
        if self
            .app
            .config(|c| c.right_click_action == crate::config::RightClickAction::ContextMenu)
        {
            self.refresh_menu_ctx();
        }
    }

    // -- canvas plumbing ------------------------------------------------------

    pub fn handle_input(&self, event: &SurfaceInputEvent) {
        if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
            log::debug!(
                target: "hydroterm::input",
                session = self.session.id,
                ?event,
                "surface input"
            );
        }
        if self.input_stats {
            self.stat_events.set(self.stat_events.get() + 1);
            if let SurfaceInputEvent::Key { pressed: true, .. } = event {
                self.stat_keys.set(self.stat_keys.get() + 1);
                let n = self.stat_keys.get();
                let now = Instant::now();
                let prev = self.last_key_at.replace(Some(now));
                if let Some(prev) = prev {
                    let gap = (now - prev).as_secs_f64() * 1000.0;
                    log::debug!(
                        target: "hydroterm::stats",
                        key = n,
                        gap_ms = gap,
                        "istats key"
                    );
                }
            }
        }
        let needs_frame = match event {
            SurfaceInputEvent::Focus(gained) => {
                self.on_focus(*gained);
                true
            }
            SurfaceInputEvent::Modifiers(mods) => {
                self.modifiers.set(self.effective_mods(*mods));
                let (x, y) = self.pointer_at.get();
                self.update_hover(x, y);
                false
            }
            SurfaceInputEvent::PointerMove { position } => {
                if self.typing_hidden.get() {
                    self.typing_hidden.set(false);
                    self.sync_hover_cursor();
                }
                let (w, h) = self.session.pane_px.snapshot();
                self.session
                    .note_shader_mouse_move(position.x as f32, position.y as f32, w, h);
                self.on_pointer_move(position.x, position.y);
                true
            }
            SurfaceInputEvent::PointerButton {
                pressed,
                button,
                position,
                ..
            } => {
                if self.typing_hidden.get() {
                    self.typing_hidden.set(false);
                    self.sync_hover_cursor();
                }
                let (w, h) = self.session.pane_px.snapshot();
                let (px, py) = (position.x as f32, position.y as f32);
                self.shader_click.set((px, py, *pressed));
                self.session
                    .note_shader_mouse_button(px, py, *pressed, w, h);
                self.on_pointer_button(*pressed, *button, position.x, position.y);
                true
            }
            SurfaceInputEvent::Scroll {
                position,
                delta_x,
                delta_y,
                unit,
                ..
            } => {
                self.on_scroll(position.x, position.y, *delta_x, *delta_y, *unit);
                true
            }
            SurfaceInputEvent::Key {
                pressed,
                key,
                code,
                modifiers,
                repeat: _,
            } => {
                if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                    log::debug!(
                        target: "hydroterm::input",
                        pressed,
                        ?key,
                        ?code,
                        ?modifiers,
                        "key"
                    );
                }
                if *pressed {
                    self.suppress_key_text.set(false);
                }
                self.on_key(*pressed, key, *code, *modifiers)
            }
            SurfaceInputEvent::TextInput(text) => {
                if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                    log::debug!(target: "hydroterm::input", ?text, "text");
                }
                if self.suppress_key_text.get() {
                    self.suppress_key_text.set(false);
                    false
                } else {
                    self.on_text(text.as_str())
                }
            }
            SurfaceInputEvent::Paste(text) => self.paste_with_protection(text.as_str()),
            SurfaceInputEvent::CompositionStart => {
                if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                    log::debug!(target: "hydroterm::input", "ime start");
                }
                *self.preedit.borrow_mut() = Some((String::new(), 0));
                self.clear_selection_on_input();
                true
            }
            SurfaceInputEvent::CompositionUpdate { text, caret } => {
                if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                    log::debug!(target: "hydroterm::input", ?text, ?caret, "ime update");
                }
                let caret_pos = match caret {
                    Some(c) => *c,
                    None => text.len(),
                };
                *self.preedit.borrow_mut() = Some((text.to_string(), caret_pos));
                true
            }
            SurfaceInputEvent::CompositionCommit(text) => {
                if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                    log::debug!(target: "hydroterm::input", ?text, "ime commit");
                }
                *self.preedit.borrow_mut() = None;
                let _ = self.on_text(text.as_str());
                true
            }
            SurfaceInputEvent::CompositionCancel => {
                if std::env::var_os("HYDROTERM_DEBUG_INPUT").is_some() {
                    log::debug!(target: "hydroterm::input", "ime cancel");
                }
                *self.preedit.borrow_mut() = None;
                true
            }
            _ => false,
        };
        if needs_frame {
            self.bump_frame();
        }
    }
}

impl SurfaceShared {
    /// `selection-clear-on-typing` (Ghostty default true): a keypress
    /// that produced PTY bytes — or the start of an IME composition —
    /// drops the selection highlight. `= false` keeps it (click and
    /// Escape still clear manually).
    pub(super) fn clear_selection_on_input(&self) {
        if !self.app.config(|c| c.selection_clear_on_typing) {
            return;
        }
        let mut term = self.session.terminal.term.lock();
        term.selection = None;
    }

    /// Keyboard input bound for the PTY snaps the viewport back to the
    /// live edge — the alacritty/kitty convention; `scroll-to-bottom`
    /// without `keystroke` leaves the viewport where the user scrolled it.
    /// Returns true when the viewport moved (needs a frame).
    pub(super) fn snap_to_bottom_if_scrolled(&self) -> bool {
        if !self.app.config(|c| c.scroll_bottom_keystroke) {
            return false;
        }
        self.snap_viewport_to_bottom()
    }

    /// Paste-like interactions (`paste_text` — menu paste, Shift+Insert,
    /// middle-click PRIMARY, drop, confirmed paste) snap the viewport to
    /// the cursor under `scroll-to-cursor` — a separate gate from
    /// `scroll-to-bottom`'s `keystroke` item, which covers key bytes only.
    pub(super) fn snap_to_cursor_if_scrolled(&self) -> bool {
        if !self.app.config(|c| c.scroll_to_cursor) {
            return false;
        }
        self.snap_viewport_to_bottom()
    }

    /// Shared snap: scroll to the live edge if the user has scrolled
    /// back. Returns true when the viewport moved (needs a frame).
    pub(super) fn snap_viewport_to_bottom(&self) -> bool {
        let mut term = self.session.terminal.term.lock();
        if term.grid().display_offset() == 0 {
            return false;
        }
        term.scroll_display(Scroll::Bottom);
        true
    }

    /// IME window position: the cell under the caret, in canvas-local
    /// logical points.
    pub fn ime_caret_rect(&self) -> Option<UiRect> {
        let geo = self.geometry.get();
        if geo.cursor_row < 0 {
            return None;
        }
        let m = geo.metrics;
        let x = geo.pad_x + geo.cursor_col as f32 * m.cell_w;
        let y = geo.pad_y + geo.cursor_row as f32 * m.cell_h;
        Some(UiRect::new(UiPoint::new(x, y), UiSize::new(2.0, m.cell_h)))
    }
}
