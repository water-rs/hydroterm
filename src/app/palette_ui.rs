use super::*;

/// A command-palette row: display name, chord hint, action.
pub struct PaletteItem {
    pub name: &'static str,
    pub action: TermAction,
}

/// Everything reachable from the palette — same actions as keybinds.
pub const PALETTE_ITEMS: &[PaletteItem] = &[
    PaletteItem {
        name: "New Tab",
        action: TermAction::NewTab,
    },
    PaletteItem {
        name: "New Window",
        action: TermAction::NewWindow,
    },
    PaletteItem {
        name: "Reload Config",
        action: TermAction::ReloadConfig,
    },
    PaletteItem {
        name: "Close Pane / Tab",
        #[cfg(target_os = "macos")]
        action: TermAction::CloseSurface,
        #[cfg(not(target_os = "macos"))]
        action: TermAction::CloseTab,
    },
    #[cfg(target_os = "macos")]
    PaletteItem {
        name: "Close Tab",
        action: TermAction::CloseTab,
    },
    PaletteItem {
        name: "Split Right",
        action: TermAction::SplitRight,
    },
    PaletteItem {
        name: "Split Down",
        action: TermAction::SplitDown,
    },
    PaletteItem {
        name: "Toggle Pane Zoom",
        action: TermAction::PaneZoom,
    },
    PaletteItem {
        name: "Equalize Splits",
        action: TermAction::EqualizeSplits,
    },
    PaletteItem {
        name: "Focus Next Pane",
        action: TermAction::FocusNextPane,
    },
    PaletteItem {
        name: "Focus Previous Pane",
        action: TermAction::FocusPrevPane,
    },
    PaletteItem {
        name: "Copy",
        action: TermAction::Copy,
    },
    PaletteItem {
        name: "Paste",
        action: TermAction::Paste,
    },
    PaletteItem {
        name: "Select All",
        action: TermAction::SelectAll,
    },
    PaletteItem {
        name: "Find in Buffer",
        action: TermAction::Search,
    },
    PaletteItem {
        name: "Settings",
        action: TermAction::Settings,
    },
    PaletteItem {
        name: "Clear Scrollback",
        action: TermAction::ClearScrollback,
    },
    PaletteItem {
        name: "Clear Screen",
        action: TermAction::ClearScreen,
    },
    PaletteItem {
        name: "Reset Terminal",
        action: TermAction::Reset,
    },
    PaletteItem {
        name: "Write Screen to File",
        action: TermAction::WriteScreenFile(crate::keys::FileSink::Open),
    },
    PaletteItem {
        name: "Write Scrollback to File",
        action: TermAction::WriteScrollbackFile(crate::keys::FileSink::Open),
    },
    PaletteItem {
        name: "Write Selection to File",
        action: TermAction::WriteSelectionFile(crate::keys::FileSink::Open),
    },
    PaletteItem {
        name: "Write Last Output to File",
        action: TermAction::WriteLastOutputFile(crate::keys::FileSink::Open),
    },
    PaletteItem {
        name: "Scroll to Selection",
        action: TermAction::ScrollToSelection,
    },
    PaletteItem {
        name: "Clear Selection",
        action: TermAction::ClearSelection,
    },
    PaletteItem {
        name: "Open Config",
        action: TermAction::OpenConfig,
    },
    PaletteItem {
        name: "Increase Font Size",
        action: TermAction::IncreaseFontSize(1),
    },
    PaletteItem {
        name: "Decrease Font Size",
        action: TermAction::DecreaseFontSize(1),
    },
    PaletteItem {
        name: "Reset Font Size",
        action: TermAction::FontReset,
    },
    PaletteItem {
        name: "Jump to Previous Prompt",
        action: TermAction::JumpToPrompt(-1),
    },
    PaletteItem {
        name: "Jump to Next Prompt",
        action: TermAction::JumpToPrompt(1),
    },
    PaletteItem {
        name: "Scroll to Top",
        action: TermAction::ScrollToTop,
    },
    PaletteItem {
        name: "Scroll to Bottom",
        action: TermAction::ScrollToBottom,
    },
    PaletteItem {
        name: "Scroll Page Up",
        action: TermAction::ScrollPageUp,
    },
    PaletteItem {
        name: "Scroll Page Down",
        action: TermAction::ScrollPageDown,
    },
    PaletteItem {
        name: "Scroll Line Up",
        action: TermAction::ScrollPageLines(-1),
    },
    PaletteItem {
        name: "Scroll Line Down",
        action: TermAction::ScrollPageLines(1),
    },
    PaletteItem {
        name: "Move Tab Left",
        action: TermAction::MoveTab(-1),
    },
    PaletteItem {
        name: "Move Tab Right",
        action: TermAction::MoveTab(1),
    },
    PaletteItem {
        name: "Focus Pane Left",
        action: TermAction::FocusPaneDir {
            horizontal: true,
            forward: false,
        },
    },
    PaletteItem {
        name: "Focus Pane Right",
        action: TermAction::FocusPaneDir {
            horizontal: true,
            forward: true,
        },
    },
    PaletteItem {
        name: "Focus Pane Up",
        action: TermAction::FocusPaneDir {
            horizontal: false,
            forward: false,
        },
    },
    PaletteItem {
        name: "Focus Pane Down",
        action: TermAction::FocusPaneDir {
            horizontal: false,
            forward: true,
        },
    },
    PaletteItem {
        name: "URL Hints (open link by number)",
        action: TermAction::UrlHints,
    },
    PaletteItem {
        name: "Copy Last Command Output",
        action: TermAction::CopyLastOutput,
    },
    PaletteItem {
        name: "Next Tab",
        action: TermAction::NextTab,
    },
    PaletteItem {
        name: "Previous Tab",
        action: TermAction::PrevTab,
    },
    PaletteItem {
        name: "Last Tab (previously selected)",
        action: TermAction::LastTab,
    },
    PaletteItem {
        name: "Close Window (all tabs)",
        action: TermAction::CloseWindow,
    },
    PaletteItem {
        name: "Close All Tabs",
        action: TermAction::CloseAllTabs,
    },
    PaletteItem {
        name: "Close Other Tabs",
        action: TermAction::CloseOtherTabs,
    },
    PaletteItem {
        name: "Toggle Tab Bar",
        action: TermAction::ToggleTabBar,
    },
    PaletteItem {
        name: "Start Selection (keyboard select)",
        action: TermAction::StartSelection,
    },
    PaletteItem {
        name: "Toggle Fullscreen",
        action: TermAction::Fullscreen,
    },
    PaletteItem {
        name: "Undo Close Tab",
        action: TermAction::Undo,
    },
    PaletteItem {
        name: "Toggle Mark",
        action: TermAction::ToggleMark,
    },
    PaletteItem {
        name: "Jump to Mark: Previous",
        action: TermAction::JumpToMark(-1),
    },
    PaletteItem {
        name: "Jump to Mark: Next",
        action: TermAction::JumpToMark(1),
    },
    PaletteItem {
        name: "Quit",
        action: TermAction::Quit,
    },
];

/// Theme names offered by the settings page — index order is the
/// picker's selection value.
pub const THEME_CHOICES: &[&str] = &[
    "auto",
    "hydroterm-dark",
    "hydroterm-light",
    "solarized-dark",
    "solarized-light",
];

/// `ThemeRef` → settings picker index.
pub fn theme_index(theme: &crate::config::ThemeRef) -> usize {
    match theme {
        crate::config::ThemeRef::Auto => 0,
        crate::config::ThemeRef::Named(name) => {
            THEME_CHOICES.iter().position(|t| t == name).unwrap_or(0)
        }
        // A light/dark pair has no picker row — show `auto`, the
        // nearest semantic (it also follows the desktop scheme).
        crate::config::ThemeRef::Pair { .. } => 0,
    }
}

/// One palette row as rendered: row index (identity in `SignalCollection`),
/// name, right-hand hint, and the action.
#[derive(Clone, PartialEq, Identifiable)]
pub struct PaletteRow {
    #[id]
    pub index: usize,
    pub name: Str,
    pub hint: Str,
    pub action: TermAction,
}

pub(super) fn builtin_palette_row(index: usize, item: &PaletteItem) -> PaletteRow {
    PaletteRow {
        index,
        name: Str::from(item.name),
        hint: Str::from(
            crate::keys::default_action_shortcut(&item.action)
                .map(|shortcut| shortcut.to_string())
                .unwrap_or_default(),
        ),
        action: item.action.clone(),
    }
}

/// Built-in `PALETTE_ITEMS` plus the config's `command-palette-entry`
/// rows (Ghostty: custom rows sort after the built-ins).
pub fn palette_rows(state: &AppState) -> Vec<PaletteRow> {
    let mut rows: Vec<PaletteRow> = PALETTE_ITEMS
        .iter()
        .enumerate()
        .map(|(idx, item)| builtin_palette_row(idx, item))
        .collect();
    for entry in state.config(|c| c.palette_entries.clone()) {
        let lower = entry.action.to_ascii_lowercase();
        if let Some(action) = crate::config::action_from_str(&lower, &entry.action) {
            let index = rows.len();
            rows.push(PaletteRow {
                index,
                name: Str::from(entry.title),
                hint: Str::from(entry.description),
                action,
            });
        }
    }
    rows
}

/// Substring-filter the palette rows (empty query → all), re-indexing
/// filtered positions `0..len` so keyboard selection & `run_palette_at`
/// address `PaletteRow::index` directly.
pub fn palette_matches(state: &AppState, query: &str) -> Vec<PaletteRow> {
    let q = query.trim().to_lowercase();
    palette_rows(state)
        .into_iter()
        .filter(|row| q.is_empty() || row.name.as_str().to_lowercase().contains(&q))
        .enumerate()
        .map(|(i, mut row)| {
            row.index = i;
            row
        })
        .collect()
}

impl AppState {
    /// Open/close the palette (Ctrl+Shift+P). Opening clears the query,
    /// resets row selection to the first match, and hands key focus to
    /// the field (water-rs/waterui#1265).
    pub fn toggle_palette(&self) {
        let next = !self.palette_open.snapshot();
        if next {
            self.palette_query.set_from("");
            self.palette_sel.set(Some(0));
            self.palette_scroll.scroll_to(0);
        }
        self.palette_open.set(next);
        self.palette_field_focus.set(next.then_some(()));
    }

    /// Move the palette's highlighted row by `dir` (+1/-1), keeping the
    /// row visible through the scroll controller. Shared by the field's
    /// `on_key_press` and the surface fallback path.
    pub fn palette_next(&self, dir: i32) {
        let q = self.palette_query.snapshot().to_string();
        let n = palette_matches(self, &q).len();
        if n == 0 {
            return;
        }
        self.palette_sel.with_mut(|s| {
            let cur = s.unwrap_or(0);
            *s = Some(if dir > 0 {
                (cur + 1).min(n - 1)
            } else {
                cur.saturating_sub(1)
            });
        });
        self.palette_scroll
            .scroll_to(self.palette_sel.snapshot().unwrap_or(0));
    }

    /// Run the `i`-th match of the current query (Up/Down selection or
    /// a row tap).
    pub fn run_palette_at(&self, i: usize) {
        let q = self.palette_query.snapshot().to_string();
        let matches = palette_matches(self, &q);
        let Some(item) = matches.as_slice().get(i) else {
            self.palette_open.set(false);
            self.palette_field_focus.set(None);
            return;
        };
        self.run_palette_action(item.action.clone());
    }

    /// Open/close the settings page (Ctrl+Shift+,). Opening snapshots
    /// the live config into the edit bindings.
    pub fn toggle_settings(&self) {
        let next = !self.settings_open.snapshot();
        if next {
            let (font, theme, blink) = self.config(|c| {
                (
                    c.font_size as i32,
                    theme_index(&c.theme),
                    c.cursor_blink.unwrap_or(true),
                )
            });
            self.set_font.set(font);
            self.set_theme.set(theme);
            self.set_blink.set(blink);
        }
        self.settings_open.set(next);
    }

    /// Persist the settings edits back into the config file — the
    /// hot-reload watcher applies them on the next poll, same as a
    /// manual edit.
    pub fn apply_settings(&self) {
        self.settings_open.set(false);
        let path = self.cfg.borrow().path.clone();
        let theme = THEME_CHOICES[self.set_theme.snapshot().min(THEME_CHOICES.len() - 1)];
        let blink = self.set_blink.snapshot();
        crate::config::upsert_config_key(&path, "font-size", &self.set_font.snapshot().to_string());
        crate::config::upsert_config_key(&path, "theme", theme);
        crate::config::upsert_config_key(
            &path,
            "cursor-style-blink",
            if blink { "true" } else { "false" },
        );
    }

    /// Run a palette action: close the overlay, then queue it on the
    /// focused session's surface so every action shares the key-chord
    /// dispatch path. Falls back to the app-level subset when no session
    /// is focused (e.g. the last one exited).
    pub fn run_palette_action(&self, action: TermAction) {
        self.palette_open.set(false);
        self.palette_field_focus.set(None);
        // The session path only works while this AppState owns a live
        // window — `pending_actions` is drained by the surface's event
        // handling, which dies with the window. Once the window is gone
        // (resident drop-down launcher, `initial-window = false`), an
        // action must fall through to the app-level match or it is
        // queued on a dead surface and never runs.
        if self.window_state.snapshot() != WindowState::Closed
            && let Some(session) = self.focused_session()
        {
            session.pending_actions.borrow_mut().push(action);
            session.terminal.proxy.request_frame();
            return;
        }
        match action {
            TermAction::NewTab => {
                self.new_tab();
            }
            TermAction::NewWindow => self.new_window(),
            TermAction::ToggleQuickTerminal => self.toggle_quick(),
            TermAction::LastTab => self.select_last_tab(),
            TermAction::CloseWindow => self.close_window(),
            TermAction::ToggleTabBar => self.toggle_tab_bar(),
            TermAction::NextTab => self.cycle_tab(1),
            TermAction::PrevTab => self.cycle_tab(-1),
            TermAction::Fullscreen => self.toggle_fullscreen(),
            TermAction::ToggleMaximize => self.toggle_maximize(),
            TermAction::ToggleWindowFloatOnTop => self.toggle_window_float_on_top(),
            TermAction::ToggleWindowDecorations => self.toggle_window_decorations(),
            TermAction::ToggleBackgroundOpacity => self.toggle_background_opacity(),
            TermAction::Quit => self.quit(),
            _ => {}
        }
    }
}

/// Command-palette card geometry: a restrained desktop overlay card with crisp
/// corner radius, subtle border, and compact result rows centered near the top
/// of the window over a dimmed scrim.
pub(super) const PALETTE_CARD_WIDTH: f32 = 520.0;
pub(super) const PALETTE_CARD_RADIUS: f32 = 12.0;
/// Field + padding share of the card's fixed chrome height.
pub(super) const PALETTE_CHROME_H: f32 = 72.0;
/// Height budget per visible result row.
pub(super) const PALETTE_ROW_H: f32 = 40.0;
pub(super) const PALETTE_CARD_MAX_H: f32 = 420.0;
/// Distance between the window's top edge and the card's.
pub(super) const PALETTE_TOP_OFFSET: f32 = 48.0;
/// Scrim dim opacity behind floating overlays.
pub(super) const PALETTE_SCRIM_OPACITY: f32 = 0.36;

/// The palette overlay: a content-sized desktop card (field + filtered action
/// list) centered near the top over a window-wide scrim. Up/Down moves
/// the selection (the surface's key path), Enter runs the selected
/// match; a row tap runs it directly.
pub(super) fn palette_view(state: AppState) -> impl View {
    let rows_signal = zip(state.palette_query.clone(), state.config_gen.clone())
        .map({
            let state = state.clone();
            move |(q, _)| palette_matches(&state, q.as_str())
        })
        .computed();
    let card_max_h = rows_signal
        .map(|rows| (PALETTE_CHROME_H + rows.len() as f32 * PALETTE_ROW_H).min(PALETTE_CARD_MAX_H));
    let collection = SignalCollection::new(rows_signal);
    let list = List::for_each(collection, move |item: PaletteRow| {
        let i = item.index;
        button(Label::new(item.name.clone(), {
            let name = item.name.clone();
            let chord = item.hint.clone();
            move || {
                hstack((
                    text(name.clone()).foreground(Foreground),
                    Spacer::flexible(),
                    text(chord.clone()).caption().muted(),
                ))
                .padding_horizontal(10.0)
            }
        }))
        .action(move |app: AppState| app.run_palette_at(i))
    })
    .selection(&state.palette_sel)
    .scroll_controller(&state.palette_scroll);

    let card = vstack((
        field("Type a command…", &state.palette_query)
            .on_submit(|app: AppState| {
                app.run_palette_at(app.palette_sel.snapshot().unwrap_or(0));
                app.refocus_selected();
            })
            .focused(&state.palette_field_focus, ())
            .on_key_press(|press: KeyPress, app: AppState| match press.key() {
                Key::Named(NamedKey::ArrowDown) => {
                    app.palette_next(1);
                    KeyHandling::Handled
                }
                Key::Named(NamedKey::ArrowUp) => {
                    app.palette_next(-1);
                    KeyHandling::Handled
                }
                Key::Named(NamedKey::Escape) => {
                    app.palette_open.set(false);
                    app.palette_field_focus.set(None);
                    app.refocus_selected();
                    KeyHandling::Handled
                }
                _ => KeyHandling::Ignored,
            }),
        list,
    ))
    .spacing(6.0)
    .padding_with(12.0)
    .max_width(PALETTE_CARD_WIDTH)
    .max_height(card_max_h)
    .background(RoundedRectangle::new(PALETTE_CARD_RADIUS).fill(Surface))
    .border(Color::new(Border), 1.0)
    .clip(RoundedRectangle::new(PALETTE_CARD_RADIUS))
    .floating()
    .on_tap(|app: AppState| app.refocus_selected())
    .position_in(UnitPoint::TOP)
    .anchor(UnitPoint::TOP)
    .offset(0.0, PALETTE_TOP_OFFSET);
    absolute((
        Color::new(Scrim)
            .with_opacity(PALETTE_SCRIM_OPACITY)
            .on_tap(|app: AppState| {
                app.palette_open.set(false);
                app.palette_field_focus.set(None);
                app.refocus_selected();
            })
            .a11y_hidden(true),
        card,
    ))
}

/// Centered desktop Settings modal card (replaces a mobile bottom sheet so
/// controls and `Cancel`/`Apply` never clip against the bottom window edge).
pub(super) fn settings_view(state: AppState) -> impl View {
    let theme_items: Vec<PickerItem<usize>> = THEME_CHOICES
        .iter()
        .enumerate()
        .map(|(i, name)| text(*name).tag(i))
        .collect();
    let card = vstack((
        text("Settings").headline().foreground(Foreground),
        Divider,
        stepper(text!("Font size  {v}", v = state.set_font), &state.set_font),
        picker("Theme", theme_items, &state.set_theme),
        toggle("Cursor blink", &state.set_blink),
        Divider,
        hstack((
            Spacer::flexible(),
            button("Cancel").bordered().action(|app: AppState| {
                app.settings_open.set(false);
                app.refocus_selected();
            }),
            button("Apply")
                .bordered_prominent()
                .action(|app: AppState| {
                    app.apply_settings();
                    app.refocus_selected();
                }),
        ))
        .spacing(8.0),
    ))
    .spacing(12.0)
    .leading()
    .padding_with(20.0)
    .max_width(420.0)
    .background(RoundedRectangle::new(PALETTE_CARD_RADIUS).fill(Surface))
    .border(Color::new(Border), 1.0)
    .clip(RoundedRectangle::new(PALETTE_CARD_RADIUS))
    .floating()
    .on_key_press(|press: KeyPress, app: AppState| match press.key() {
        Key::Named(NamedKey::Enter) => {
            app.apply_settings();
            app.refocus_selected();
            KeyHandling::Handled
        }
        Key::Named(NamedKey::Escape) => {
            app.settings_open.set(false);
            app.refocus_selected();
            KeyHandling::Handled
        }
        _ => KeyHandling::Ignored,
    })
    .position_in(UnitPoint::CENTER)
    .anchor(UnitPoint::CENTER);
    absolute((
        Color::new(Scrim)
            .with_opacity(PALETTE_SCRIM_OPACITY)
            .on_tap(|app: AppState| {
                app.settings_open.set(false);
                app.refocus_selected();
            })
            .a11y_hidden(true),
        card,
    ))
}
