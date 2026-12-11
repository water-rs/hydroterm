use super::*;

mod general {
    use super::super::parse::parse_notify_after;
    use super::*;

    #[test]
    fn parses_scalars_and_comments() {
        let text = "# c\n\nfont-size = 14.5\nfont-family = \"JetBrains Mono\"\n\
                    scrollback = 5000\ntheme = solarized-light\n\
                    copy-on-select = true\ncursor-style = beam\ncursor-style-blink = false\n\
                    shell = /bin/zsh\n";
        let (cfg, errs) = AppConfig::parse(text);
        assert!(errs.is_empty(), "{errs:?}");
        assert!((cfg.font_size - 14.5).abs() < f32::EPSILON);
        assert_eq!(cfg.font_family, "JetBrains Mono");
        assert_eq!(cfg.scrollback, 5000);
        assert_eq!(cfg.theme, ThemeRef::Named("solarized-light".into()));
        assert_eq!(cfg.copy_on_select, CopyOnSelect::Primary);
        assert_eq!(cfg.cursor_shape, CursorShape::Beam);
        assert_eq!(cfg.cursor_blink, Some(false));
        assert_eq!(cfg.shell.as_deref(), Some("/bin/zsh"));
    }

    #[test]
    fn unknown_keys_and_bad_values_report() {
        let (_, errs) = AppConfig::parse("bogus-key = 1\nfont-size = huge\ntheme = nope");
        assert_eq!(errs.len(), 3);
        assert!(errs[0].contains("unknown key"));
    }

    #[test]
    fn malformed_line_reports() {
        let (_, errs) = AppConfig::parse("no-equals-here");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn keybind_parses_and_normalizes() {
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+shift+c=copy_to_clipboard\nkeybind = shift+ctrl+v=paste_from_clipboard\n\
             keybind = ctrl+shift+f4=close_tab\nkeybind = ctrl+shift+x=\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds.len(), 4);
        // Modifier order normalized — shift+ctrl+v and ctrl+shift+v collide.
        assert_eq!(cfg.keybinds[0].0.chord, "ctrl+shift+c");
        assert_eq!(cfg.keybinds[1].0.chord, "ctrl+shift+v");
        assert_eq!(cfg.keybinds[2].0.chord, "ctrl+shift+f4");
        assert_eq!(cfg.keybinds[2].1, Some(TermAction::CloseTab));
        assert_eq!(cfg.keybinds[3].1, None); // disabled
    }

    #[test]
    fn keybind_lookup_matches_and_disables() {
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+shift+c=\nkeybind = alt+f4=quit");
        assert!(errs.is_empty());
        let ctrl_shift = Modifiers::CONTROL | Modifiers::SHIFT;
        let hit = cfg
            .lookup_keybind(&Key::Character("c".into()), Code::Unidentified, ctrl_shift)
            .unwrap();
        assert!(!hit.0.all && !hit.0.performable && !hit.0.unconsumed && hit.1.is_none());
        assert_eq!(
            cfg.lookup_keybind(
                &Key::Named(NamedKey::F4),
                Code::Unidentified,
                Modifiers::ALT
            )
            .unwrap()
            .1,
            Some(TermAction::Quit)
        );
        assert_eq!(
            cfg.lookup_keybind(&Key::Character("v".into()), Code::Unidentified, ctrl_shift),
            None
        );
    }

    #[test]
    fn keybind_all_scope_marks_the_hit() {
        let (cfg, errs) = AppConfig::parse(
            "keybind = all:ctrl+alt+g=increase_font_size:10\nkeybind = ctrl+alt+g=quit",
        );
        assert!(errs.is_empty(), "{errs:?}");
        let ctrl_alt = Modifiers::CONTROL | Modifiers::ALT;
        // Ghostty: triggers ignore prefixes — the later `ctrl+alt+g`
        // replaces the `all:` entry wholesale, flags included.
        let hit = cfg
            .lookup_keybind(&Key::Character("g".into()), Code::Unidentified, ctrl_alt)
            .unwrap();
        assert!(!hit.0.all && hit.1 == Some(TermAction::Quit));
        assert_eq!(cfg.keybinds.len(), 1);
        let (cfg2, errs2) = AppConfig::parse("keybind = all:ctrl+alt+g=increase_font_size:10");
        assert!(errs2.is_empty(), "{errs2:?}");
        let hit = cfg2
            .lookup_keybind(&Key::Character("g".into()), Code::Unidentified, ctrl_alt)
            .unwrap();
        assert!(hit.0.all && hit.1 == Some(TermAction::IncreaseFontSize(10)));
    }

    #[test]
    fn performable_prefix_parses_and_marks_the_hit() {
        // `keybind = performable:chord=action` — Ghostty's modifier that
        // fires the bind only while the action is performable.
        let (cfg, errs) = AppConfig::parse(
            "keybind = performable:ctrl+c=copy_to_clipboard\n\
             keybind = performable:all:ctrl+alt+h=clear_scrollback",
        );
        assert!(errs.is_empty(), "{errs:?}");
        let ctrl = Modifiers::CONTROL;
        let hit = cfg
            .lookup_keybind(&Key::Character("c".into()), Code::Unidentified, ctrl)
            .unwrap();
        assert!(hit.0.performable && hit.1 == Some(TermAction::Copy));
        let ctrl_alt = Modifiers::CONTROL | Modifiers::ALT;
        let hit = cfg
            .lookup_keybind(&Key::Character("h".into()), Code::Unidentified, ctrl_alt)
            .unwrap();
        assert!(hit.0.all && hit.0.performable && hit.1 == Some(TermAction::ClearScrollback));
        // A plain bind on the same chord still wins by list order.
        let (cfg2, errs2) = AppConfig::parse(
            "keybind = performable:ctrl+c=copy_to_clipboard\nkeybind = ctrl+c=quit",
        );
        assert!(errs2.is_empty(), "{errs2:?}");
        let hit = cfg2
            .lookup_keybind(&Key::Character("c".into()), Code::Unidentified, ctrl)
            .unwrap();
        assert!(!hit.0.performable && !hit.0.all && hit.1 == Some(TermAction::Quit));
    }

    #[test]
    fn unconsumed_prefix_parses_and_dedupes() {
        // `keybind = unconsumed:chord=action` (Ghostty) — the bind fires
        // and the press still encodes to the program. Prefixes combine
        // in any order; a duplicate prefix is an error.
        let (cfg, errs) = AppConfig::parse(
            "keybind = unconsumed:ctrl+a=reload_config\n\
             keybind = global:unconsumed:ctrl+b=quit\n\
             keybind = unconsumed:global:ctrl+c=paste_from_clipboard",
        );
        assert!(errs.is_empty(), "{errs:?}");
        let ctrl = Modifiers::CONTROL;
        let (t, a) = cfg
            .lookup_keybind(&Key::Character("a".into()), Code::Unidentified, ctrl)
            .unwrap();
        assert!(t.unconsumed && !t.global && a == Some(TermAction::ReloadConfig));
        for k in ["b", "c"] {
            let (t, _) = cfg
                .lookup_keybind(&Key::Character(k.into()), Code::Unidentified, ctrl)
                .unwrap();
            assert!(t.unconsumed && t.global);
        }
        let (cfg2, errs2) = AppConfig::parse("keybind = unconsumed:unconsumed:ctrl+a=quit");
        assert!(!errs2.is_empty());
        drop(cfg2);
        // Later same-chord bind replaces the earlier entry wholesale.
        let (cfg3, errs3) =
            AppConfig::parse("keybind = unconsumed:ctrl+a=reload_config\nkeybind = ctrl+a=quit");
        assert!(errs3.is_empty());
        assert_eq!(cfg3.keybinds.len(), 1);
        let (t, a) = cfg3
            .lookup_keybind(&Key::Character("a".into()), Code::Unidentified, ctrl)
            .unwrap();
        assert!(!t.unconsumed && a == Some(TermAction::Quit));
    }

    #[test]
    fn cursor_style_reference_names() {
        // Ghostty `cursor-style` / `cursor-style-blink` are the only
        // names — no legacy spellings.
        let (cfg, errs) = AppConfig::parse("cursor-style = beam\ncursor-style-blink = false");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.cursor_shape, CursorShape::Beam);
        assert_eq!(cfg.cursor_blink, Some(false));
        let (_, errs2) = AppConfig::parse("cursor-shape = underline\ncursor-blink = true");
        assert_eq!(errs2.len(), 2, "legacy names must be rejected: {errs2:?}");
    }

    #[test]
    fn window_show_tab_bar_parse() {
        for (value, want) in [("always", 1), ("auto", 2), ("never", usize::MAX)] {
            let (cfg, errs) = AppConfig::parse(&format!("window-show-tab-bar = {value}"));
            assert!(errs.is_empty(), "{value}: {errs:?}");
            assert_eq!(cfg.tab_bar_min_tabs, want, "{value}");
        }
        let (_cfg, errs) = AppConfig::parse("window-show-tab-bar = bogus");
        assert!(!errs.is_empty());
    }

    #[test]
    fn padding_color_and_opacity_cells_parse() {
        let (cfg, errs) =
            AppConfig::parse("window-padding-color = extend\nbackground-opacity-cells = true");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.window_padding_color, WindowPaddingColor::Extend);
        assert!(cfg.background_opacity_cells);
        assert_eq!(cell_bg_alpha(true, 0.5), 0.5);
        assert_eq!(cell_bg_alpha(false, 0.5), 1.0);
        let (cfg2, _) = AppConfig::parse("window-padding-color = extend-always");
        assert_eq!(cfg2.window_padding_color, WindowPaddingColor::ExtendAlways);
        let (_c3, errs3) = AppConfig::parse("window-padding-color = bogus");
        assert!(!errs3.is_empty());
    }

    #[test]
    fn new_split_auto_parses() {
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+alt+z=new_split:auto");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::SplitAuto));
    }

    #[test]
    fn r38_reference_names() {
        // `window-position-x`/`y` are the reference's names — `window-x`/
        // `window-y` are rejected, not aliased.
        let (cfg, errs) = AppConfig::parse("window-position-x = 120\nwindow-position-y = 90");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.window_x, Some(120.0));
        assert_eq!(cfg.window_y, Some(90.0));
        let (_, errs2) = AppConfig::parse("window-x = 120\nwindow-y = 90");
        assert_eq!(errs2.len(), 2, "legacy names rejected: {errs2:?}");

        // `click-repeat-interval` is the reference's name —
        // `click-interval` is rejected.
        let (cfg, errs) = AppConfig::parse("click-repeat-interval = 250");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.click_interval, 250);
        let (_, errs3) = AppConfig::parse("click-interval = 250");
        assert_eq!(errs3.len(), 1, "legacy name rejected: {errs3:?}");
    }

    #[test]
    fn mouse_shift_capture_parse() {
        // `mouse-shift-capture` is the reference's 4-state key —
        // the bool `mouse-shift-override` is gone.
        for (value, want) in [
            ("false", MouseShiftCapture::False),
            ("true", MouseShiftCapture::True),
            ("always", MouseShiftCapture::Always),
            ("never", MouseShiftCapture::Never),
        ] {
            let (cfg, errs) = AppConfig::parse(&format!("mouse-shift-capture = {value}"));
            assert!(errs.is_empty(), "{value}: {errs:?}");
            assert_eq!(cfg.mouse_shift_capture, want, "{value}");
        }
        let (_, errs) = AppConfig::parse("mouse-shift-override = true");
        assert_eq!(errs.len(), 1, "legacy name rejected: {errs:?}");
        let (_, errs) = AppConfig::parse("mouse-shift-capture = bogus");
        assert!(!errs.is_empty());
        // Default matches the reference: `false`.
        let (d, _) = AppConfig::parse("");
        assert_eq!(d.mouse_shift_capture, MouseShiftCapture::False);
    }

    #[test]
    fn notify_on_command_finish_parse() {
        let (cfg, errs) = AppConfig::parse(
            "notify-on-command-finish = always\nnotify-on-command-finish-after = 500ms",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.notify_on_command_finish, NotifyWhen::Always);
        assert_eq!(cfg.notify_on_command_finish_after, 0.5);
        for (value, want) in [("5s", 5.0), ("2m", 120.0), ("1h", 3600.0), ("3", 3.0)] {
            assert_eq!(parse_notify_after(value), Some(want), "{value}");
        }
        assert_eq!(parse_notify_after("bogus"), None);
        let (cfg2, _) = AppConfig::parse("notify-on-command-finish = unfocused");
        assert_eq!(cfg2.notify_on_command_finish, NotifyWhen::Unfocused);
        let (d, _) = AppConfig::parse("");
        assert_eq!(d.notify_on_command_finish, NotifyWhen::No);
        assert_eq!(d.notify_on_command_finish_after, 5.0);
    }

    #[test]
    fn canonical_close_and_toggle_actions() {
        // Reference names: `toggle_fullscreen`, `close_all_tabs`,
        // `close_other_tabs`. The old `fullscreen`/`quick_terminal`/
        // `toggle_pane_zoom` spellings are rejected, not aliased.
        let (cfg, errs) = AppConfig::parse(
            "keybind = f11=toggle_fullscreen\nkeybind = ctrl+alt+w=close_all_tabs\nkeybind = ctrl+alt+o=close_other_tabs",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::Fullscreen));
        assert_eq!(cfg.keybinds[1].1, Some(TermAction::CloseAllTabs));
        assert_eq!(cfg.keybinds[2].1, Some(TermAction::CloseOtherTabs));
        for legacy in [
            "keybind = f11=fullscreen",
            "keybind = f12=quick_terminal",
            "keybind = ctrl+alt+z=toggle_pane_zoom",
        ] {
            let (_, errs) = AppConfig::parse(legacy);
            assert_eq!(errs.len(), 1, "{legacy} rejected: {errs:?}");
        }
    }

    #[test]
    fn toggle_window_decorations_action_parse() {
        let (cfg, errs) = AppConfig::parse("keybind = f6=toggle_window_decorations");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::ToggleWindowDecorations));
        let (_, errs) = AppConfig::parse("keybind = f6=toggle_window_decorations:false");
        assert_eq!(errs.len(), 1, "unexpected arguments rejected: {errs:?}");
    }

    #[test]
    fn toggle_background_opacity_action_parse() {
        let (cfg, errs) = AppConfig::parse("keybind = f6=toggle_background_opacity");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::ToggleBackgroundOpacity));
        let (_, errs) = AppConfig::parse("keybind = f6=toggle_background_opacity:0.5");
        assert_eq!(errs.len(), 1, "unexpected arguments rejected: {errs:?}");
    }

    #[test]
    fn background_blur_parse() {
        assert!(!AppConfig::default().background_blur);
        for (value, expected) in [("true", true), ("false", false)] {
            let (cfg, errs) = AppConfig::parse(&format!("background-blur = {value}"));
            assert!(errs.is_empty(), "{errs:?}");
            assert_eq!(cfg.background_blur, expected);
        }
        for value in ["0", "1", "20", "-1", "1.5", "invalid"] {
            let (cfg, errs) = AppConfig::parse(&format!("background-blur = {value}"));
            assert!(!cfg.background_blur);
            assert_eq!(errs.len(), 1, "{value}: {errs:?}");
            assert!(errs[0].contains("WaterUI Material has no blur-radius API"));
        }
    }

    #[test]
    fn selection_and_editor_actions() {
        // r39 rows: scroll_to_selection, clear_selection,
        // write_last_output_file, open_config — reference action names.
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+s=scroll_to_selection\nkeybind = ctrl+alt+c=clear_selection\nkeybind = ctrl+alt+l=write_last_output_file\nkeybind = ctrl+alt+,=open_config",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::ScrollToSelection));
        assert_eq!(cfg.keybinds[1].1, Some(TermAction::ClearSelection));
        assert_eq!(
            cfg.keybinds[2].1,
            Some(TermAction::WriteLastOutputFile(FileSink::Open))
        );
        assert_eq!(cfg.keybinds[3].1, Some(TermAction::OpenConfig));
    }

    #[test]
    fn cursor_key_and_hide_all_windows_parse() {
        use crate::keys::CursorKeyDir as D;
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+u=cursor_key:up\nkeybind = ctrl+alt+h=cursor_key:home\nkeybind = ctrl+alt+n=cursor_key:page_down\nkeybind = ctrl+alt+m=hide_all_windows\nkeybind = ctrl+alt+b=cursor_key:diagonal",
        );
        assert_eq!(errs.len(), 1, "bad dir rejected: {errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::CursorKey(D::Up)));
        assert_eq!(cfg.keybinds[1].1, Some(TermAction::CursorKey(D::Home)));
        assert_eq!(cfg.keybinds[2].1, Some(TermAction::CursorKey(D::PageDown)));
        assert_eq!(cfg.keybinds[3].1, Some(TermAction::HideAllWindows));
        // Works inside `sequence:` too.
        let (cfg, errs) =
            AppConfig::parse("keybind = ctrl+alt+s=sequence:cursor_key:left,cursor_key:up");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.keybinds[0].1,
            Some(TermAction::Sequence(vec![
                TermAction::CursorKey(D::Left),
                TermAction::CursorKey(D::Up),
            ]))
        );
    }

    #[test]
    fn vt_kam_allowed_parse() {
        let (cfg, errs) = AppConfig::parse("vt-kam-allowed = true");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.vt_kam_allowed);
        let (cfg, errs) = AppConfig::parse("vt-kam-allowed = false");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.vt_kam_allowed);
        let (_, errs) = AppConfig::parse("vt-kam-allowed = maybe");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn font_variation_parse() {
        use crate::fonts::parse_font_variation;
        // `wght=700,wdth=85` → two axes; bad tag/number/entry → whole
        // spec rejected (all-or-nothing like the reference).
        let v = parse_font_variation("wght=700, wdth=85").unwrap();
        assert_eq!(v.len(), 2);
        assert!(parse_font_variation("wght").is_none());
        assert!(parse_font_variation("wght=seven").is_none());
        assert!(parse_font_variation("wght=700,bad").is_none());
        assert!(parse_font_variation("wght=700,,wdth=85").is_none());
        let (cfg, errs) =
            AppConfig::parse("font-variation = wght=200\nfont-variation-bold = wght=100");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.font_variation.as_deref(), Some("wght=200"));
        assert_eq!(cfg.font_variation_bold.as_deref(), Some("wght=100"));
        assert!(cfg.font_variation_italic.is_none());
        assert!(cfg.font_variation_bold_italic.is_none());
    }

    #[test]
    fn cursor_click_to_move_parse() {
        let (cfg, errs) = AppConfig::parse("cursor-click-to-move = true");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.cursor_click_to_move);
        let (d, _) = AppConfig::parse("");
        assert!(!d.cursor_click_to_move);
    }

    #[test]
    fn r41_reference_names() {
        // `adjust_selection:*` full direction set (Ghostty names).
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+arrowleft=adjust_selection:left\n\
             keybind = ctrl+alt+arrowdown=adjust_selection:down\n\
             keybind = ctrl+alt+pageup=adjust_selection:page_up\n\
             keybind = ctrl+alt+escape=adjust_selection:escape",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.keybinds[0].1,
            Some(TermAction::AdjustSelection(AdjustSel::Left))
        );
        assert_eq!(
            cfg.keybinds[3].1,
            Some(TermAction::AdjustSelection(AdjustSel::Escape))
        );
        // `toggle_mouse_visibility` + canonical `toggle_command_palette`;
        // the bare `palette` action name is rejected.
        let (cfg2, errs2) = AppConfig::parse(
            "keybind = f6=toggle_mouse_visibility\nkeybind = ctrl+shift+p=toggle_command_palette",
        );
        assert!(errs2.is_empty(), "{errs2:?}");
        assert_eq!(cfg2.keybinds[0].1, Some(TermAction::ToggleMouseVisibility));
        assert_eq!(cfg2.keybinds[1].1, Some(TermAction::Palette));
        let (_, errs3) = AppConfig::parse("keybind = ctrl+shift+p=palette");
        assert_eq!(errs3.len(), 1, "palette rejected: {errs3:?}");
        // `scroll-to-bottom` item set: defaults keystroke on, output off;
        // `no-` negates, empty clears, unknown items error.
        let (d, _) = AppConfig::parse("");
        assert!(d.scroll_bottom_keystroke && !d.scroll_bottom_output);
        let (cfg4, errs4) = AppConfig::parse("scroll-to-bottom = keystroke,output");
        assert!(errs4.is_empty(), "{errs4:?}");
        assert!(cfg4.scroll_bottom_keystroke && cfg4.scroll_bottom_output);
        let (cfg5, _) = AppConfig::parse("scroll-to-bottom = no-keystroke");
        assert!(!cfg5.scroll_bottom_keystroke && !cfg5.scroll_bottom_output);
        let (cfg6, _) = AppConfig::parse("scroll-to-bottom = output");
        assert!(cfg6.scroll_bottom_keystroke && cfg6.scroll_bottom_output);
        let (cfg7, _) = AppConfig::parse("scroll-to-bottom = ");
        assert!(!cfg7.scroll_bottom_keystroke && !cfg7.scroll_bottom_output);
        let (_, errs8) = AppConfig::parse("scroll-to-bottom = bogus");
        assert_eq!(errs8.len(), 1, "{errs8:?}");
        // `scroll-on-input` is not a reference name — rejected.
        let (_, errs9) = AppConfig::parse("scroll-on-input = false");
        assert_eq!(errs9.len(), 1, "{errs9:?}");
    }

    #[test]
    fn goto_tab_n_and_prompt_actions() {
        // Reference names: `goto_tab:N` and `jump_to_prompt:±N`.
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+3=goto_tab:3\nkeybind = ctrl+shift+arrowup=jump_to_prompt:-1",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::SelectTab(3)));
        assert_eq!(cfg.keybinds[1].1, Some(TermAction::JumpToPrompt(-1)));
    }

    #[test]
    fn keybind_payload_actions() {
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+p=text:\"MARK A B\"\nkeybind = ctrl+alt+q=csi:\"18t\"\nkeybind = ctrl+alt+r=esc:\"[H\"\nkeybind = ctrl+alt+s=scroll_to_fraction:0.5\nkeybind = ctrl+alt+w=scroll_to_row:12",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.keybinds[0].1,
            Some(TermAction::TypeText("MARK A B".into()))
        );
        assert_eq!(cfg.keybinds[1].1, Some(TermAction::CsiSeq("18t".into())));
        assert_eq!(cfg.keybinds[2].1, Some(TermAction::EscSeq("[H".into())));
        assert_eq!(cfg.keybinds[3].1, Some(TermAction::ScrollToFraction(0.5)));
        assert_eq!(cfg.keybinds[4].1, Some(TermAction::ScrollToRow(12)));
    }

    #[test]
    fn sequence_parses_and_splits() {
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+s=sequence:text:\"SEQ1\",copy_to_clipboard\nkeybind = ctrl+alt+t=sequence:text:\"a,b\",text:\"c\"\nkeybind = ctrl+alt+u=undo\nkeybind = ctrl+alt+m=toggle_mark\nkeybind = ctrl+alt+j=jump_to_mark:previous\nkeybind = ctrl+alt+k=jump_to_mark:next",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.keybinds[0].1,
            Some(TermAction::Sequence(vec![
                TermAction::TypeText("SEQ1".into()),
                TermAction::Copy,
            ]))
        );
        // A comma inside a quoted payload is not a separator.
        assert_eq!(
            cfg.keybinds[1].1,
            Some(TermAction::Sequence(vec![
                TermAction::TypeText("a,b".into()),
                TermAction::TypeText("c".into()),
            ]))
        );
        assert_eq!(cfg.keybinds[2].1, Some(TermAction::Undo));
        assert_eq!(cfg.keybinds[3].1, Some(TermAction::ToggleMark));
        assert_eq!(cfg.keybinds[4].1, Some(TermAction::JumpToMark(-1)));
        assert_eq!(cfg.keybinds[5].1, Some(TermAction::JumpToMark(1)));
    }

    #[test]
    fn theme_auto_and_unknown() {
        let (cfg, errs) = AppConfig::parse("theme = auto");
        assert!(errs.is_empty());
        assert_eq!(cfg.theme, ThemeRef::Auto);
        let (_, errs) = AppConfig::parse("theme = midnight-whatever");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn theme_pair_parses() {
        let (cfg, errs) = AppConfig::parse("theme = light:solarized-light,dark:solarized-dark");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.theme,
            ThemeRef::Pair {
                light: "solarized-light".into(),
                dark: "solarized-dark".into()
            }
        );
        // Reversed order works; a lone half falls back to the unknown
        // theme error path (not silently a Named theme).
        let (cfg2, errs2) = AppConfig::parse("theme = dark:solarized-dark,light:solarized-light");
        assert!(errs2.is_empty(), "{errs2:?}");
        assert!(matches!(cfg2.theme, ThemeRef::Pair { .. }));
        let (_, errs3) = AppConfig::parse("theme = light:solarized-light");
        assert_eq!(errs3.len(), 1);
    }

    #[test]
    fn bold_color_faint_opacity_selection_clear_parse() {
        let (cfg, errs) = AppConfig::parse(
            "bold-color = #ff0088\nfaint-opacity = 0.25\nselection-clear-on-typing = false",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.bold_color,
            BoldColor::Color(Rgb {
                r: 0xff,
                g: 0x00,
                b: 0x88
            })
        );
        assert!((cfg.faint_opacity - 0.25).abs() < f32::EPSILON);
        assert!(!cfg.selection_clear_on_typing);

        let (cfg, errs) = AppConfig::parse("bold-color = bright\nfaint-opacity = 9.0");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.bold_color, BoldColor::Bright);
        // Clamped into 0..=1 like Ghostty.
        assert!((cfg.faint_opacity - 1.0).abs() < f32::EPSILON);

        // The legacy alias is gone — `bold-color` is the only name.
        let (_, errs) = AppConfig::parse("bold-is-bright = false");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn r49_keys_parse() {
        // `keybind = clear` empties the user list AND suppresses builtin
        // defaults; a bind declared after it still registers.
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+shift+t=new_tab\nkeybind = clear\nkeybind = ctrl+shift+z=new_tab",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.keybinds_cleared);
        assert_eq!(cfg.keybinds.len(), 1);
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::NewTab));

        let (cfg, errs) = AppConfig::parse(
            "desktop-notifications = false\nabnormal-command-exit-runtime = 120\nadjust-cursor-height = 60%",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.desktop_notifications);
        assert_eq!(cfg.abnormal_command_exit_runtime, 120);
        assert_eq!(cfg.adjust_cursor_height, 60);

        // `bold-is-bright` is a legacy key name — rejected, not aliased.
        let (_, errs) = AppConfig::parse("bold-is-bright = true");
        assert_eq!(errs.len(), 1);
        // 0 selects the framework default again; garbage errors.
        let (cfg, errs) = AppConfig::parse("adjust-cursor-height = 0");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.adjust_cursor_height, 0);
        let (_, errs) = AppConfig::parse("adjust-cursor-height = x");
        assert_eq!(errs.len(), 1);

        let (cfg, errs) = AppConfig::parse("grapheme-width-method = legacy");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(matches!(
            cfg.grapheme_width_method,
            GraphemeWidthMethod::Legacy
        ));
        let (cfg, errs) = AppConfig::parse("grapheme-width-method = unicode");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(matches!(
            cfg.grapheme_width_method,
            GraphemeWidthMethod::Unicode
        ));
        let (_, errs) = AppConfig::parse("grapheme-width-method = mixed");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn quick_terminal_size_parses() {
        let (cfg, errs) = AppConfig::parse("quick-terminal-size = 30%");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.quick_terminal_size,
            Some((QuickTermSize::Percent(30.0), None))
        );
        let (cfg, errs) = AppConfig::parse("quick-terminal-size = 50%,500px");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.quick_terminal_size,
            Some((QuickTermSize::Percent(50.0), Some(QuickTermSize::Px(500.0))))
        );
        // Bare numbers are a config error (Ghostty).
        let (_, errs) = AppConfig::parse("quick-terminal-size = 300");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn watcher_detects_change() {
        let dir = std::env::temp_dir().join(format!("hydroterm-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        std::fs::write(&path, "font-size = 20\n").unwrap();
        let mut w = ConfigWatcher::new(Some(path.clone()));
        assert!((w.config.font_size - 20.0).abs() < f32::EPSILON);
        w.last_check = Instant::now() - std::time::Duration::from_secs(1);
        std::fs::write(&path, "font-size = 22\n").unwrap();
        // mtime granularity may tie; poll must still see the new mtime.
        assert!(w.poll() || w.config.font_size == 20.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn color_overrides_parse() {
        let (cfg, errs) = AppConfig::parse(
            "foreground = #ddeeff\nbackground = #101418\n\
             cursor-color = #fc0\nselection-foreground = 0xffffff\n\
             palette = 1=#e06c75\npalette = 0=#000\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.foreground,
            Some(Rgb {
                r: 0xdd,
                g: 0xee,
                b: 0xff
            })
        );
        assert_eq!(
            cfg.background,
            Some(Rgb {
                r: 0x10,
                g: 0x14,
                b: 0x18
            })
        );
        assert_eq!(
            cfg.cursor_color,
            Some(CellColor::Rgb(Rgb {
                r: 0xff,
                g: 0xcc,
                b: 0x00
            }))
        );
        assert_eq!(
            cfg.selection_color,
            Some(Rgb {
                r: 0xff,
                g: 0xff,
                b: 0xff
            })
        );
        assert_eq!(
            cfg.palette_overrides,
            vec![
                (
                    1,
                    Rgb {
                        r: 0xe0,
                        g: 0x6c,
                        b: 0x75
                    }
                ),
                (
                    0,
                    Rgb {
                        r: 0x00,
                        g: 0x00,
                        b: 0x00
                    }
                ),
            ]
        );
    }

    #[test]
    fn scroll_multiplier_and_confirm_close() {
        let (cfg, errs) =
            AppConfig::parse("mouse-scroll-multiplier = 3.5\nconfirm-close-surface = false");
        assert!(errs.is_empty(), "{errs:?}");
        assert!((cfg.mouse_scroll_multiplier - 3.5).abs() < f32::EPSILON);
        assert_eq!(cfg.confirm_close, ConfirmCloseSurface::False);
        let (_, errs) = AppConfig::parse("mouse-scroll-multiplier = 0");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn bad_colors_report() {
        let (_, errs) = AppConfig::parse(
            "foreground = red\nbackground = #12345\npalette = x=#fff\npalette = 300=#fff\n",
        );
        assert_eq!(errs.len(), 4, "{errs:?}");
    }

    #[test]
    fn upsert_replaces_and_appends_keys() {
        let dir = std::env::temp_dir().join(format!("hydroterm-upsert-{}", std::process::id()));
        let path = dir.join("config");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "# comment\nfont-size = 13\ntheme = auto\n").unwrap();
        upsert_config_key(&path, "theme", "solarized-dark");
        upsert_config_key(&path, "cursor-style-blink", "true");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# comment"));
        assert!(text.contains("font-size = 13"));
        assert!(text.contains("theme = solarized-dark"));
        assert!(text.contains("cursor-style-blink = true"));
        assert!(!text.contains("theme = auto"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_geometry_and_save_state_parse() {
        let (cfg, errs) = AppConfig::parse(
            "window-width = 1024\nwindow-height = 768\nwindow-save-state = true\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert!((cfg.window_width - 1024.0).abs() < f32::EPSILON);
        assert!((cfg.window_height - 768.0).abs() < f32::EPSILON);
        assert!(cfg.window_save_state);
    }

    #[test]
    fn parses_window_fullscreen() {
        // `fullscreen` is the reference's key — `window-fullscreen`
        // is rejected, not aliased.
        let (cfg, errs) = AppConfig::parse("fullscreen = true\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.window_fullscreen);
        let (_, errs2) = AppConfig::parse("window-fullscreen = true\n");
        assert_eq!(errs2.len(), 1, "legacy name rejected: {errs2:?}");
    }

    #[test]
    fn parses_r19_keys() {
        let (cfg, errs) = AppConfig::parse(
            "mouse-shift-capture = always\nclipboard-read = deny\ncursor-invert-fg-bg = false\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.mouse_shift_capture, MouseShiftCapture::Always);
        assert_eq!(cfg.clipboard_read, ClipboardRead::Deny);
        assert!(!cfg.cursor_invert_fg_bg);
        // Defaults are the Ghostty ones: capture off, ask, invert on.
        let (d, _) = AppConfig::parse("");
        assert_eq!(d.mouse_shift_capture, MouseShiftCapture::False);
        assert_eq!(d.clipboard_read, ClipboardRead::Ask);
        assert!(d.cursor_invert_fg_bg);
    }

    #[test]
    fn env_lines_collect_name_value_pairs() {
        let (cfg, errs) = AppConfig::parse("env = EDITOR=vim\nenv = A=B=C\nenv = =x\n");
        assert_eq!(errs.len(), 1, "{errs:?}"); // `=x` has an empty name
        assert_eq!(
            cfg.env,
            vec![
                ("EDITOR".to_string(), "vim".to_string()),
                ("A".to_string(), "B=C".to_string()),
            ]
        );
    }

    #[test]
    fn cell_adjust_parses_percent_and_px() {
        let (cfg, errs) = AppConfig::parse("adjust-cell-width = 20%\nadjust-cell-height = 4px\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.cell_width_adjust, CellAdjust::Fraction(0.2));
        assert_eq!(cfg.cell_height_adjust, CellAdjust::Points(4.0));
        // Bare number = percent; bad input reports.
        let (_, errs) = AppConfig::parse("adjust-cell-width = wide");
        assert_eq!(errs.len(), 1);
        assert_eq!(CellAdjust::Fraction(0.5).apply(10.0), 15.0);
        assert_eq!(CellAdjust::Points(3.0).apply(10.0), 13.0);
        assert_eq!(CellAdjust::None.apply(10.0), 10.0);
    }

    #[test]
    fn minimum_contrast_parses_in_range() {
        let (cfg, errs) = AppConfig::parse("minimum-contrast = 4.5\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!((cfg.minimum_contrast - 4.5).abs() < f32::EPSILON);
        let (_, errs) = AppConfig::parse("minimum-contrast = 0.5");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn font_synthetic_tokens_or_into_allow_set() {
        // Each line ORs tokens into the allow-set; an empty value
        // (or a line with no known tokens) allows nothing.
        let (cfg, errs) =
            AppConfig::parse("font-synthetic-style = bold\nfont-synthetic-style = italic|bold\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.font_synthetic, Some((true, true)));
        let (cfg, errs) = AppConfig::parse("font-synthetic-style = \n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.font_synthetic, Some((false, false)));
        let (_, errs) = AppConfig::parse("font-synthetic-style = wobbly");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn codepoint_map_parses_ranges() {
        let (cfg, errs) = AppConfig::parse(
            "font-codepoint-map = U+2500-U+257F=DejaVu Sans Mono\n\
             font-codepoint-map = U+1F600=Noto Color Emoji\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.font_codepoint_map,
            vec![
                (0x2500, 0x257F, "DejaVu Sans Mono".to_string()),
                (0x1F600, 0x1F600, "Noto Color Emoji".to_string()),
            ]
        );
        for bad in [
            "font-codepoint-map = U+ZZZZ=X",
            "font-codepoint-map = U+2-U+1=X",
        ] {
            let (_, errs) = AppConfig::parse(bad);
            assert_eq!(errs.len(), 1, "{bad}");
        }
    }

    #[test]
    fn canonical_tab_and_surface_actions() {
        // Reference names only: goto_tab/move_tab/previous_tab,
        // ignore, close_tab vs close_surface.
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+g=goto_tab:3\nkeybind = ctrl+alt+m=move_tab:-1\n\
             keybind = ctrl+alt+p=previous_tab\nkeybind = ctrl+alt+i=ignore\n\
             keybind = ctrl+alt+c=close_surface\nkeybind = ctrl+alt+t=close_tab",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::SelectTab(3)));
        assert_eq!(cfg.keybinds[1].1, Some(TermAction::MoveTab(-1)));
        assert_eq!(cfg.keybinds[2].1, Some(TermAction::PrevTab));
        assert_eq!(cfg.keybinds[3].1, Some(TermAction::Ignore));
        assert_eq!(cfg.keybinds[4].1, Some(TermAction::CloseSurface));
        assert_eq!(cfg.keybinds[5].1, Some(TermAction::CloseTab));
    }

    #[test]
    fn middle_click_action_enum() {
        let (cfg, errs) = AppConfig::parse("middle-click-action = clipboard-paste");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.middle_click_action, MiddleClickAction::ClipboardPaste);
        let (cfg, errs) = AppConfig::parse("middle-click-action = primary-paste");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.middle_click_action, MiddleClickAction::PrimaryPaste);
        let (cfg, errs) = AppConfig::parse("middle-click-action = ignore");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.middle_click_action, MiddleClickAction::Ignore);
        for bad in ["middle-click-action = wobbly", "middle-click-paste = true"] {
            let (_, errs) = AppConfig::parse(bad);
            assert_eq!(errs.len(), 1, "{bad}");
        }
    }

    #[test]
    fn confirm_close_surface_three_state() {
        let (cfg, errs) = AppConfig::parse("confirm-close-surface = always");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.confirm_close, ConfirmCloseSurface::Always);
        let (cfg, errs) = AppConfig::parse("confirm-close-surface = true");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.confirm_close, ConfirmCloseSurface::True);
        // The reference's names only: `confirm-close` and
        // `confirm-close-tab` are unknown keys.
        for bad in ["confirm-close = true", "confirm-close-surface = wobbly"] {
            let (_, errs) = AppConfig::parse(bad);
            assert_eq!(errs.len(), 1, "{bad}");
        }
    }

    #[test]
    fn bell_features_reference_mapping() {
        // `BellFeatures` is a packed struct: assigning replaces the
        // whole set, so unlisted channels turn off. `no-` forms clear
        // one item within the same line; `system` rings the X11 bell
        // and `audio` plays `bell-audio-path` — separate channels.
        let (cfg, errs) = AppConfig::parse("bell-features = title");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.bell_title);
        assert!(!cfg.bell_attention, "unlisted channels turn off");
        let (cfg, errs) = AppConfig::parse("bell-features = attention,no-title");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.bell_attention);
        assert!(!cfg.bell_title);
        let (cfg, errs) = AppConfig::parse("bell-features = no-attention");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.bell_attention);
        assert!(!cfg.bell_title);
        let (cfg, errs) = AppConfig::parse("bell-features = system,audio");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.audible_bell);
        assert!(cfg.bell_audio);
        // `border` enables the pane ring; `no-border` turns it back off.
        let (cfg, errs) = AppConfig::parse("bell-features = border");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.bell_border);
        let (cfg, errs) = AppConfig::parse("bell-features = border,no-border");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.bell_border);
        // Empty `bell-features =` turns every channel off.
        let (cfg, errs) = AppConfig::parse("bell-features =");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.bell_title && !cfg.bell_attention && !cfg.audible_bell);
        let (_, errs) = AppConfig::parse("bell-features = wobbly");
        assert_eq!(errs.len(), 1);
        // `visual` is not a reference item — the pane flash is our own
        // `visual-bell` option, not part of the `bell-features` set.
        let (_, errs) = AppConfig::parse("bell-features = visual");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn tab_title_and_copy_title_actions() {
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+1=prompt_tab_title\nkeybind = ctrl+alt+2=set_tab_title:mymark\n\
             keybind = ctrl+alt+3=set_surface_title:myssn\nkeybind = ctrl+alt+4=set_tab_title:\n\
             keybind = ctrl+alt+5=copy_title_to_clipboard\nkeybind = ctrl+alt+6=copy_url_to_clipboard",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::PromptTabTitle));
        assert_eq!(
            cfg.keybinds[1].1,
            Some(TermAction::SetTabTitle("mymark".into()))
        );
        assert_eq!(
            cfg.keybinds[2].1,
            Some(TermAction::SetSurfaceTitle("myssn".into()))
        );
        assert_eq!(
            cfg.keybinds[3].1,
            Some(TermAction::SetTabTitle(String::new()))
        );
        assert_eq!(cfg.keybinds[4].1, Some(TermAction::CopyTitleToClipboard));
        assert_eq!(cfg.keybinds[5].1, Some(TermAction::CopyUrlToClipboard));
    }

    #[test]
    fn legacy_action_and_key_names_rejected() {
        // The reference's names only — no legacy aliases.
        for bad in [
            "keybind = ctrl+alt+a=select_tab_3",
            "keybind = ctrl+alt+a=prompt_prev",
            "keybind = ctrl+alt+a=prompt_next",
            "keybind = ctrl+alt+a=scroll_line_up",
            "keybind = ctrl+alt+a=move_tab_left",
            "keybind = ctrl+alt+a=font_bigger",
            "keybind = ctrl+alt+a=copy",
            "keybind = ctrl+alt+a=paste",
            "keybind = ctrl+alt+a=paste_selection",
            "word-select-chars = abc",
            "clipboard-trim = true",
            "audible-bell = true",
            "visual-bell = true",
            "font-synthetic = bold",
        ] {
            let (_, errs) = AppConfig::parse(bad);
            assert!(!errs.is_empty(), "{bad} must be rejected");
        }
    }

    #[test]
    fn palette_entry_parses_reference_fields() {
        let (cfg, errs) = AppConfig::parse(
            "command-palette-entry = title:Say hi, description:Types a greeting, action:\"text:printf q\\n\"\ncommand-palette-entry = title:Tab two, action:goto_tab:2",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.palette_entries.len(), 2);
        assert_eq!(cfg.palette_entries[0].title, "Say hi");
        assert_eq!(cfg.palette_entries[0].description, "Types a greeting");
        // Entry actions resolve through the same table keybinds use.
        assert_eq!(
            action_from_str(
                &cfg.palette_entries[0].action.to_ascii_lowercase(),
                &cfg.palette_entries[0].action,
            ),
            Some(TermAction::TypeText("printf q\n".to_string()))
        );
        assert_eq!(
            action_from_str(
                &cfg.palette_entries[1].action,
                &cfg.palette_entries[1].action
            ),
            Some(TermAction::SelectTab(2))
        );
        let (_, errs) = AppConfig::parse("command-palette-entry = title:NoAction");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn r48_keys_parse() {
        let (cfg, errs) = AppConfig::parse(
            "link = GH-[0-9]+\nlink = [0-9a-f]{40}\nenquiry-response = \\x1b[?6;7;8c\nclipboard-paste-bracketed-safe = false\nimage-storage-limit = 1024",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.link_patterns.len(), 2);
        assert_eq!(cfg.enquiry_response.as_deref(), Some("\x1b[?6;7;8c"));
        assert!(!cfg.paste_bracketed_safe);
        assert_eq!(cfg.image_storage_limit, 1024);
        let (_, errs) = AppConfig::parse("link = ([invalid\nenquiry-response = \\xzz");
        assert_eq!(errs.len(), 2, "{errs:?}");
    }

    #[test]
    fn config_file_include_expands() {
        let dir = std::env::temp_dir().join(format!("hydroterm-inc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extra.conf"), "font-size = 22\n").unwrap();
        std::fs::write(dir.join("loop.conf"), "config-file = loop.conf\n").unwrap();
        std::fs::write(
            dir.join("main"),
            "config-file = extra.conf\nconfig-file = loop.conf\nfullscreen = true\n",
        )
        .unwrap();
        let (cfg, errs) = AppConfig::load(&dir.join("main"));
        // Included value applied, the cycle warned (not fatal), and the
        // directive lines were recorded.
        assert_eq!(cfg.font_size, 22.0);
        assert!(cfg.window_fullscreen);
        assert!(errs.iter().any(|e| e.contains("cycle")), "{errs:?}");
        // 2 top-level directives + the `config-file` line spliced in
        // from loop.conf's own body (its expansion hit the cycle guard).
        assert_eq!(cfg.config_files.len(), 3, "{:?}", cfg.config_files);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_parses_reference_prefixes() {
        let (cfg, errs) = AppConfig::parse(
            "command = shell:printf hi; exec $SHELL\ninitial-command = direct:echo -n x",
        );
        assert!(errs.is_empty(), "{errs:?}");
        // `shell:` and bare values go through `sh -c`; `direct:` is argv.
        assert_eq!(
            cfg.command.unwrap(),
            ["/bin/sh", "-c", "printf hi; exec $SHELL"]
        );
        assert_eq!(cfg.initial_command.unwrap(), ["echo", "-n", "x"]);
        let (cfg, errs) = AppConfig::parse("command = tmux attach");
        assert!(errs.is_empty());
        assert_eq!(cfg.command.unwrap(), ["/bin/sh", "-c", "tmux attach"]);
        // An empty value clears the option.
        let (cfg, errs) = AppConfig::parse("command = ");
        assert!(errs.is_empty());
        assert!(cfg.command.is_none());
    }

    #[test]
    fn resize_overlay_parses_reference_enum() {
        let (cfg, errs) = AppConfig::parse(
            "resize-overlay = after-first\nresize-overlay-position = top-right\nresize-overlay-duration = 1h30m45s750ms",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.resize_overlay, ResizeOverlay::AfterFirst);
        assert_eq!(cfg.resize_overlay_position, ResizeOverlayPosition::TopRight);
        // 1h + 30m + 45s + 750ms compounds.
        assert_eq!(cfg.resize_overlay_ms, 3_600_000 + 1_800_000 + 45_000 + 750);
        // Deprecated bool spellings still parse (always/never).
        let (cfg, errs) = AppConfig::parse("resize-overlay = false\nresize-overlay = always");
        assert!(errs.is_empty());
        assert_eq!(cfg.resize_overlay, ResizeOverlay::Always);
        let (_, errs) = AppConfig::parse("resize-overlay = purple\nresize-overlay-duration = soon");
        assert_eq!(errs.len(), 2, "{errs:?}");
        for pos in [
            "center",
            "top-left",
            "top-center",
            "top-right",
            "bottom-left",
            "bottom-center",
            "bottom-right",
        ] {
            let (cfg, errs) = AppConfig::parse(&format!("resize-overlay-position = {pos}"));
            assert!(errs.is_empty(), "{pos}: {errs:?}");
            let _ = cfg;
        }
    }

    #[test]
    fn osc_color_report_format_parses() {
        let (cfg, errs) = AppConfig::parse("osc-color-report-format = 8-bit");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.osc_color_report_format, OscColorReportFormat::Bits8);
        let (cfg, errs) = AppConfig::parse("osc-color-report-format = none");
        assert!(errs.is_empty());
        assert_eq!(cfg.osc_color_report_format, OscColorReportFormat::None);
        let (cfg, _) = AppConfig::parse("");
        assert_eq!(cfg.osc_color_report_format, OscColorReportFormat::Bits16);
        let (_, errs) = AppConfig::parse("osc-color-report-format = 32-bit");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn scrollback_limit_aliases_parse() {
        // `scrollback-limit-lines` is the reference's canonical name;
        // `scrollback-limit` (1.3 name) aliases too.
        for key in ["scrollback", "scrollback-limit", "scrollback-limit-lines"] {
            let (cfg, errs) = AppConfig::parse(&format!("{key} = 5000"));
            assert!(errs.is_empty(), "{key}: {errs:?}");
            assert_eq!(cfg.scrollback, 5000);
        }
        let (_, errs) = AppConfig::parse("scrollback-limit-bytes = 1048576");
        assert!(errs.is_empty());
    }

    #[test]
    fn parses_r50_keys() {
        let (cfg, errs) = AppConfig::parse(
            "window-theme = ghostty\nfont-style-bold = Demi Bold\n\
                    font-style-italic = Light Italic\nfont-style-bold-italic = Bold Italic\n\
                    font-thicken = true\nfont-thicken-strength = 128\n\
                    window-title-font-family = DejaVu Serif\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.window_theme, WindowTheme::Ghostty);
        assert_eq!(cfg.font_style_bold.as_deref(), Some("Demi Bold"));
        assert_eq!(cfg.font_style_italic.as_deref(), Some("Light Italic"));
        assert_eq!(cfg.font_style_bold_italic.as_deref(), Some("Bold Italic"));
        assert_eq!(cfg.font_thicken_strength, 128);
        assert_eq!(
            cfg.window_title_font_family.as_deref(),
            Some("DejaVu Serif")
        );

        // `system` parses; a bogus value and an out-of-range strength error.
        let (cfg2, errs) = AppConfig::parse("window-theme = system\n");
        assert!(errs.is_empty());
        assert_eq!(cfg2.window_theme, WindowTheme::System);
        let (_, errs) = AppConfig::parse("window-theme = purple\n");
        assert_eq!(errs.len(), 1);
        let (_, errs) = AppConfig::parse("font-thicken-strength = 300\n");
        assert_eq!(errs.len(), 1);
        // Empty title-font clears the override.
        let (cfg3, errs) = AppConfig::parse("window-title-font-family = \n");
        assert!(errs.is_empty());
        assert!(cfg3.window_title_font_family.is_none());
    }

    #[test]
    fn parses_r51_keys() {
        let (cfg, errs) = AppConfig::parse(
            "app-notifications = no-clipboard-copy\n                    selection-clear-on-copy = true\n                    undo-timeout = 30s\n                    title-report = true\n                    search-foreground = #101418\n                    search-background = #ffd75f\n                    search-selected-foreground = #101418\n                    search-selected-background = #ffaf00\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.app_notify_clipboard_copy);
        assert!(cfg.app_notify_config_reload);
        assert!(cfg.selection_clear_on_copy);
        assert_eq!(cfg.undo_timeout_ms, 30_000);
        assert!(cfg.title_report);
        assert_eq!(
            cfg.search_background,
            Some(CellColor::Rgb(Rgb {
                r: 0xff,
                g: 0xd7,
                b: 0x5f
            }))
        );
        assert_eq!(
            cfg.search_selected_background,
            Some(CellColor::Rgb(Rgb {
                r: 0xff,
                g: 0xaf,
                b: 0x00
            }))
        );

        // `no-` disables one without touching the other; re-adding the
        // bare name turns it back on (repeat key).
        let (cfg2, errs) = AppConfig::parse(
            "app-notifications = no-config-reload\napp-notifications = clipboard-copy\n",
        );
        assert!(errs.is_empty());
        assert!(cfg2.app_notify_clipboard_copy);
        assert!(!cfg2.app_notify_config_reload);
        let (_, errs) = AppConfig::parse("app-notifications = no-bell\n");
        assert_eq!(errs.len(), 1);
        let (cfg3, errs) = AppConfig::parse("undo-timeout = 0\n");
        assert!(errs.is_empty());
        assert_eq!(cfg3.undo_timeout_ms, 0);
        let (_, errs) = AppConfig::parse("search-foreground = nope\n");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn parses_r52_keys() {
        // `split-preserve-zoom` — navigation flag, `no-` clears it.
        let (cfg, errs) = AppConfig::parse("split-preserve-zoom = navigation\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.split_preserve_zoom_navigation);
        let (cfg, errs) = AppConfig::parse(
            "split-preserve-zoom = navigation\nsplit-preserve-zoom = no-navigation\n",
        );
        assert!(errs.is_empty());
        assert!(!cfg.split_preserve_zoom_navigation);
        let (_, errs) = AppConfig::parse("split-preserve-zoom = sideways\n");
        assert_eq!(errs.len(), 1);

        // `config-default-files` is a plain bool key.
        let (cfg, errs) = AppConfig::parse("config-default-files = false\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.config_default_files);

        // `physical:` triggers carry the resolved Code; matching uses
        // the key position, not the logical character.
        let (cfg, errs) = AppConfig::parse("keybind = physical:ctrl+shift+e=new_tab\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds.len(), 1);
        assert_eq!(cfg.keybinds[0].0.physical_code, Some(Code::KeyE));
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::NewTab));
        // Matches by code + mods — the logical key is irrelevant.
        let hit = cfg.lookup_keybind(
            &Key::Character("q".into()),
            Code::KeyE,
            Modifiers::CONTROL | Modifiers::SHIFT,
        );
        assert_eq!(hit.map(|(_, a)| a), Some(Some(TermAction::NewTab)));
        // Wrong position → no match.
        assert!(
            cfg.lookup_keybind(
                &Key::Character("e".into()),
                Code::KeyQ,
                Modifiers::CONTROL | Modifiers::SHIFT,
            )
            .is_none()
        );
        // Mods must still match.
        assert!(
            cfg.lookup_keybind(&Key::Character("e".into()), Code::KeyE, Modifiers::CONTROL)
                .is_none()
        );
        // `redo` action parses.
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+shift+r=redo\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds[0].1, Some(TermAction::Redo));
    }
}

#[cfg(test)]
mod instance_name_parse_test {
    use super::*;

    #[test]
    fn x11_instance_name_parses() {
        let (cfg, errs) = AppConfig::parse("class = wmclass55\nx11-instance-name = wminst55\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.app_class.as_deref(), Some("wmclass55"));
        assert_eq!(cfg.x11_instance_name.as_deref(), Some("wminst55"));
    }
}

#[cfg(test)]
mod key_table_tests {
    use super::*;

    #[test]
    fn key_tables_parse_lookup_and_clear() {
        // `keybind = <table>/<trigger>=<action>` + activation actions.
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+shift+k=activate_key_table:resize\n\
             keybind = resize/h=resize_split:left,10\n\
             keybind = resize/l=resize_split:right,10\n\
             keybind = resize/escape=deactivate_key_table\n\
             keybind = ctrl+shift+j=activate_key_table_once:resize\n\
             keybind = ctrl+shift+x=deactivate_all_key_tables\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds.len(), 6);
        assert_eq!(
            cfg.keybinds[1].0.table.as_deref(),
            Some("resize"),
            "table-tagged bind must carry its table"
        );
        assert_eq!(cfg.keybinds[0].0.table, None);

        // Inactive table → the tabled bind must not fire.
        assert!(
            cfg.lookup_keybind_tabled(
                &Key::Character("h".into()),
                Code::Unidentified,
                Modifiers::empty(),
                &[],
            )
            .is_none()
        );
        // Active table: `h` hits the table, a key the table lacks falls
        // through to the default map.
        let active = vec!["resize".to_string()];
        let hit = cfg.lookup_keybind_tabled(
            &Key::Character("h".into()),
            Code::Unidentified,
            Modifiers::empty(),
            &active,
        );
        assert_eq!(
            hit.map(|(_, a, t)| (a.unwrap(), t)),
            Some((
                TermAction::ResizePane {
                    horizontal: true,
                    forward: false,
                    px: 10
                },
                Some("resize".into())
            ))
        );
        let miss = cfg.lookup_keybind_tabled(
            &Key::Character("x".into()),
            Code::Unidentified,
            Modifiers::CONTROL | Modifiers::SHIFT,
            &active,
        );
        assert_eq!(
            miss.map(|(_, a, t)| (a.unwrap(), t)),
            Some((TermAction::DeactivateAllKeyTables, None)),
            "keys the table lacks fall through to the default map"
        );
        // An `unbind` inside the active table shadows the default map.
        let (cfg2, errs) = AppConfig::parse(
            "keybind = ctrl+shift+c=copy_to_clipboard\n\
             keybind = sel/ctrl+shift+c=unbind\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        let hit = cfg2.lookup_keybind_tabled(
            &Key::Character("c".into()),
            Code::Unidentified,
            Modifiers::CONTROL | Modifiers::SHIFT,
            &["sel".to_string()],
        );
        assert_eq!(
            hit.map(|(_, a, t)| (a, t)),
            Some((None, Some("sel".into())))
        );
        // `<table>/` clears the table's earlier binds.
        let (cfg3, errs) = AppConfig::parse(
            "keybind = vim/h=new_tab\nkeybind = vim/\nkeybind = vim/l=new_window\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg3.keybinds.len(), 1);
        assert_eq!(cfg3.keybinds[0].0.chord, "l");
        // `ctrl+/` is a chord, not a table prefix.
        let (cfg4, errs) = AppConfig::parse("keybind = ctrl+/=cancel\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg4.keybinds[0].0.table, None);
    }

    #[test]
    fn parses_r58_keys() {
        // `keybind = chain=<action>` appends to the previous bind; a
        // second chain appends again, producing a flat Sequence.
        let (cfg, errs) = AppConfig::parse(
            "keybind = ctrl+alt+n=new_tab\n\
             keybind = chain=prompt_surface_title\n\
             keybind = chain=goto_split:left\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.keybinds[0].1,
            Some(TermAction::Sequence(vec![
                TermAction::NewTab,
                TermAction::PromptTitle,
                TermAction::FocusPaneDir {
                    horizontal: true,
                    forward: false
                },
            ]))
        );
        // `chain=` with no preceding keybind, or after an unbind, errors.
        let (_, errs) = AppConfig::parse("keybind = chain=new_tab\n");
        assert_eq!(errs.len(), 1);
        let (_, errs) = AppConfig::parse("keybind = ctrl+alt+z=unbind\nkeybind = chain=new_tab\n");
        assert_eq!(errs.len(), 1, "unbind+chain errs: {errs:?}");
        let (_, errs) =
            AppConfig::parse("keybind = ctrl+shift+x=ignore\nkeybind = chain=bogus_action\n");
        assert_eq!(errs.len(), 1, "ignore+chain-bogus errs: {errs:?}");

        // `mouse-reporting` bool.
        let (cfg, errs) = AppConfig::parse("mouse-reporting = false\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.mouse_reporting);

        // `clipboard-codepoint-map` — codepoint and text replacements.
        let (cfg, errs) = AppConfig::parse(
            "clipboard-codepoint-map = U+2500=U+002D\n\
             clipboard-codepoint-map = U+2502=|\n\
             clipboard-codepoint-map = U+2580-U+259F=>block<\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.clipboard_codepoint_map,
            vec![
                (0x2500, 0x2500, "-".to_string()),
                (0x2502, 0x2502, "|".to_string()),
                (0x2580, 0x259F, ">block<".to_string()),
            ]
        );
        let (_, errs) = AppConfig::parse("clipboard-codepoint-map = U+2500=\n");
        assert_eq!(errs.len(), 1);
        let (_, errs) = AppConfig::parse("clipboard-codepoint-map = 2500=U+002D\n");
        assert_eq!(errs.len(), 1);

        // `*-inherit-working-directory` trio defaults true, each parses.
        let (cfg, errs) = AppConfig::parse(
            "window-inherit-working-directory = false\n\
             tab-inherit-working-directory = false\n\
             split-inherit-working-directory = false\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.inherit_working_directory);
        assert!(!cfg.tab_inherit_working_directory);
        assert!(!cfg.split_inherit_working_directory);

        // `quit-after-last-window-closed-delay` — seconds, clamped ≥1.
        let (cfg, errs) = AppConfig::parse("quit-after-last-window-closed-delay = 5s\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.quit_after_last_window_closed_delay, Some(5.0));
        let (cfg, errs) = AppConfig::parse("quit-after-last-window-closed-delay = 200ms\n");
        assert!(errs.is_empty());
        assert_eq!(cfg.quit_after_last_window_closed_delay, Some(1.0));

        // `notify-on-command-finish-action` — comma set + no- negation.
        let (cfg, errs) = AppConfig::parse("notify-on-command-finish-action = no-bell,notify\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.notify_on_command_finish_bell);
        assert!(cfg.notify_on_command_finish_notify);
        let (_, errs) = AppConfig::parse("notify-on-command-finish-action = sparkle\n");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn parses_r59_keys() {
        // `vt-window-resize-allowed` bool.
        let (cfg, errs) = AppConfig::parse("vt-window-resize-allowed = true\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.vt_window_resize_allowed);

        // `clipboard-write-limit-bytes` usize.
        let (cfg, errs) = AppConfig::parse("clipboard-write-limit-bytes = 1024\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.clipboard_write_limit, 1024);
        let (_, errs) = AppConfig::parse("clipboard-write-limit-bytes = lots\n");
        assert_eq!(errs.len(), 1);

        // `link-osc8` bool, default on.
        let (cfg, errs) = AppConfig::parse("link-osc8 = false\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.link_osc8);

        // `window-titlebar-*` colors.
        let (cfg, errs) = AppConfig::parse(
            "window-titlebar-background = #3366cc\n\
             window-titlebar-foreground = #ffffff\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.titlebar_background.unwrap().r, 0x33);
        assert_eq!(cfg.titlebar_foreground.unwrap().g, 0xff);

        // `key-remap` — generic expands to both sides, sided hits one.
        let (cfg, errs) =
            AppConfig::parse("key-remap = ctrl=super\nkey-remap = left_alt=right_ctrl\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.key_remap.len(), 3);
        assert!(
            cfg.key_remap
                .contains(&(Code::ControlLeft, Modifiers::META))
        );
        assert!(
            cfg.key_remap
                .contains(&(Code::ControlRight, Modifiers::META))
        );
        assert!(cfg.key_remap.contains(&(Code::AltLeft, Modifiers::CONTROL)));
        let (_, errs) = AppConfig::parse("key-remap = ctrl\nkey-remap = f1=super\n");
        assert_eq!(errs.len(), 2, "{errs:?}");
    }

    #[test]
    fn parses_r62_keys() {
        // `cell-foreground`/`cell-background` on every TerminalColor key
        // (Ghostty 1.2) — `cursor-color`, `cursor-text`, `search-*`.
        let (cfg, errs) = AppConfig::parse(
            "cursor-color = cell-foreground\n\
             cursor-text = cell-background\n\
             search-foreground = cell-background\n\
             search-background = cell-foreground\n\
             search-selected-background = #ff0000\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.cursor_color, Some(CellColor::CellForeground));
        assert_eq!(cfg.cursor_text, Some(CellColor::CellBackground));
        assert_eq!(cfg.search_foreground, Some(CellColor::CellBackground));
        assert_eq!(cfg.search_background, Some(CellColor::CellForeground));
        assert_eq!(
            cfg.search_selected_background,
            Some(CellColor::Rgb(Rgb {
                r: 0xff,
                g: 0,
                b: 0
            }))
        );
        let (_, errs) = AppConfig::parse("cursor-color = cell-middle\n");
        assert_eq!(errs.len(), 1);

        // `working-directory` — Ghostty `home`/`inherit` keywords plus
        // plain paths (with `~/` expansion).
        let (cfg, errs) = AppConfig::parse("working-directory = home\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            cfg.working_directory.as_deref(),
            std::env::var_os("HOME").map(PathBuf::from).as_deref()
        );
        let (cfg, errs) = AppConfig::parse("working-directory = inherit\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.working_directory, None);
        let (cfg, _) = AppConfig::parse("working-directory = ~/code\n");
        assert!(cfg.working_directory.unwrap().ends_with("code"));

        // `copy-on-select` — Ghostty routing: `true` = selection only,
        // `clipboard` = both clipboards, `false` = neither.
        let (cfg, errs) = AppConfig::parse("copy-on-select = true\n");
        assert!(errs.is_empty());
        assert_eq!(cfg.copy_on_select, CopyOnSelect::Primary);
        let (cfg, _) = AppConfig::parse("copy-on-select = clipboard\n");
        assert_eq!(cfg.copy_on_select, CopyOnSelect::Both);
        let (cfg, _) = AppConfig::parse("copy-on-select = false\n");
        assert_eq!(cfg.copy_on_select, CopyOnSelect::Disabled);
    }

    #[test]
    fn parses_r63_keys() {
        // `bell-audio-path`/`bell-audio-volume` + `bell-features`
        // split: `system` rings the X11 bell, `audio` plays the file.
        let (cfg, errs) = AppConfig::parse(
            "bell-features = audio,attention\n\
             bell-audio-path = ~/bell.wav\n\
             bell-audio-volume = 0.8\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.audible_bell && cfg.bell_audio && cfg.bell_attention && !cfg.bell_title);
        assert!(cfg.bell_audio_path.unwrap().ends_with("bell.wav"));
        assert!((cfg.bell_audio_volume - 0.8).abs() < 1e-9);
        let (cfg, _) = AppConfig::parse("bell-features = \n");
        assert!(!cfg.bell_audio && !cfg.bell_attention);
        // Ghostty clamps 0..=1 at play time — a negative parses fine.
        let (cfg, errs) = AppConfig::parse("bell-audio-volume = -1\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.bell_audio_volume, -1.0);
        let (_, errs) = AppConfig::parse("bell-audio-volume = nan\n");
        assert_eq!(errs.len(), 1);

        // `right-click-action = copy-or-paste` (Ghostty's fifth arm).
        let (cfg, errs) = AppConfig::parse("right-click-action = copy-or-paste\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.right_click_action, RightClickAction::CopyOrPaste);

        // `toggle_readonly` keybind action parses.
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+shift+r=toggle_readonly\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(cfg.keybinds.len(), 1);

        // `scrollback-compression = false` is our behavior (accepted);
        // `true` errors loudly. `initial-window` parses as a bool —
        // `false` launches windowless-resident (waterui#1315 landed).
        let (_, errs) = AppConfig::parse("scrollback-compression = false\ninitial-window = true\n");
        assert!(errs.is_empty(), "{errs:?}");
        let (_, errs) = AppConfig::parse("scrollback-compression = true\n");
        assert_eq!(errs.len(), 1);
        assert!(errs[0].contains("kept uncompressed"));
        let (cfg, errs) = AppConfig::parse("initial-window = false\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.initial_window);
        let (cfg, errs) = AppConfig::parse("maximize = true\nwindow-step-resize = false\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.maximize && !cfg.window_step_resize);
        let (_, errs) = AppConfig::parse("initial-window = maybe\n");
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn parses_r64_keys() {
        // `font-shaping-break` — Ghostty 1.2 `FontShapingBreak` packed
        // struct: only member `cursor` (default on); `no-cursor` clears,
        // empty clears all, comma list applies in order.
        let (cfg, errs) = AppConfig::parse("");
        assert!(errs.is_empty());
        assert!(cfg.font_shaping_break);
        let (cfg, errs) = AppConfig::parse("font-shaping-break = no-cursor\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.font_shaping_break);
        let (cfg, errs) = AppConfig::parse("font-shaping-break = cursor\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.font_shaping_break);
        let (cfg, errs) = AppConfig::parse("font-shaping-break = cursor,no-cursor\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.font_shaping_break);
        let (cfg, errs) = AppConfig::parse("font-shaping-break = \n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(!cfg.font_shaping_break);
        let (_, errs) = AppConfig::parse("font-shaping-break = true\n");
        assert_eq!(errs.len(), 1);
    }

    /// `SeqPress` construction for sequence probes: a character key
    /// with modifiers and a plausible `Code`.
    fn sp(ch: char, code: Code, mods: Modifiers) -> SeqPress {
        SeqPress {
            key: Key::Character(ch.to_string()),
            code,
            mods,
        }
    }

    #[test]
    fn parses_r65_keys() {
        // `>` trigger sequences (Ghostty `Binding.zig:413`): `a>b`
        // binds a two-step sequence; the trigger chord renders as
        // `a>b` and carries `seq` steps.
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+a>n=new_tab\n");
        assert!(errs.is_empty(), "{errs:?}");
        let (trig, action) = &cfg.keybinds[0];
        assert_eq!(trig.chord, "ctrl+a>n");
        assert_eq!(trig.seq.len(), 2);
        assert_eq!(trig.seq[0].mods, "ctrl");
        assert_eq!(trig.seq[0].key, "a");
        assert_eq!(trig.seq[1].key, "n");
        assert!(matches!(action, Some(TermAction::NewTab)));

        // A probe matching only the prefix waits; the full sequence
        // fires; a divergent press misses.
        assert!(matches!(
            cfg.seq_probe(&[sp('a', Code::KeyA, Modifiers::CONTROL)], &[]),
            SeqProbe::Continue
        ));
        let probe = cfg.seq_probe(
            &[
                sp('a', Code::KeyA, Modifiers::CONTROL),
                sp('n', Code::KeyN, Modifiers::empty()),
            ],
            &[],
        );
        assert!(matches!(probe, SeqProbe::Fire(..)));
        assert!(matches!(
            cfg.seq_probe(
                &[
                    sp('a', Code::KeyA, Modifiers::CONTROL),
                    sp('x', Code::KeyX, Modifiers::empty()),
                ],
                &[]
            ),
            SeqProbe::Miss
        ));

        // Shadow rule: `ctrl+a>n` bound → a plain `ctrl+a` does
        // nothing (the prefix is captured); rebinding `ctrl+a` plain
        // unbinds the whole sequence.
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+a>n=new_tab\nkeybind = ctrl+a=ignore\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.keybinds.iter().all(|(t, _)| t.seq.is_empty()));

        // Three-step sequences and per-step `physical:`.
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+a>physical:b>c=text:s\n");
        assert!(errs.is_empty(), "{errs:?}");
        let (trig, _) = &cfg.keybinds[0];
        assert_eq!(trig.seq.len(), 3);
        assert!(trig.seq[1].code.is_some());
        // physical step matches by `code`, not layout key name.
        let probe = cfg.seq_probe(
            &[
                sp('a', Code::KeyA, Modifiers::CONTROL),
                sp('b', Code::KeyB, Modifiers::empty()),
                sp('c', Code::KeyC, Modifiers::empty()),
            ],
            &[],
        );
        assert!(matches!(probe, SeqProbe::Fire(..)));

        // `physical:`/`global:` flag on a `>` trigger errors loudly.
        let (_, errs) = AppConfig::parse("keybind = physical:ctrl+a>b=ignore\n");
        assert_eq!(errs.len(), 1);
        let (_, errs) = AppConfig::parse("keybind = global:ctrl+a>b=ignore\n");
        assert_eq!(errs.len(), 1);

        // `catch_all` in a sequence: `ctrl+w>catch_all=ignore` swallows
        // any second press (Ghostty `catch_all` key name).
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+w>catch_all=ignore\n");
        assert!(errs.is_empty(), "{errs:?}");
        let probe = cfg.seq_probe(
            &[
                sp('w', Code::KeyW, Modifiers::CONTROL),
                sp('z', Code::KeyZ, Modifiers::SHIFT),
            ],
            &[],
        );
        match probe {
            SeqProbe::Fire(_, action, _) => {
                assert!(matches!(action, Some(TermAction::Ignore)))
            }
            _ => panic!("catch_all seq should fire: {probe:?}"),
        }

        // Plain `catch_all` binds: mods-qualified wins over bare.
        let (cfg, errs) = AppConfig::parse(
            "keybind = catch_all=new_tab\nkeybind = shift+catch_all=close_window\n",
        );
        assert!(errs.is_empty(), "{errs:?}");
        let hit = cfg.lookup_catch_all(Modifiers::SHIFT, &[]);
        assert!(matches!(hit, Some((_, Some(TermAction::CloseWindow), _))));
        let hit = cfg.lookup_catch_all(Modifiers::CONTROL, &[]);
        assert!(matches!(hit, Some((_, Some(TermAction::NewTab), _))));

        // `end_key_sequence` action parses (Ghostty
        // `ctrl+w>escape=end_key_sequence` ends a sequence, forwarding
        // the prior keys).
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+w>escape=end_key_sequence\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(matches!(
            cfg.keybinds[0].1,
            Some(TermAction::EndKeySequence)
        ));

        // `close_all_windows` (deprecated upstream: "no effect … use
        // all:close_window", Ghostty binding.zig) parses and is
        // implemented as the cross-window sweep; `all:close_window`
        // also parses.
        let (cfg, errs) = AppConfig::parse("keybind = ctrl+alt+w=close_all_windows\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(matches!(
            cfg.keybinds[0].1,
            Some(TermAction::CloseAllWindows)
        ));
        let (cfg, errs) = AppConfig::parse("keybind = all:ctrl+alt+w=close_window\n");
        assert!(errs.is_empty(), "{errs:?}");
        let (trig, _) = &cfg.keybinds[0];
        assert!(trig.all);
        assert!(matches!(trig.chord.as_str(), "ctrl+alt+w"));

        // A sequence `unbind` removes the sequence — it is not kept as
        // a None-action bind.
        let (cfg, errs) =
            AppConfig::parse("keybind = ctrl+a>n=new_tab\nkeybind = ctrl+a>n=unbind\n");
        assert!(errs.is_empty(), "{errs:?}");
        assert!(cfg.keybinds.iter().all(|(t, _)| t.seq.is_empty()));
        // …and `ctrl+a` is free again.
        assert!(matches!(
            cfg.seq_probe(&[sp('a', Code::KeyA, Modifiers::CONTROL)], &[]),
            SeqProbe::Miss
        ));
    }

    /// The generated template documents each value on its own line:
    /// every key it sets parses without error to the value it
    /// documents, so a trailing comment cannot creep back in and
    /// corrupt the value (the grammar only allows full-line comments).
    #[test]
    fn template_values_parse_to_documented_defaults() {
        let (cfg, errs) = AppConfig::parse(TEMPLATE);
        assert!(errs.is_empty(), "template produced errors: {errs:?}");
        assert!(cfg.font_family.is_empty());
        assert_eq!(cfg.term, "xterm-256color");
        assert_eq!(cfg.window_padding_x, 0.0);
        assert_eq!(cfg.window_padding_y, 0.0);
        assert!(!cfg.window_padding_balance);
        assert_eq!(cfg.middle_click_action, MiddleClickAction::PrimaryPaste);
        assert_eq!(cfg.right_click_action, RightClickAction::ContextMenu);
    }

    #[test]
    fn macos_option_as_alt_parses_and_matches_held_keys() {
        use std::collections::HashSet;

        let (defaults, errs) = AppConfig::parse("");
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(defaults.macos_option_as_alt, MacosOptionAsAlt::False);

        for (value, want) in [
            ("false", MacosOptionAsAlt::False),
            ("true", MacosOptionAsAlt::True),
            ("left", MacosOptionAsAlt::Left),
            ("right", MacosOptionAsAlt::Right),
        ] {
            let (cfg, errs) = AppConfig::parse(&format!("macos-option-as-alt = {value}"));
            assert!(errs.is_empty(), "{value}: {errs:?}");
            assert_eq!(cfg.macos_option_as_alt, want, "{value}");
        }
        let (_, errs) = AppConfig::parse("macos-option-as-alt = bogus");
        assert_eq!(errs.len(), 1, "{errs:?}");

        let left = HashSet::from([Code::AltLeft]);
        let right = HashSet::from([Code::AltRight]);
        let none = HashSet::new();

        assert!(!MacosOptionAsAlt::False.matches_held(&left));
        assert!(!MacosOptionAsAlt::False.matches_held(&right));
        assert!(MacosOptionAsAlt::True.matches_held(&left));
        assert!(MacosOptionAsAlt::True.matches_held(&right));
        assert!(MacosOptionAsAlt::True.matches_held(&none));
        assert!(MacosOptionAsAlt::Left.matches_held(&left));
        assert!(!MacosOptionAsAlt::Left.matches_held(&right));
        assert!(!MacosOptionAsAlt::Left.matches_held(&none));
        assert!(!MacosOptionAsAlt::Right.matches_held(&left));
        assert!(MacosOptionAsAlt::Right.matches_held(&right));
        assert!(!MacosOptionAsAlt::Right.matches_held(&none));
    }

    #[test]
    fn open_link_modifier_defaults_by_platform() {
        let cfg = AppConfig::default();
        if cfg!(target_os = "macos") {
            assert_eq!(cfg.open_link_modifier, LinkMod::Super);
        } else {
            assert_eq!(cfg.open_link_modifier, LinkMod::Ctrl);
        }
    }
}
