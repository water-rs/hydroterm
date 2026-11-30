use super::*;
use waterui::hotkey::NamedKey::F12;

/// One live `keybind = global:chord=action` registration via
/// [`waterui::hotkey::GlobalShortcut`]; dropping the entry unregisters it.
pub(super) type GlobalGrab = (
    String,
    Option<keyboard_types::Code>,
    TermAction,
    GlobalShortcut,
);

/// Convert a normalized `ctrl+alt+shift+super+key` chord (and optional
/// `physical:` W3C code) into a [`Hotkey`] for [`GlobalShortcut::register`].
pub(super) fn trigger_to_hotkey(trigger: &crate::config::KeybindTrigger) -> Option<Hotkey> {
    let mut mods = HotkeyModifiers::empty();
    let mut key_part = "";
    for part in trigger.chord.split('+') {
        match part {
            "ctrl" => mods |= HotkeyModifiers::CONTROL,
            "alt" => mods |= HotkeyModifiers::ALT,
            "shift" => mods |= HotkeyModifiers::SHIFT,
            "super" => mods |= HotkeyModifiers::SUPER,
            k => key_part = k,
        }
    }
    if let Some(code) = trigger.physical_code {
        return Some(Hotkey::new(HotkeyKey::Physical(code), mods));
    }
    let mut sc = Shortcut::new(shortcut_key(key_part)?);
    if mods.contains(HotkeyModifiers::CONTROL) {
        sc = sc.control();
    }
    if mods.contains(HotkeyModifiers::ALT) {
        sc = sc.option();
    }
    if mods.contains(HotkeyModifiers::SHIFT) {
        sc = sc.shift();
    }
    if mods.contains(HotkeyModifiers::SUPER) {
        sc = sc.command();
    }
    Some(Hotkey::from(sc))
}

impl AppState {
    /// Register one `global:chord` via [`GlobalShortcut::register`].
    pub(super) fn grab_global(&self, trigger: &crate::config::KeybindTrigger, action: &TermAction) {
        let Some(hotkey) = trigger_to_hotkey(trigger) else {
            log::warn!(chord = %trigger.chord, "global: unmapped key name");
            return;
        };
        let chord = trigger.chord.clone();
        let code = trigger.physical_code;
        let action_for_cb = action.clone();
        let action_for_slot = action.clone();
        let app = self.clone();
        let grabs = self.global_grabs.clone();
        let task = spawn_local(async move {
            let app_cb = app.clone();
            match GlobalShortcut::register(hotkey, move |_| {
                app_cb.run_palette_action(action_for_cb.clone());
            })
            .await
            {
                Ok(handle) => {
                    grabs
                        .borrow_mut()
                        .push((chord, code, action_for_slot, handle));
                }
                Err(err) => {
                    log::warn!(%chord, %err, "global: shortcut registration failed");
                }
            }
        });
        self.hotkey_tasks.borrow_mut().push(Box::new(task));
    }

    /// Sync `keybind = global:*` shortcuts with `config.keybinds`: dropping a
    /// removed [`GlobalShortcut`] unregisters it from the OS, and newly added
    /// bindings are registered asynchronously on the UI executor.
    pub(super) fn regrab_globals(&self, config: &AppConfig) {
        {
            let mut grabs = self.global_grabs.borrow_mut();
            grabs.retain(|(chord, code, action, _handle)| {
                config.keybinds.iter().any(|(t, a)| {
                    t.global
                        && t.table.is_none()
                        && t.chord == *chord
                        && t.physical_code == *code
                        && a.as_ref() == Some(action)
                })
            });
        }
        let existing: Vec<(String, Option<keyboard_types::Code>, TermAction)> = self
            .global_grabs
            .borrow()
            .iter()
            .map(|(c, cd, a, _)| (c.clone(), *cd, a.clone()))
            .collect();
        for (t, a) in &config.keybinds {
            if !t.global || t.table.is_some() {
                continue;
            }
            let Some(action) = a.as_ref() else {
                continue;
            };
            if existing
                .iter()
                .any(|(c, cd, act)| c == &t.chord && *cd == t.physical_code && act == action)
            {
                continue;
            }
            self.grab_global(t, action);
        }
    }

    /// Start the system-wide F12 `GlobalShortcut` listener and configured
    /// `keybind = global:*` shortcuts (idempotent, main instance only).
    pub fn start_quick_listener(&self) {
        if self.is_quick.get() || self.quick_listener_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let app = self.clone();
        let slot = self.quick_shortcut.clone();
        let unavail = self.quick_unavailable.clone();
        let task = spawn_local(async move {
            let f12 = Hotkey::new(F12, HotkeyModifiers::empty());
            let app_cb = app.clone();
            match GlobalShortcut::register(f12, move |_| {
                app_cb.toggle_quick();
            })
            .await
            {
                Ok(handle) => {
                    *slot.borrow_mut() = Some(handle);
                }
                Err(err) => {
                    log::warn!(%err, "quick-terminal F12 global shortcut unavailable");
                    *unavail.borrow_mut() = true;
                }
            }
        });
        self.hotkey_tasks.borrow_mut().push(Box::new(task));
        self.start_global_hotkeys();
    }

    pub(super) fn start_global_hotkeys(&self) {
        let config = self.config(|c| c.clone());
        self.regrab_globals(&config);
    }
}

/// A canonical keybind key (`config::canonical_key_name`) as a menu
/// shortcut key. `catch_all` matches any unbound press, so it names no key.
pub(super) fn shortcut_key(key: &str) -> Option<ShortcutKey> {
    let w3c = match key {
        "catch_all" => return None,
        "arrowup" => "ArrowUp".to_string(),
        "arrowdown" => "ArrowDown".to_string(),
        "arrowleft" => "ArrowLeft".to_string(),
        "arrowright" => "ArrowRight".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "insert" => "Insert".to_string(),
        "delete" => "Delete".to_string(),
        "backspace" => "Backspace".to_string(),
        "tab" => "Tab".to_string(),
        "enter" => "Enter".to_string(),
        "escape" => "Escape".to_string(),
        "space" => " ".to_string(),
        function if function.len() > 1 && function.starts_with('f') => {
            function.to_ascii_uppercase()
        }
        character => character.to_string(),
    };
    Some(
        w3c.parse().unwrap_or_else(|err| {
            panic!("canonical keybind key {key:?} has no shortcut form: {err}")
        }),
    )
}

/// First configured keybind for `action` as `Shortcut` menu metadata:
/// the normalized `ctrl+alt+shift+super+key` string maps ctrl→control,
/// alt→option, shift→shift, super→command; the last part is the key.
pub(super) fn menu_shortcut(state: &AppState, action: &TermAction) -> Option<Shortcut> {
    let binds = state.config(|c| c.keybinds.clone());
    let chord = &binds
        .iter()
        .find(|(_, a)| a.as_ref() == Some(action))?
        .0
        .chord;
    let (mods, key) = chord
        .rsplit_once('+')
        .map_or(("", chord.as_str()), |(m, k)| (m, k));
    let mut sc = Shortcut::new(shortcut_key(key)?);
    let mods = format!("{mods}+");
    if mods.contains("ctrl+") {
        sc = sc.control();
    }
    if mods.contains("alt+") {
        sc = sc.option();
    }
    if mods.contains("shift+") {
        sc = sc.shift();
    }
    if mods.contains("super+") {
        sc = sc.command();
    }
    Some(sc)
}
