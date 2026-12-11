use super::{
    AppState, Instance, PALETTE_ITEMS, PaneTab, SplitDir, SplitNode, WindowState, WindowStyle,
    auto_split_dir, binding, builtin_palette_row, decorated_window_style, quit_delay_expired,
    shortcut_key,
};
use crate::keys::{TermAction, action_chord, default_action_shortcut, tab_chord};
use keyboard_types::{Code, Modifiers};
use waterui::Str;
use waterui::background::Material;
use waterui::component::{ShortcutKey, ShortcutNamedKey};
use waterui::window::WindowBackground;

#[test]
fn canonical_keys_map_to_shortcut_keys() {
    assert_eq!(shortcut_key("t"), Some(ShortcutKey::from('t')));
    assert_eq!(shortcut_key(","), Some(ShortcutKey::from(',')));
    assert_eq!(shortcut_key("space"), Some(ShortcutKey::from(' ')));
    assert_eq!(
        shortcut_key("pageup"),
        Some(ShortcutKey::from(ShortcutNamedKey::PageUp))
    );
    assert_eq!(
        shortcut_key("f12"),
        Some(ShortcutKey::from(ShortcutNamedKey::F12))
    );
    assert_eq!(shortcut_key("catch_all"), None);
}

#[test]
fn builtin_palette_hints_round_trip_shared_bindings() {
    for (idx, item) in PALETTE_ITEMS.iter().enumerate() {
        let row = builtin_palette_row(idx, item);
        let shortcut = default_action_shortcut(&item.action);
        assert_eq!(
            row.hint.to_string(),
            shortcut
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            "{} hint diverged from its default shortcut",
            item.name
        );
        if let Some(shortcut) = shortcut {
            let raw_mods = shortcut.modifiers();
            let mut mods = Modifiers::empty();
            if raw_mods.control() {
                mods |= Modifiers::CONTROL;
            }
            if raw_mods.option() {
                mods |= Modifiers::ALT;
            }
            if raw_mods.shift() {
                mods |= Modifiers::SHIFT;
            }
            if raw_mods.command() {
                mods |= Modifiers::META;
            }
            let key = shortcut.key().to_key();
            let actual =
                action_chord(&key, mods).or_else(|| tab_chord(&key, Code::Unidentified, mods));
            assert_eq!(
                actual,
                Some(item.action.clone()),
                "{} shortcut did not round-trip",
                item.name
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_palette_rows_display_canonical_shortcuts() {
    let new_tab = PALETTE_ITEMS
        .iter()
        .find(|item| item.action == TermAction::NewTab)
        .expect("New Tab palette row exists");
    assert_eq!(
        builtin_palette_row(0, new_tab).hint.to_string(),
        "Ctrl+Shift+T"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_palette_rows_display_canonical_shortcuts() {
    let new_tab = PALETTE_ITEMS
        .iter()
        .find(|item| item.action == TermAction::NewTab)
        .expect("New Tab palette row exists");
    assert_eq!(builtin_palette_row(0, new_tab).hint.to_string(), "⌘T");
}

use waterui::{Binding, Signal};

#[test]
fn window_decorations_toggle_is_window_local() {
    let instance = Instance::new();
    let app = AppState::new_inner(None, None, false, instance.clone(), None);
    let other = AppState::new_inner(None, None, false, instance, None);
    let configured = app.config(|c| c.window_decoration);
    let other_style = other.window_style.snapshot();
    let decorated = decorated_window_style();
    for (initial, toggled) in [
        (decorated, WindowStyle::Borderless),
        (WindowStyle::Borderless, decorated),
    ] {
        app.window_style.set(initial);
        app.run_palette_action(crate::keys::TermAction::ToggleWindowDecorations);
        assert_eq!(app.window_style.snapshot(), toggled);
        assert_eq!(other.window_style.snapshot(), other_style);
        app.toggle_window_decorations();
        assert_eq!(app.window_style.snapshot(), initial);
        assert_eq!(app.config(|c| c.window_decoration), configured);
    }
}

#[test]
fn background_opacity_toggle_is_window_local_and_uses_configured_alpha() {
    let instance = Instance::new();
    let app = AppState::new_inner(None, None, false, instance.clone(), None);
    let other = AppState::new_inner(None, None, false, instance, None);
    for blur in [false, true] {
        for opacity in [0.0, 0.4, 1.0] {
            app.cfg.borrow_mut().config.background_blur = blur;
            app.cfg.borrow_mut().config.background_opacity = opacity;
            app.background_opaque.set(false);
            app.update_window_background(&app.cfg.borrow().config);
            let is_blurred = || {
                matches!(
                    app.window_background.snapshot(),
                    WindowBackground::Material(Material::UltraThin)
                )
            };
            assert_eq!(is_blurred(), blur && opacity < 1.0);
            let other_opacity = other.background_opacity.snapshot();
            app.toggle_background_opacity();
            assert_eq!(app.background_opacity.snapshot(), 1.0);
            assert!(matches!(
                app.window_background.snapshot(),
                WindowBackground::Color(_)
            ));
            assert_eq!(other.background_opacity.snapshot(), other_opacity);
            app.toggle_background_opacity();
            assert_eq!(app.background_opacity.snapshot(), opacity);
            assert_eq!(is_blurred(), blur && opacity < 1.0);
            assert_eq!(app.config(|c| c.background_opacity), opacity);
            assert_eq!(app.config(|c| c.background_blur), blur);
        }
    }
}

#[test]
fn background_blur_requires_translucency_and_reloads() {
    let app = AppState::new_inner(None, None, false, Instance::new(), None);
    let mut config = crate::config::AppConfig::default();
    for (blur, opacity, material) in [
        (true, 0.4, true),
        (false, 0.4, false),
        (true, 1.0, false),
        (true, 0.0, true),
    ] {
        config.background_blur = blur;
        config.background_opacity = opacity;
        app.apply_config(&config);
        assert_eq!(
            matches!(
                app.window_background.snapshot(),
                WindowBackground::Material(Material::UltraThin)
            ),
            material
        );
    }
}

/// `quit-after-last-window-closed-delay`: the armed flag's lifecycle —
/// first arm wins, a new surface cancels by taking the slot and
/// setting the flag, and the timer's expiry check honours the flag.
#[test]
fn quit_delay_cancel_blocks_exit() {
    let instance = Instance::new();
    let cancel = instance.arm_quit_delay().expect("first arm wins");
    assert!(
        instance.arm_quit_delay().is_none(),
        "a second arm while one is running is a no-op"
    );
    assert!(
        quit_delay_expired(cancel.as_ref()),
        "an armed, uncancelled delay quits at expiry"
    );
    instance.cancel_quit_delay();
    assert!(
        !quit_delay_expired(cancel.as_ref()),
        "a surface spawned inside the delay must cancel the exit"
    );
    assert!(
        instance.quit_cancel.borrow().is_none(),
        "cancelling consumes the armed slot"
    );
}

/// The shared window-close: every path that empties a window ends at
/// `close_tab`'s tail, which writes `window_state = Closed` — the
/// runner reaps `Closed` windows under both last-window policies, so
/// the last tab going away must always reap its window (the zombie
/// under `StayResident`). The phantom one-leaf tab exercises the tail
/// without spawning a PTY (`kill_session` no-ops on unknown ids).
#[test]
fn last_tab_close_closes_window() {
    let instance = Instance::new();
    let app = AppState::new_inner(None, None, false, instance, None);
    assert_eq!(app.window_state.snapshot(), WindowState::Normal);
    app.session_tab.lock().unwrap().insert(1, 1);
    app.tabs.clone().push(PaneTab {
        id: 1,
        title: binding(Str::from("")),
        tree: binding(SplitNode::Leaf(1)),
        focused: binding(1_u64),
        zoomed: Binding::default(),
        activity: binding(false),
        title_override: Binding::default(),
        badge: binding(false),
    });
    app.tab_count.set(1);
    app.selected.set(1);
    app.close_tab(1);
    assert!(app.tabs.is_empty());
    assert_eq!(
        app.window_state.snapshot(),
        WindowState::Closed,
        "emptying the window must close it — under StayResident too"
    );
}

/// The window registry holds no strong reference: dropping a
/// window's last `AppState` clone kills its entry, which the next
/// sweep prunes — `hide_all_windows`/`close_all_windows` then reach
/// only the live windows.
#[test]
fn window_registry_prunes_dropped_windows() {
    let instance = Instance::new();
    let live = AppState::new_inner(None, None, false, instance.clone(), None);
    let dead = AppState::new_inner(None, None, false, instance.clone(), None);
    // Keep only the dead window's state binding — the window's last
    // `AppState` clone still drops.
    let dead_state = dead.window_state.clone();
    assert_eq!(instance.live_entries(), 2);
    drop(dead);
    assert_eq!(
        instance.live_entries(),
        1,
        "the dropped window's entry must die with its last AppState clone"
    );
    live.hide_all_windows();
    assert!(matches!(
        live.window_state.snapshot(),
        WindowState::Minimized
    ));
    assert!(
        matches!(dead_state.snapshot(), WindowState::Normal),
        "hide_all_windows reached a dropped window"
    );
    live.close_all_windows();
    assert_eq!(
        instance.entries_len(),
        1,
        "a dead registry entry must be pruned on the next sweep"
    );
}

#[test]
fn auto_split_picks_by_aspect() {
    // Ghostty `new_split:auto` — a wider-than-tall pane splits to the
    // right (Row), a taller-than-wide pane splits down (Column).
    assert_eq!(auto_split_dir(200.0, 100.0), SplitDir::Row);
    assert_eq!(auto_split_dir(100.0, 200.0), SplitDir::Column);
    assert_eq!(auto_split_dir(100.0, 100.0), SplitDir::Row);
}

/// [0 | 1] split side-by-side, then 1 split down → [0 | {1 / 2}].
fn nested() -> SplitNode {
    let mut t = SplitNode::Leaf(0);
    assert!(t.split(SplitDir::Row, 0, 1, 800.0, false));
    assert!(t.split(SplitDir::Column, 1, 2, 400.0, false));
    t
}

#[test]
fn focus_navigates_directionally() {
    let t = nested();
    // Right from leaf 0 crosses the row split into leaf 1's edge.
    assert_eq!(t.neighbor(0, true, true), Some(1));
    // Left from leaf 1 returns to 0; left from 2 wraps to the edge
    // leaf facing it on the same side.
    assert_eq!(t.neighbor(1, true, false), Some(0));
    assert_eq!(t.neighbor(2, true, false), Some(0));
    // Down from 1 crosses the nested column split to 2, and back.
    assert_eq!(t.neighbor(1, false, true), Some(2));
    assert_eq!(t.neighbor(2, false, false), Some(1));
    // Edges: past the right/bottom of the layout there is no neighbor.
    assert_eq!(t.neighbor(2, true, true), None);
    assert_eq!(t.neighbor(2, false, true), None);
}

#[test]
fn search_status_formats_active_index_and_empty_states() {
    use crate::surface::format_search_status;
    assert_eq!(format_search_status("", 0, 0), "");
    assert_eq!(format_search_status("needle", 0, 0), "No matches");
    assert_eq!(format_search_status("needle", 0, 1), "1/1");
    assert_eq!(format_search_status("needle", 2, 7), "3/7");
}

#[test]
fn decorated_window_style_matches_platform_chrome_contract() {
    #[cfg(target_os = "macos")]
    assert_eq!(decorated_window_style(), WindowStyle::FullSizeContentView);
    #[cfg(not(target_os = "macos"))]
    assert_eq!(decorated_window_style(), WindowStyle::Titled);
}

/// A split seeds both children at half the parent's measured slot
/// minus the divider, so the row's frames sum to the slot;
/// `remove` reseeds the surviving subtree's own sizes.
#[test]
fn split_seeds_and_remove_reseeds_sizes() {
    let mut t = SplitNode::Leaf(0);
    assert!(t.split(SplitDir::Row, 0, 1, 800.0, false));
    let SplitNode::Split {
        children, sizes, ..
    } = &t
    else {
        panic!("not a split");
    };
    assert_eq!(sizes.snapshot().as_slice(), &[396.5, 396.5]);
    assert_eq!(children.len(), 2);
    // Nested split inside child 1 reseeds its own slot to halves
    // minus the divider.
    assert!(t.split(SplitDir::Column, 1, 2, 400.0, false));
    let rest = t.remove(0).expect("tree survives removing leaf 0");
    let SplitNode::Split {
        sizes, children, ..
    } = &rest
    else {
        panic!("expected the nested column split to remain");
    };
    assert_eq!(children.len(), 2);
    assert_eq!(sizes.snapshot().as_slice(), &[196.5, 196.5]);
}
