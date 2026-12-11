use super::*;

impl AppConfig {
    /// Parse config text → (config, errors). Unknown keys and bad values
    /// are collected as human-readable errors, never fatal.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut cfg = Self::default();
        let mut errors = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                errors.push(format!("line {}: expected `key = value`: {line:?}", n + 1));
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            // A fully-quoted scalar unwraps (`shell = "/bin/zsh"`) —
            // quotes *inside* the value are content, not wrapping:
            // `keybind = c=text:"a b"` keeps its payload quotes.
            let value = value.trim();
            let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
                &value[1..value.len() - 1]
            } else {
                value
            };
            match key.as_str() {
                "font-size" => match value.parse::<f32>() {
                    Ok(v) if (4.0..=96.0).contains(&v) => cfg.font_size = v,
                    _ => errors.push(format!("line {}: bad font-size {value:?}", n + 1)),
                },
                "font-family" => {
                    // Repeatable (Ghostty): each additional `font-family`
                    // line appends to the primary family's ordered
                    // fallback chain. `font_family` carries the chain
                    // comma-joined — `TermFonts::load` splits on ','.
                    if cfg.font_family_set {
                        cfg.font_family.push(',');
                        cfg.font_family.push_str(value);
                    } else {
                        cfg.font_family = value.to_string();
                        cfg.font_family_set = true;
                    }
                }
                "font-family-bold" => cfg.font_family_bold = Some(value.to_string()),
                "font-family-italic" => cfg.font_family_italic = Some(value.to_string()),
                "font-family-bold-italic" => {
                    cfg.font_family_bold_italic = Some(value.to_string());
                }
                "font-thicken" => cfg.font_thicken = bool_value(value, n, &mut errors),
                "font-thicken-strength" => match value.parse::<u8>() {
                    Ok(s) => cfg.font_thicken_strength = s,
                    Err(_) => errors.push(format!(
                        "line {}: bad font-thicken-strength {value:?} (want 0-255)",
                        n + 1
                    )),
                },
                "font-style" => cfg.font_style = Some(value.to_string()),
                "font-style-bold" => cfg.font_style_bold = Some(value.to_string()),
                "font-style-italic" => cfg.font_style_italic = Some(value.to_string()),
                "font-style-bold-italic" => {
                    cfg.font_style_bold_italic = Some(value.to_string());
                }
                "font-variation" => cfg.font_variation = Some(value.to_string()),
                "font-variation-bold" => cfg.font_variation_bold = Some(value.to_string()),
                "font-variation-italic" => {
                    cfg.font_variation_italic = Some(value.to_string());
                }
                "font-variation-bold-italic" => {
                    cfg.font_variation_bold_italic = Some(value.to_string());
                }
                "font-synthetic-style" => {
                    // Ghostty's form is `no-bold`,`no-italic`,`no-bold-italic`
                    // disables and `true`/`false` covers both; bare
                    // `bold`/`italic` are the allow-list form; an empty
                    // value allows nothing.
                    if value.trim().is_empty() {
                        cfg.font_synthetic = Some((false, false));
                    }
                    for tok in value.split(&[',', '|'][..]).map(|t| t.trim().to_ascii_lowercase()) {
                        match tok.as_str() {
                            "true" => {
                                cfg.font_synthetic = Some((true, true));
                            }
                            "false" => {
                                cfg.font_synthetic = Some((false, false));
                            }
                            "bold" => {
                                cfg.font_synthetic.get_or_insert((false, false)).0 = true;
                            }
                            "italic" => {
                                cfg.font_synthetic.get_or_insert((false, false)).1 = true;
                            }
                            "no-bold" => {
                                cfg.font_synthetic.get_or_insert((true, true)).0 = false;
                            }
                            "no-italic" => {
                                cfg.font_synthetic.get_or_insert((true, true)).1 = false;
                            }
                            "no-bold-italic" => {
                                cfg.font_synthetic = Some((false, false));
                            }
                            "" => {}
                            _ => errors.push(format!(
                                "line {}: bad font-synthetic-style token {tok:?}",
                                n + 1
                            )),
                        }
                    }
                }
                "font-codepoint-map" => {
                    match parse_codepoint_map(value) {
                        Some((lo, hi, fam)) => cfg.font_codepoint_map.push((lo, hi, fam)),
                        None => errors.push(format!(
                            "line {}: bad font-codepoint-map {value:?} (want U+AAAA[-U+BBBB]=Family)",
                            n + 1
                        )),
                    }
                }
                "middle-click-action" => {
                    cfg.middle_click_action = match value {
                        "primary-paste" => MiddleClickAction::PrimaryPaste,
                        "clipboard-paste" => MiddleClickAction::ClipboardPaste,
                        "ignore" => MiddleClickAction::Ignore,
                        _ => {
                            errors.push(format!(
                                "line {}: bad middle-click-action {value:?} (want primary-paste|clipboard-paste|ignore)",
                                n + 1
                            ));
                            cfg.middle_click_action
                        }
                    };
                }
                "right-click-action" => {
                    cfg.right_click_action = match value {
                        "context-menu" => RightClickAction::ContextMenu,
                        "copy" => RightClickAction::Copy,
                        "copy-or-paste" => RightClickAction::CopyOrPaste,
                        "paste" => RightClickAction::Paste,
                        "ignore" => RightClickAction::Ignore,
                        _ => {
                            errors.push(format!(
                                "line {}: bad right-click-action {value:?}",
                                n + 1
                            ));
                            cfg.right_click_action
                        }
                    };
                }
                // `scrollback-limit-lines` is the reference's canonical
                // name (1.4 renamed `scrollback-limit` to `-bytes` and
                // split units); our line cap shares the slot.
                "scrollback" | "scrollback-limit-lines" | "scrollback-limit" => {
                    match value.parse::<usize>() {
                        Ok(v) => cfg.scrollback = v.min(1_000_000),
                        Err(_) => errors.push(format!(
                            "line {}: bad scrollback {value:?}",
                            n + 1
                        )),
                    }
                }
                "scrollback-limit-bytes" => {
                    // Byte cap is alacritty's — we carry a line cap only;
                    // parse so the key isn't an unknown-key error.
                    if value.parse::<usize>().is_err() {
                        errors.push(format!(
                            "line {}: bad scrollback-limit-bytes {value:?}",
                            n + 1
                        ));
                    }
                }
                "scrollback-compression" => {
                    // Ghostty compresses scrollback pages' resident
                    // memory (virtual retained). Our grid history is
                    // uncompressed and stays so — `false` is exactly our
                    // behavior and is accepted; `true` fails loudly
                    // rather than pretending to compress.
                    match value.trim() {
                        "false" => {}
                        "true" => errors.push(format!(
                            "line {}: scrollback-compression = true is not supported: scrollback is kept uncompressed (see PARITY)",
                            n + 1
                        )),
                        _ => errors.push(format!(
                            "line {}: bad scrollback-compression {value:?}",
                            n + 1
                        )),
                    }
                }
                "initial-window" => {
                    // Ghostty `initial-window = false` launches the
                    // process resident without a window. Supported
                    // since waterui's `LastWindowPolicy` +
                    // `WindowState::Closed` mount (water-rs/waterui#1315
                    // landed): the declared window mounts unmapped, the
                    // runner reaps it, and `StayResident` keeps the
                    // process alive — the mount pump still captures the
                    // runner `env` and arms the hotkey, so windows open
                    // on demand.
                    cfg.initial_window = bool_value(value, n, &mut errors);
                }
                "maximize" => {
                    cfg.maximize = bool_value(value, n, &mut errors);
                }
                "window-step-resize" => {
                    cfg.window_step_resize = bool_value(value, n, &mut errors);
                }
                "background-opacity" => match value.parse::<f32>() {
                    Ok(v) if (0.0..=1.0).contains(&v) => cfg.background_opacity = v,
                    _ => errors.push(format!("line {}: bad background-opacity {value:?}", n + 1)),
                },
                "background-blur" => match value {
                    "true" => cfg.background_blur = true,
                    "false" => cfg.background_blur = false,
                    _ => errors.push(format!(
                        "line {}: bad background-blur {value:?}: expected true or false; WaterUI Material has no blur-radius API (integer radii unsupported)",
                        n + 1
                    )),
                },
                "clipboard-paste-protection" => match value {
                    "true" | "1" => cfg.paste_protection = true,
                    "false" | "0" => cfg.paste_protection = false,
                    _ => errors.push(format!("line {}: bad clipboard-paste-protection {value:?}", n + 1)),
                },
                "window-padding-x" => match value.parse::<f32>() {
                    Ok(v) if (0.0..=200.0).contains(&v) => cfg.window_padding_x = v,
                    _ => errors.push(format!("line {}: bad window-padding-x {value:?}", n + 1)),
                },
                "window-padding-y" => match value.parse::<f32>() {
                    Ok(v) if (0.0..=200.0).contains(&v) => cfg.window_padding_y = v,
                    _ => errors.push(format!("line {}: bad window-padding-y {value:?}", n + 1)),
                },
                "window-padding-balance" => {
                    cfg.window_padding_balance = bool_value(value, n, &mut errors);
                }
                "term" => cfg.term = value.to_string(),
                "foreground" => match parse_rgb(value) {
                    Some(c) => cfg.foreground = Some(c),
                    None => errors.push(format!("line {}: bad foreground {value:?}", n + 1)),
                },
                "background" => match parse_rgb(value) {
                    Some(c) => cfg.background = Some(c),
                    None => errors.push(format!("line {}: bad background {value:?}", n + 1)),
                },
                "cursor-color" => match parse_cell_color(value) {
                    Some(c) => cfg.cursor_color = Some(c),
                    None => errors.push(format!("line {}: bad cursor-color {value:?}", n + 1)),
                },
                "selection-foreground" => {
                    match parse_rgb(value) {
                        Some(c) => cfg.selection_color = Some(c),
                        None => {
                            errors.push(format!("line {}: bad selection-foreground {value:?}", n + 1))
                        }
                    }
                }
                "selection-background" => {
                    match parse_rgb(value) {
                        Some(c) => cfg.selection_background = Some(c),
                        None => errors
                            .push(format!("line {}: bad selection-background {value:?}", n + 1)),
                    }
                }
                "split-divider-color" => {
                    match parse_rgb(value) {
                        Some(c) => cfg.split_divider_color = Some(c),
                        None => errors
                            .push(format!("line {}: bad split-divider-color {value:?}", n + 1)),
                    }
                }
                "unfocused-split-fill" => {
                    match parse_rgb(value) {
                        Some(c) => cfg.unfocused_split_fill = Some(c),
                        None => errors
                            .push(format!("line {}: bad unfocused-split-fill {value:?}", n + 1)),
                    }
                }
                "title" => {
                    if value.is_empty() {
                        cfg.title = None;
                    } else {
                        cfg.title = Some(value.to_string());
                    }
                }
                "palette" => match value.split_once('=').and_then(|(i, c)| {
                    i.trim().parse::<u8>().ok().zip(parse_rgb(c.trim()))
                }) {
                    Some(pair) => cfg.palette_overrides.push(pair),
                    None => errors.push(format!(
                        "line {}: bad palette {value:?} (want N=#rrggbb)",
                        n + 1
                    )),
                },
                "command-palette-entry" => match parse_palette_entry(value) {
                    Ok(entry) => cfg.palette_entries.push(entry),
                    Err(e) => errors.push(format!("line {}: {e}", n + 1)),
                },
                "mouse-scroll-multiplier" => {
                    match value.parse::<f32>() {
                        Ok(v) if (0.1..=100.0).contains(&v) => {
                            cfg.mouse_scroll_multiplier = v;
                        }
                        _ => errors.push(format!(
                            "line {}: bad mouse-scroll-multiplier {value:?}",
                            n + 1
                        )),
                    }
                }
                "confirm-close-surface" => {
                    cfg.confirm_close = match value {
                        "true" | "on" => ConfirmCloseSurface::True,
                        "false" | "off" => ConfirmCloseSurface::False,
                        "always" => ConfirmCloseSurface::Always,
                        _ => {
                            errors.push(format!(
                                "line {}: bad confirm-close-surface {value:?} (want true|false|always)",
                                n + 1
                            ));
                            cfg.confirm_close
                        }
                    };
                }
                "clipboard-write" => match value {
                    "allow" | "true" | "1" => cfg.osc52_write = true,
                    "deny" | "false" | "0" => cfg.osc52_write = false,
                    _ => errors.push(format!("line {}: bad clipboard-write {value:?}", n + 1)),
                },
                "clipboard-write-limit-bytes" => match value.parse::<usize>() {
                    Ok(v) => cfg.clipboard_write_limit = v,
                    Err(_) => errors.push(format!(
                        "line {}: bad clipboard-write-limit-bytes {value:?}",
                        n + 1
                    )),
                },
                "window-titlebar-background" => match parse_rgb(value) {
                    Some(c) => cfg.titlebar_background = Some(c),
                    None => errors.push(format!(
                        "line {}: bad window-titlebar-background {value:?}",
                        n + 1
                    )),
                },
                "window-titlebar-foreground" => match parse_rgb(value) {
                    Some(c) => cfg.titlebar_foreground = Some(c),
                    None => errors.push(format!(
                        "line {}: bad window-titlebar-foreground {value:?}",
                        n + 1
                    )),
                },
                // `key-remap = from=to` — repeatable. Generic names
                // expand to both sides; sided names hit one key.
                "key-remap" => match parse_key_remap(value) {
                    Ok(entries) => cfg.key_remap.extend(entries),
                    Err(e) => errors.push(format!("line {}: {e}", n + 1)),
                },
                "clipboard-read" => match value {
                    "allow" | "always" => cfg.clipboard_read = ClipboardRead::Allow,
                    "ask" => cfg.clipboard_read = ClipboardRead::Ask,
                    "deny" | "never" => cfg.clipboard_read = ClipboardRead::Deny,
                    _ => errors.push(format!("line {}: bad clipboard-read {value:?}", n + 1)),
                },
                // Ghostty `notify-on-command-finish-action` — a comma
                // list of `bell`/`notify` with `no-` negation, applied
                // over the built-in set (bell on, notify off).
                "notify-on-command-finish-action" => {
                    for tok in value.split(',') {
                        let tok = tok.trim();
                        match tok {
                            "bell" => cfg.notify_on_command_finish_bell = true,
                            "no-bell" => cfg.notify_on_command_finish_bell = false,
                            "notify" => cfg.notify_on_command_finish_notify = true,
                            "no-notify" => cfg.notify_on_command_finish_notify = false,
                            _ => errors.push(format!(
                                "line {}: bad notify-on-command-finish-action token {tok:?}",
                                n + 1
                            )),
                        }
                    }
                }
                "notify-on-command-finish" => {
                    cfg.notify_on_command_finish = match value {
                        "no" => NotifyWhen::No,
                        "unfocused" => NotifyWhen::Unfocused,
                        "always" => NotifyWhen::Always,
                        _ => {
                            errors.push(format!("line {}: bad notify-on-command-finish {value:?}", n + 1));
                            cfg.notify_on_command_finish
                        }
                    };
                }
                "notify-on-command-finish-after" => {
                    match parse_notify_after(value) {
                        Some(s) => cfg.notify_on_command_finish_after = s,
                        None => errors.push(format!(
                            "line {}: bad notify-on-command-finish-after {value:?}",
                            n + 1
                        )),
                    }
                }
                "mouse-shift-capture" => {
                    cfg.mouse_shift_capture = match value {
                        "false" => MouseShiftCapture::False,
                        "true" => MouseShiftCapture::True,
                        "always" => MouseShiftCapture::Always,
                        "never" => MouseShiftCapture::Never,
                        _ => {
                            errors.push(format!("line {}: bad mouse-shift-capture {value:?}", n + 1));
                            cfg.mouse_shift_capture
                        }
                    };
                }
                "cursor-invert-fg-bg" => {
                    cfg.cursor_invert_fg_bg = bool_value(value, n, &mut errors);
                }
                "cursor-click-to-move" => {
                    cfg.cursor_click_to_move = bool_value(value, n, &mut errors);
                }
                "bold-color" => {
                    if value.eq_ignore_ascii_case("bright") {
                        cfg.bold_color = BoldColor::Bright;
                    } else if let Some(rgb) = parse_rgb(value) {
                        cfg.bold_color = BoldColor::Color(rgb);
                    } else {
                        errors.push(format!(
                            "line {}: bad bold-color {value:?} (bright or #rrggbb)",
                            n + 1
                        ));
                    }
                }
                "faint-opacity" => match value.parse::<f32>() {
                    Ok(v) => cfg.faint_opacity = v.clamp(0.0, 1.0),
                    Err(_) => {
                        errors.push(format!("line {}: bad faint-opacity {value:?}", n + 1))
                    }
                },
                "selection-clear-on-typing" => {
                    cfg.selection_clear_on_typing = bool_value(value, n, &mut errors);
                }
                "mouse-hide-while-typing" => match value {
                    "true" | "1" => cfg.mouse_hide_typing = true,
                    "false" | "0" => cfg.mouse_hide_typing = false,
                    _ => errors.push(format!("line {}: bad mouse-hide-while-typing {value:?}", n + 1)),
                },
                "mouse-reporting" => {
                    cfg.mouse_reporting = bool_value(value, n, &mut errors);
                }
                "theme" => {
                    if value.eq_ignore_ascii_case("auto") {
                        cfg.theme = ThemeRef::Auto;
                    } else if let Some((light, dark)) = parse_theme_pair(value) {
                        cfg.theme = ThemeRef::Pair { light, dark };
                    } else if Theme::by_name(value).is_some() {
                        cfg.theme = ThemeRef::Named(value.to_string());
                    } else {
                        errors.push(format!(
                            "line {}: unknown theme {value:?} (one of: auto, {})",
                            n + 1,
                            crate::theme::THEMES.join(", ")
                        ));
                    }
                }
                "copy-on-select" => cfg.copy_on_select = match value {
                    // Ghostty values: `true` → selection clipboard only,
                    // `clipboard` → system clipboard AND selection.
                    "true" | "on" | "primary" => CopyOnSelect::Primary,
                    "clipboard" | "both" => CopyOnSelect::Both,
                    "false" | "no" | "disabled" => CopyOnSelect::Disabled,
                    _ => {
                        errors.push(format!("line {}: bad copy-on-select {value:?}", n + 1));
                        cfg.copy_on_select
                    }
                },
                "shell-integration" => match value {
                    "none" => cfg.shell_integration = ShellIntegration::None,
                    "detect" => cfg.shell_integration = ShellIntegration::Detect,
                    "bash" => cfg.shell_integration = ShellIntegration::Bash,
                    "zsh" => cfg.shell_integration = ShellIntegration::Zsh,
                    "fish" => cfg.shell_integration = ShellIntegration::Fish,
                    _ => errors.push(format!("line {}: bad shell-integration {value:?}", n + 1)),
                },
                "shell-integration-features" => {
                    for feat in value.split(',') {
                        let feat = feat.trim();
                        match feat {
                            "cursor" => cfg.shell_features.cursor = true,
                            "no-cursor" => cfg.shell_features.cursor = false,
                            "sudo" => cfg.shell_features.sudo = true,
                            "no-sudo" => cfg.shell_features.sudo = false,
                            "title" => cfg.shell_features.title = true,
                            "no-title" => cfg.shell_features.title = false,
                            "" => {}
                            _ => errors.push(format!(
                                "line {}: bad shell-integration-feature {feat:?}",
                                n + 1
                            )),
                        }
                    }
                }
                "quick-terminal-size" => match parse_quick_term_size(value) {
                    Ok(s) => cfg.quick_terminal_size = s,
                    Err(msg) => errors.push(format!("line {}: {msg}", n + 1)),
                },
                "quick-terminal-animation-duration" => match value.parse::<f32>() {
                    Ok(v) if (0.0..=5.0).contains(&v) => {
                        cfg.quick_terminal_animation_duration = v;
                    }
                    _ => errors.push(format!(
                        "line {}: bad quick-terminal-animation-duration {value:?}",
                        n + 1
                    )),
                },
                "quick-terminal-position" => match value {
                    "top" => cfg.quick_terminal_position = QuickTermPosition::Top,
                    "bottom" => cfg.quick_terminal_position = QuickTermPosition::Bottom,
                    "left" => cfg.quick_terminal_position = QuickTermPosition::Left,
                    "right" => cfg.quick_terminal_position = QuickTermPosition::Right,
                    "center" => cfg.quick_terminal_position = QuickTermPosition::Center,
                    _ => errors.push(format!(
                        "line {}: bad quick-terminal-position {value:?}",
                        n + 1
                    )),
                },
                "quick-terminal-screen" => match value {
                    "main" => cfg.quick_terminal_screen = QuickTerminalScreen::Main,
                    "mouse" => cfg.quick_terminal_screen = QuickTerminalScreen::Mouse,
                    "macos-menu-bar" => {
                        cfg.quick_terminal_screen = QuickTerminalScreen::MacosMenuBar;
                    }
                    _ => errors.push(format!(
                        "line {}: bad quick-terminal-screen {value:?}",
                        n + 1
                    )),
                },
                "quick-terminal-keyboard-interactivity" => match value {
                    "none" => {
                        cfg.quick_terminal_keyboard_interactivity =
                            QuickTerminalKeyboardInteractivity::None;
                    }
                    "on-demand" => {
                        cfg.quick_terminal_keyboard_interactivity =
                            QuickTerminalKeyboardInteractivity::OnDemand;
                    }
                    "exclusive" => {
                        cfg.quick_terminal_keyboard_interactivity =
                            QuickTerminalKeyboardInteractivity::Exclusive;
                    }
                    _ => errors.push(format!(
                        "line {}: bad quick-terminal-keyboard-interactivity {value:?}",
                        n + 1
                    )),
                },
                "clipboard-trim-trailing-spaces" => match value {
                    "true" | "yes" => cfg.clipboard_trim = true,
                    "false" | "no" => cfg.clipboard_trim = false,
                    _ => errors.push(format!(
                        "line {}: bad clipboard-trim-trailing-spaces {value:?}",
                        n + 1
                    )),
                },
                "clipboard-codepoint-map" => {
                    match parse_clipboard_codepoint_map(value) {
                        Some(entry) => cfg.clipboard_codepoint_map.push(entry),
                        None => errors.push(format!(
                            "line {}: bad clipboard-codepoint-map {value:?} (want U+AAAA[-U+BBBB]=U+XXXX or =text)",
                            n + 1
                        )),
                    }
                }
                // Ghostty `bell-features` — a comma list naming the enabled
                // bell channels; `no-<name>` disables and an empty value
                // turns every channel off (the reference's packed-set
                // semantics: each line applies its items to the set).
                // `system` → the X11 bell, `audio` → `bell_audio_path`
                // through a spawned player (system bell fallback when no
                // path — we bundle no default sound), `attention` → the
                // tab 🔔 badge, `title` → 🔔 in the title, `border` → a
                // border ring.
                "bell-features" => {
                    // A `BellFeatures` packed struct: assigning
                    // REPLACES the whole set — unlisted channels turn
                    // off even when the value is non-empty.
                    cfg.audible_bell = false;
                    cfg.bell_audio = false;
                    cfg.bell_attention = false;
                    cfg.bell_title = false;
                    cfg.bell_border = false;
                    for feature in value.split(',') {
                        let feature = feature.trim();
                        if feature.is_empty() {
                            continue;
                        }
                        let (on, name) = match feature.strip_prefix("no-") {
                            Some(rest) => (false, rest),
                            None => (true, feature),
                        };
                        match name {
                            "system" => cfg.audible_bell = on,
                            "audio" => cfg.bell_audio = on,
                            "attention" => cfg.bell_attention = on,
                            "title" => cfg.bell_title = on,
                            "border" => cfg.bell_border = on,
                            _ => errors.push(format!(
                                "line {}: bad bell-features item {feature:?}",
                                n + 1
                            )),
                        }
                    }
                }
                // Ghostty `bell-audio-path` — sound file for the `audio`
                // bell feature; `~/` expands here; relative paths resolve
                // against the config file's directory at play time.
                "bell-audio-path" => {
                    cfg.bell_audio_path = (!value.trim().is_empty()).then(|| {
                        let v = value.trim();
                        if let Some(rest) = v.strip_prefix("~/")
                            && let Some(home) = std::env::var_os("HOME")
                        {
                            let mut p = std::path::PathBuf::from(home);
                            p.push(rest);
                            return p.to_string_lossy().into_owned();
                        }
                        v.to_string()
                    });
                }
                // Ghostty clamps to 0.0..=1.0 at play time
                // (`std.math.clamp` in `apprt/gtk/class/application.zig`)
                // — accept any finite f64 here; it clamps at use.
                "bell-audio-volume" => match value.parse::<f64>() {
                    Ok(v) if v.is_finite() => cfg.bell_audio_volume = v,
                    _ => errors.push(format!(
                        "line {}: bad bell-audio-volume {value:?}",
                        n + 1
                    )),
                },
                "cursor-style-blink" => {
                    cfg.cursor_blink = Some(bool_value(value, n, &mut errors))
                }
                "cursor-style" => match value {
                    "block" => cfg.cursor_shape = CursorShape::Block,
                    "beam" => cfg.cursor_shape = CursorShape::Beam,
                    "underline" => cfg.cursor_shape = CursorShape::Underline,
                    "hollow-block" => cfg.cursor_shape = CursorShape::HollowBlock,
                    _ => errors.push(format!("line {}: bad cursor-style {value:?}", n + 1)),
                },
                "shell" => cfg.shell = (!value.is_empty()).then(|| value.to_string()),
                "command" => {
                    cfg.command = parse_command(value);
                }
                "initial-command" => {
                    cfg.initial_command = parse_command(value);
                }
                "working-directory" => {
                    // Ghostty `WorkingDirectory`: `home` resolves to the
                    // user's home at load, `inherit` means the launching
                    // process's cwd (None = inherit at spawn).
                    cfg.working_directory = match value {
                        "home" => std::env::var_os("HOME").map(PathBuf::from),
                        "inherit" => None,
                        v if !v.is_empty() => Some(expand_home(v)),
                        _ => cfg.working_directory,
                    };
                }
                "unfocused-split-opacity" => {
                    match value.parse::<f32>() {
                        Ok(v) if (0.0..=1.0).contains(&v) => {
                            cfg.unfocused_split_opacity = v;
                        }
                        _ => errors.push(format!(
                            "line {}: bad unfocused-split-opacity {value:?}",
                            n + 1
                        )),
                    }
                }
                "resize-overlay" => match value {
                    "never" | "false" => cfg.resize_overlay = ResizeOverlay::Never,
                    "always" | "true" => cfg.resize_overlay = ResizeOverlay::Always,
                    "after-first" => cfg.resize_overlay = ResizeOverlay::AfterFirst,
                    _ => errors.push(format!(
                        "line {}: bad resize-overlay {value:?} (want never|always|after-first)",
                        n + 1
                    )),
                },
                "resize-overlay-position" => match value {
                    "center" => {
                        cfg.resize_overlay_position = ResizeOverlayPosition::Center;
                    }
                    "top-left" => {
                        cfg.resize_overlay_position = ResizeOverlayPosition::TopLeft;
                    }
                    "top-center" => {
                        cfg.resize_overlay_position = ResizeOverlayPosition::TopCenter;
                    }
                    "top-right" => {
                        cfg.resize_overlay_position = ResizeOverlayPosition::TopRight;
                    }
                    "bottom-left" => {
                        cfg.resize_overlay_position = ResizeOverlayPosition::BottomLeft;
                    }
                    "bottom-center" => {
                        cfg.resize_overlay_position = ResizeOverlayPosition::BottomCenter;
                    }
                    "bottom-right" => {
                        cfg.resize_overlay_position = ResizeOverlayPosition::BottomRight;
                    }
                    _ => errors.push(format!(
                        "line {}: bad resize-overlay-position {value:?}",
                        n + 1
                    )),
                },
                "resize-overlay-duration" => match parse_duration_ms(value) {
                    Some(ms) => cfg.resize_overlay_ms = ms,
                    None => errors.push(format!(
                        "line {}: bad resize-overlay-duration {value:?} (want e.g. 750ms)",
                        n + 1
                    )),
                },
                "osc-color-report-format" => match value {
                    "none" => cfg.osc_color_report_format = OscColorReportFormat::None,
                    "8-bit" => cfg.osc_color_report_format = OscColorReportFormat::Bits8,
                    "16-bit" => cfg.osc_color_report_format = OscColorReportFormat::Bits16,
                    _ => errors.push(format!(
                        "line {}: bad osc-color-report-format {value:?}",
                        n + 1
                    )),
                },
                "quick-terminal-autohide" => {
                    cfg.quick_terminal_autohide = bool_value(value, n, &mut errors);
                }
                "focus-follows-mouse" => {
                    cfg.focus_follows_mouse = bool_value(value, n, &mut errors);
                }
                "window-width" => match value.parse::<f32>() {
                    Ok(v) if (0.0..=4000.0).contains(&v) => cfg.window_width = v,
                    _ => errors.push(format!("line {}: bad window-width {value:?}", n + 1)),
                },
                "window-height" => match value.parse::<f32>() {
                    Ok(v) if (0.0..=4000.0).contains(&v) => cfg.window_height = v,
                    _ => errors.push(format!("line {}: bad window-height {value:?}", n + 1)),
                },
                "window-position-x" => match value.parse::<f32>() {
                    Ok(v) if (-2000.0..=8000.0).contains(&v) => cfg.window_x = Some(v),
                    _ => errors.push(format!("line {}: bad window-position-x {value:?}", n + 1)),
                },
                "window-position-y" => match value.parse::<f32>() {
                    Ok(v) if (-2000.0..=8000.0).contains(&v) => cfg.window_y = Some(v),
                    _ => errors.push(format!("line {}: bad window-position-y {value:?}", n + 1)),
                },
                "link-url" => {
                    cfg.link_url = bool_value(value, n, &mut errors);
                }
                "link-hover" => {
                    cfg.link_hover = bool_value(value, n, &mut errors);
                }
                "link-previews" => match value {
                    "true" => cfg.link_previews = LinkPreviews::True,
                    "osc8" => cfg.link_previews = LinkPreviews::Osc8,
                    "false" => cfg.link_previews = LinkPreviews::False,
                    _ => errors.push(format!(
                        "line {}: bad link-previews {value:?} (true|osc8|false)",
                        n + 1
                    )),
                },
                "link-osc8" => {
                    cfg.link_osc8 = bool_value(value, n, &mut errors);
                }
                "open-link-modifier" => {
                    match value.parse::<LinkMod>() {
                        Ok(m) => cfg.open_link_modifier = m,
                        Err(e) => errors.push(format!("line {}: {e}", n + 1)),
                    }
                }
                "macos-option-as-alt" => match value {
                    "false" => cfg.macos_option_as_alt = MacosOptionAsAlt::False,
                    "true" => cfg.macos_option_as_alt = MacosOptionAsAlt::True,
                    "left" => cfg.macos_option_as_alt = MacosOptionAsAlt::Left,
                    "right" => cfg.macos_option_as_alt = MacosOptionAsAlt::Right,
                    _ => errors.push(format!(
                        "line {}: bad macos-option-as-alt {value:?} (want false|true|left|right)",
                        n + 1
                    )),
                },
                "click-repeat-interval" => match value.parse::<u64>() {
                    Ok(v) if (50..=2000).contains(&v) => cfg.click_interval = v,
                    _ => errors.push(format!("line {}: bad click-repeat-interval {value:?}", n + 1)),
                },
                "selection-invert-fg-bg" => {
                    cfg.selection_invert = bool_value(value, n, &mut errors);
                }
                "window-save-state" => {
                    cfg.window_save_state = bool_value(value, n, &mut errors);
                }
                "fullscreen" => {
                    cfg.window_fullscreen = bool_value(value, n, &mut errors);
                }
                "wait-after-command" => {
                    cfg.wait_after_command = bool_value(value, n, &mut errors);
                }
                "quit-after-last-window-closed" => {
                    cfg.quit_after_last_window_closed = bool_value(value, n, &mut errors);
                }
                "quit-after-last-window-closed-delay" => {
                    match parse_duration_ms(value) {
                        // Ghostty clamps below 1s up to 1s; `0` disables
                        // (we keep None = immediate as the unset form).
                        Some(ms) => {
                            cfg.quit_after_last_window_closed_delay =
                                Some((ms as f64 / 1000.0).max(1.0));
                        }
                        None => errors.push(format!(
                            "line {}: bad quit-after-last-window-closed-delay {value:?}",
                            n + 1
                        )),
                    }
                }
                "window-theme" => match value {
                    "auto" => cfg.window_theme = WindowTheme::Auto,
                    "system" => cfg.window_theme = WindowTheme::System,
                    "light" => cfg.window_theme = WindowTheme::Light,
                    "dark" => cfg.window_theme = WindowTheme::Dark,
                    "ghostty" => cfg.window_theme = WindowTheme::Ghostty,
                    _ => errors.push(format!(
                        "line {}: bad window-theme {value:?} (want auto|system|light|dark|ghostty)",
                        n + 1
                    )),
                },
                "window-title-font-family" => {
                    cfg.window_title_font_family = if value.is_empty() {
                        None
                    } else {
                        Some(value.to_string())
                    };
                }
                // `class` — WM_CLASS / app_id for every window
                // (water-rs/waterui#1291 → `Window::app_id`).
                "class" => {
                    cfg.app_class = if value.is_empty() {
                        None
                    } else {
                        Some(value.to_string())
                    };
                }
                // `x11-instance-name` — the WM_CLASS instance part
                // (`Window::instance_name`, water-rs/hydrolysis#70 fix).
                "x11-instance-name" => {
                    cfg.x11_instance_name = if value.is_empty() {
                        None
                    } else {
                        Some(value.to_string())
                    };
                }
                "window-decoration" => {
                    cfg.window_decoration = match value {
                        "false" | "none" => false,
                        "true" | "client" | "server" | "auto" => true,
                        _ => bool_value(value, n, &mut errors),
                    };
                }
                "window-vsync" => {
                    cfg.window_vsync = bool_value(value, n, &mut errors);
                }
                "window-colorspace" => match value {
                    "srgb" => cfg.window_colorspace = WindowColorspace::Srgb,
                    "display-p3" => cfg.window_colorspace = WindowColorspace::DisplayP3,
                    _ => errors.push(format!(
                        "line {}: bad window-colorspace {value:?} (want srgb|display-p3)",
                        n + 1
                    )),
                },
                "window-icon" => {
                    let p = value.trim();
                    if p.is_empty() || p == "none" {
                        cfg.window_icon = None;
                    } else {
                        let expanded = if let Some(rest) = p.strip_prefix("~/") {
                            std::env::var_os("HOME")
                                .map(|h| PathBuf::from(h).join(rest))
                                .unwrap_or_else(|| PathBuf::from(p))
                        } else {
                            PathBuf::from(p)
                        };
                        cfg.window_icon = Some(expanded);
                    }
                }
                "custom-shader" => {
                    let p = value.trim();
                    if p.is_empty() || p == "none" {
                        cfg.custom_shader.clear();
                    } else {
                        let expanded = if let Some(rest) = p.strip_prefix("~/") {
                            std::env::var_os("HOME")
                                .map(|h| PathBuf::from(h).join(rest))
                                .unwrap_or_else(|| PathBuf::from(p))
                        } else {
                            PathBuf::from(p)
                        };
                        cfg.custom_shader.push(expanded);
                    }
                }
                "custom-shader-animation" => match value {
                    "true" => cfg.custom_shader_animation = CustomShaderAnimation::Focused,
                    "false" => cfg.custom_shader_animation = CustomShaderAnimation::False,
                    "always" => cfg.custom_shader_animation = CustomShaderAnimation::Always,
                    _ => errors.push(format!(
                        "line {}: bad custom-shader-animation {value:?} (want true|false|always)",
                        n + 1
                    )),
                },
                "background-image" => {
                    let p = value.trim();
                    if p.is_empty() || p == "none" {
                        cfg.background_image = None;
                    } else {
                        let expanded = if let Some(rest) = p.strip_prefix("~/") {
                            std::env::var_os("HOME")
                                .map(|h| PathBuf::from(h).join(rest))
                                .unwrap_or_else(|| PathBuf::from(p))
                        } else {
                            PathBuf::from(p)
                        };
                        cfg.background_image = Some(expanded);
                    }
                }
                "background-image-opacity" => {
                    match value.parse::<f32>() {
                        Ok(v) if (0.0..=1.0).contains(&v) => {
                            cfg.background_image_opacity = v;
                        }
                        _ => errors.push(format!(
                            "line {}: bad background-image-opacity {value:?}",
                            n + 1
                        )),
                    }
                }
                "background-image-fit" => match value {
                    "contain" => cfg.background_image_fit = BgFit::Contain,
                    "cover" => cfg.background_image_fit = BgFit::Cover,
                    "stretch" => cfg.background_image_fit = BgFit::Stretch,
                    "none" => cfg.background_image_fit = BgFit::None,
                    _ => errors.push(format!(
                        "line {}: bad background-image-fit {value:?}",
                        n + 1
                    )),
                },
                "background-image-repeat" => {
                    cfg.background_image_repeat = bool_value(value, n, &mut errors);
                }
                "background-image-position" => {
                    cfg.background_image_position = match value {
                        "top-left" => BgPos::TopLeft,
                        "top-center" => BgPos::TopCenter,
                        "top-right" => BgPos::TopRight,
                        "center-left" => BgPos::CenterLeft,
                        "center" => BgPos::Center,
                        "center-right" => BgPos::CenterRight,
                        "bottom-left" => BgPos::BottomLeft,
                        "bottom-center" => BgPos::BottomCenter,
                        "bottom-right" => BgPos::BottomRight,
                        _ => {
                            errors.push(format!(
                                "line {}: bad background-image-position {value:?}",
                                n + 1
                            ));
                            BgPos::Center
                        }
                    };
                }
                "window-new-tab-position" => {
                    match value {
                        "end" => cfg.new_tab_position = NewTabPosition::End,
                        "current" => cfg.new_tab_position = NewTabPosition::Current,
                        _ => errors.push(format!(
                            "line {}: bad window-new-tab-position {value:?} (end|current)",
                            n + 1
                        )),
                    }
                }
                "window-inherit-working-directory" => {
                    cfg.inherit_working_directory = bool_value(value, n, &mut errors);
                }
                "tab-inherit-working-directory" => {
                    cfg.tab_inherit_working_directory = bool_value(value, n, &mut errors);
                }
                "split-inherit-working-directory" => {
                    cfg.split_inherit_working_directory = bool_value(value, n, &mut errors);
                }
                "window-inherit-font-size" => {
                    cfg.inherit_font_size = bool_value(value, n, &mut errors);
                }
                "scroll-to-cursor" => {
                    cfg.scroll_to_cursor = bool_value(value, n, &mut errors);
                }
                "cursor-text" => match parse_cell_color(value) {
                    Some(rgb) => cfg.cursor_text = Some(rgb),
                    None => errors.push(format!("line {}: bad cursor-text {value:?}", n + 1)),
                },
                "background-opacity-cells" => {
                    cfg.background_opacity_cells = bool_value(value, n, &mut errors)
                }
                "window-padding-color" => match value {
                    "background" => cfg.window_padding_color = WindowPaddingColor::Background,
                    "extend" => cfg.window_padding_color = WindowPaddingColor::Extend,
                    "extend-always" => cfg.window_padding_color = WindowPaddingColor::ExtendAlways,
                    _ => errors.push(format!("line {}: bad window-padding-color {value:?}", n + 1)),
                },
                // Ghostty `scroll-to-bottom = keystroke,output` — a
                // comma set with `no-` negations (empty = nothing
                // scrolls you).
                "scroll-to-bottom" => {
                    if value.trim().is_empty() {
                        cfg.scroll_bottom_keystroke = false;
                        cfg.scroll_bottom_output = false;
                    }
                    for item in value.split(',') {
                        let item = item.trim();
                        if item.is_empty() {
                            continue;
                        }
                        let (on, name) = match item.strip_prefix("no-") {
                            Some(rest) => (false, rest),
                            None => (true, item),
                        };
                        match name {
                            "keystroke" => cfg.scroll_bottom_keystroke = on,
                            "output" => cfg.scroll_bottom_output = on,
                            _ => errors.push(format!(
                                "line {}: bad scroll-to-bottom item {item:?}",
                                n + 1
                            )),
                        }
                    }
                }
                "cursor-opacity" => match value.parse::<f32>() {
                    Ok(v) if (0.0..=1.0).contains(&v) => cfg.cursor_opacity = v,
                    _ => errors.push(format!("line {}: bad cursor-opacity {value:?}", n + 1)),
                },
                "env" => match value.split_once('=') {
                    Some((name, val)) if !name.trim().is_empty() => {
                        cfg.env.push((name.trim().to_string(), val.to_string()));
                    }
                    _ => errors.push(format!(
                        "line {}: bad env {value:?} (want NAME=VALUE)",
                        n + 1
                    )),
                },
                "adjust-cell-width" => match parse_cell_adjust(value) {
                    Some(pct) => cfg.cell_width_adjust = pct,
                    None => errors.push(format!(
                        "line {}: bad adjust-cell-width {value:?} (want N% or Npx)",
                        n + 1
                    )),
                },
                "adjust-cell-height" => match parse_cell_adjust(value) {
                    Some(pct) => cfg.cell_height_adjust = pct,
                    None => errors.push(format!(
                        "line {}: bad adjust-cell-height {value:?} (want N% or Npx)",
                        n + 1
                    )),
                },
                "adjust-font-baseline" => match parse_cell_adjust(value) {
                    Some(pct) => cfg.font_baseline_adjust = pct,
                    None => errors.push(format!(
                        "line {}: bad adjust-font-baseline {value:?} (want N% or Npx)",
                        n + 1
                    )),
                },
                "adjust-cursor-thickness" => {
                    match value.parse::<u16>() {
                        Ok(p) => cfg.adjust_cursor_thickness = p,
                        Err(_) => errors.push(format!(
                            "line {}: bad adjust-cursor-thickness {value:?} (want percent)",
                            n + 1
                        )),
                    }
                }
                "adjust-cursor-height" => match value
                    .strip_suffix('%')
                    .unwrap_or(value)
                    .parse::<u16>()
                {
                    Ok(p) => cfg.adjust_cursor_height = p,
                    Err(_) => errors.push(format!(
                        "line {}: bad adjust-cursor-height {value:?} (want percent)",
                        n + 1
                    )),
                },
                "progress-style" => {
                    cfg.progress_style = bool_value(value, n, &mut errors);
                }
                "desktop-notifications" => {
                    cfg.desktop_notifications = bool_value(value, n, &mut errors);
                }
                "abnormal-command-exit-runtime" => match value.parse::<u64>() {
                    Ok(ms) => cfg.abnormal_command_exit_runtime = ms,
                    Err(_) => errors.push(format!(
                        "line {}: bad abnormal-command-exit-runtime {value:?} (want ms)",
                        n + 1
                    )),
                },
                "grapheme-width-method" => match value {
                    "unicode" => cfg.grapheme_width_method = GraphemeWidthMethod::Unicode,
                    "legacy" => cfg.grapheme_width_method = GraphemeWidthMethod::Legacy,
                    _ => errors.push(format!(
                        "line {}: bad grapheme-width-method {value:?} (want unicode|legacy)",
                        n + 1
                    )),
                },
                "adjust-underline-position" => match value.parse::<i16>() {
                    Ok(p) => cfg.adjust_underline_position = p,
                    Err(_) => errors.push(format!(
                        "line {}: bad adjust-underline-position {value:?} (want points)",
                        n + 1
                    )),
                },
                "adjust-underline-thickness" => match value.parse::<u16>() {
                    Ok(p) => cfg.adjust_underline_thickness = p,
                    Err(_) => errors.push(format!(
                        "line {}: bad adjust-underline-thickness {value:?} (want percent)",
                        n + 1
                    )),
                },
                "adjust-strikethrough-position" => {
                    match value.parse::<i16>() {
                        Ok(p) => cfg.adjust_strikethrough_position = p,
                        Err(_) => errors.push(format!(
                            "line {}: bad adjust-strikethrough-position {value:?} (want points)",
                            n + 1
                        )),
                    }
                }
                "adjust-strikethrough-thickness" => {
                    match value.parse::<u16>() {
                        Ok(p) => cfg.adjust_strikethrough_thickness = p,
                        Err(_) => errors.push(format!(
                            "line {}: bad adjust-strikethrough-thickness {value:?} (want percent)",
                            n + 1
                        )),
                    }
                }
                "window-subtitle" => {
                    if value.is_empty() {
                        cfg.window_subtitle = None;
                    } else {
                        cfg.window_subtitle = Some(value.to_string());
                    }
                }
                "font-feature" => {
                    for spec in value.split(',') {
                        let spec = spec.trim();
                        if spec.is_empty() {
                            continue;
                        }
                        if crate::fonts::parse_font_feature(spec).is_some() {
                            cfg.font_features.push(spec.to_string());
                        } else {
                            errors.push(format!(
                                "line {}: bad font-feature {spec:?} (want -tag, +tag, tag or tag=N)",
                                n + 1
                            ));
                        }
                    }
                }
                "font-shaping-break" => {
                    // Ghostty `FontShapingBreak` packed struct (1.2+):
                    // only member `cursor`. Named items set, `no-`
                    // clears, empty clears all — assignment applies the
                    // comma list in order.
                    if value.trim().is_empty() {
                        cfg.font_shaping_break = false;
                    } else {
                        for tok in value.split(',').map(str::trim) {
                            match tok {
                                "cursor" => cfg.font_shaping_break = true,
                                "no-cursor" => cfg.font_shaping_break = false,
                                _ => errors.push(format!(
                                    "line {}: bad font-shaping-break {value:?} (cursor|no-cursor)",
                                    n + 1
                                )),
                            }
                        }
                    }
                }
                "minimum-contrast" => match value.parse::<f32>() {
                    Ok(v) if (1.0..=21.0).contains(&v) => cfg.minimum_contrast = v,
                    _ => errors.push(format!(
                        "line {}: bad minimum-contrast {value:?} (want 1.0-21.0)",
                        n + 1
                    )),
                },
                "window-show-tab-bar" => match value {
                    "always" => cfg.tab_bar_min_tabs = 1,
                    "auto" => cfg.tab_bar_min_tabs = 2,
                    "never" => cfg.tab_bar_min_tabs = usize::MAX,
                    _ => errors.push(format!("line {}: bad window-show-tab-bar {value:?}", n + 1)),
                },
                "tab-bar-min-tabs" => match value.parse::<usize>() {
                    Ok(v) if v <= 64 => cfg.tab_bar_min_tabs = v,
                    _ => errors.push(format!("line {}: bad tab-bar-min-tabs {value:?}", n + 1)),
                },
                "selection-word-chars" => {
                    cfg.word_select_chars =
                        value.replace("\\t", "\t").replace("\\n", "\n");
                }
                "visual-bell-color" => match parse_rgb(value) {
                    Some(rgb) => cfg.visual_bell_color = Some(rgb),
                    None => errors.push(format!(
                        "line {}: bad visual-bell-color {value:?}",
                        n + 1
                    )),
                },
                "open-link-with" => {
                    cfg.open_link_with = (!value.is_empty()).then(|| value.to_string());
                }
                "link" => match regex::Regex::new(value) {
                    Ok(re) => cfg.link_patterns.push(re),
                    Err(e) => errors.push(format!("line {}: bad link regex {value:?}: {e}", n + 1)),
                },
                "enquiry-response" => {
                    cfg.enquiry_response = match c_escapes(value) {
                        Ok(s) if s.is_empty() => None,
                        Ok(s) => Some(s),
                        Err(e) => {
                            errors.push(format!("line {}: {e}", n + 1));
                            None
                        }
                    };
                }
                "clipboard-paste-bracketed-safe" => {
                    cfg.paste_bracketed_safe = bool_value(value, n, &mut errors);
                }
                "image-storage-limit" => match value.parse::<usize>() {
                    Ok(v) => cfg.image_storage_limit = v,
                    _ => errors.push(format!("line {}: bad image-storage-limit {value:?}", n + 1)),
                },
                "app-notifications" => match value {
                    "clipboard-copy" => cfg.app_notify_clipboard_copy = true,
                    "no-clipboard-copy" => cfg.app_notify_clipboard_copy = false,
                    "config-reload" => cfg.app_notify_config_reload = true,
                    "no-config-reload" => cfg.app_notify_config_reload = false,
                    _ => errors.push(format!(
                        "line {}: bad app-notifications {value:?} (want clipboard-copy|config-reload, no- prefix disables)",
                        n + 1
                    )),
                },
                "selection-clear-on-copy" => match value {
                    "true" | "yes" => cfg.selection_clear_on_copy = true,
                    "false" | "no" => cfg.selection_clear_on_copy = false,
                    _ => errors.push(format!(
                        "line {}: bad selection-clear-on-copy {value:?}",
                        n + 1
                    )),
                },
                "undo-timeout" => match parse_duration_ms(value) {
                    Some(ms) => cfg.undo_timeout_ms = ms,
                    None => errors.push(format!(
                        "line {}: bad undo-timeout {value:?} (want e.g. 5s)",
                        n + 1
                    )),
                },
                "title-report" => match value {
                    "true" | "yes" => cfg.title_report = true,
                    "false" | "no" => cfg.title_report = false,
                    _ => errors.push(format!("line {}: bad title-report {value:?}", n + 1)),
                },
                "vt-kam-allowed" => match value {
                    "true" | "yes" => cfg.vt_kam_allowed = true,
                    "false" | "no" => cfg.vt_kam_allowed = false,
                    _ => errors.push(format!("line {}: bad vt-kam-allowed {value:?}", n + 1)),
                },
                "vt-window-resize-allowed" => match value {
                    "true" | "yes" => cfg.vt_window_resize_allowed = true,
                    "false" | "no" => cfg.vt_window_resize_allowed = false,
                    _ => errors.push(format!(
                        "line {}: bad vt-window-resize-allowed {value:?}",
                        n + 1
                    )),
                },
                "search-foreground" => match parse_cell_color(value) {
                    Some(c) => cfg.search_foreground = Some(c),
                    None => errors
                        .push(format!("line {}: bad search-foreground {value:?}", n + 1)),
                },
                "search-background" => match parse_cell_color(value) {
                    Some(c) => cfg.search_background = Some(c),
                    None => errors
                        .push(format!("line {}: bad search-background {value:?}", n + 1)),
                },
                "search-selected-foreground" => match parse_cell_color(value) {
                    Some(c) => cfg.search_selected_foreground = Some(c),
                    None => errors.push(format!(
                        "line {}: bad search-selected-foreground {value:?}",
                        n + 1
                    )),
                },
                "search-selected-background" => match parse_cell_color(value) {
                    Some(c) => cfg.search_selected_background = Some(c),
                    None => errors.push(format!(
                        "line {}: bad search-selected-background {value:?}",
                        n + 1
                    )),
                },
                "split-preserve-zoom" => match value {
                    "navigation" => cfg.split_preserve_zoom_navigation = true,
                    "no-navigation" => cfg.split_preserve_zoom_navigation = false,
                    _ => errors.push(format!(
                        "line {}: bad split-preserve-zoom {value:?} (want navigation|no-navigation)",
                        n + 1
                    )),
                },
                "config-default-files" => match value {
                    "true" | "yes" => cfg.config_default_files = true,
                    "false" | "no" => cfg.config_default_files = false,
                    _ => errors.push(format!(
                        "line {}: bad config-default-files {value:?}",
                        n + 1
                    )),
                },
                // Expansion happens in `load` (the directive's file text is
                // spliced in before `parse` runs); the surviving line only
                // records the path for diagnostics.
                "config-file" => {
                    if !value.is_empty() {
                        cfg.config_files.push(expand_home(value));
                    }
                }
                "keybind" if value.trim().eq_ignore_ascii_case("clear") => {
                    // Ghostty `keybind = clear` — wipe every bind parsed so
                    // far AND suppress the built-in chord table; `keybind`
                    // lines after this rebuild from zero.
                    cfg.keybinds.clear();
                    cfg.keybinds_cleared = true;
                }
                "keybind" => {
                    // `keybind = chain=<action>` (Ghostty chained
                    // actions): appends to the most recently defined
                    // keybind, so the chord runs its action list in
                    // order. The chained entry has no trigger of its
                    // own — prefixes do not exist on it.
                    if let Some(rest) = value.strip_prefix("chain=") {
                        let act = rest.trim();
                        let Some(action) = action_from_str(&act.to_lowercase(), act) else {
                            errors.push(format!("line {}: bad chain= action {act:?}", n + 1));
                            continue;
                        };
                        match cfg.keybinds.last_mut().map(|(_, a)| a) {
                            Some(Some(TermAction::Sequence(seq))) => seq.push(action),
                            Some(Some(prev)) => {
                                let first = std::mem::replace(prev, TermAction::Ignore);
                                *prev = TermAction::Sequence(vec![first, action]);
                            }
                            Some(None) => errors.push(format!(
                                "line {}: chain= follows an unbind on line {}",
                                n + 1, n
                            )),
                            None => errors.push(format!(
                                "line {}: chain= with no preceding keybind",
                                n + 1
                            )),
                        }
                        continue;
                    }
                    // `keybind = <table>/` (a table name and nothing
                    // else) defines and clears that key table —
                    // drops every earlier bind in it (Ghostty).
                    let trig_text = value.split('=').next().unwrap_or("").trim();
                    if !value.contains('=')
                        && let Some(name) = trig_text.strip_suffix('/')
                        && is_key_table_name(name)
                    {
                        cfg.keybinds
                            .retain(|(t, _)| t.table.as_deref() != Some(name));
                        continue;
                    }
                    match parse_keybind(value) {
                        // Ghostty: triggers ignore prefixes — a later
                        // `keybind` on the same chord replaces the earlier
                        // entry wholesale, flags included.
                        Ok((trig, action)) => {
                            cfg.keybinds.retain(|(t, _)| {
                                if t.table != trig.table {
                                    return true;
                                }
                                if t.chord == trig.chord {
                                    return false;
                                }
                                // Ghostty: a non-sequence binding for a
                                // sequence's first step unbinds the whole
                                // sequence ("the entire previously bound
                                // sequence will be unbound"). The reverse
                                // direction shadows at lookup, not here.
                                if trig.seq.is_empty()
                                    && !t.seq.is_empty()
                                    && seq_step_chord(&t.seq[0]) == trig.chord
                                {
                                    return false;
                                }
                                true
                            });
                            // A sequence `unbind` removes the matching
                            // sequence outright — unlike a plain unbind
                            // there is no "bound to nothing" entry to
                            // keep (a stored None seq bind would still
                            // Fire on its trigger).
                            if trig.seq.is_empty() || action.is_some() {
                                cfg.keybinds.push((trig, action));
                            }
                        }
                        Err(e) => errors.push(format!("line {}: {e}", n + 1)),
                    }
                }
                _ => errors.push(format!("line {}: unknown key {key:?}", n + 1)),
            }
        }
        (cfg, errors)
    }

    /// Load a config file; a missing file yields defaults and a template
    /// is written so the user can discover the format.
    /// Every default config location in load order (later wins):
    /// each `$XDG_CONFIG_DIRS` entry's `hydroterm/config`, then
    /// `$XDG_CONFIG_HOME/hydroterm/config` (highest precedence).
    /// `XDG_CONFIG_DIRS` unset falls back to `/etc/xdg` (freedesktop).
    pub fn default_paths() -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        match std::env::var_os("XDG_CONFIG_DIRS") {
            Some(dirs) => {
                for d in std::env::split_paths(&dirs) {
                    out.push(d.join("hydroterm/config"));
                }
            }
            None => out.push(PathBuf::from("/etc/xdg/hydroterm/config")),
        }
        out.push(default_path());
        out
    }

    /// Load the default locations in precedence order — the reference
    /// reads every default file, lowest precedence first. A file that
    /// sets `config-default-files = false` ends the chain early (the
    /// flag's file itself still applies). Missing files are skipped,
    /// except the XDG_CONFIG_HOME path, which gets the template like
    /// `load` does.
    pub fn load_defaults() -> (Self, Vec<String>) {
        let mut texts = String::new();
        let mut errors: Vec<String> = Vec::new();
        let home = default_path();
        let paths = Self::default_paths();
        let mut applied: Vec<PathBuf> = Vec::new();
        for path in &paths {
            let text = match std::fs::read_to_string(path) {
                Ok(t) => Some(t),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if path == &home {
                        // Last path = the home file: seed the template
                        // and take its contents so reload tests see it.
                        if let Some(dir) = path.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        let _ = std::fs::write(path, TEMPLATE);
                        Some(TEMPLATE.to_string())
                    } else {
                        None
                    }
                }
                Err(e) => {
                    errors.push(format!("reading {}: {e}", path.display()));
                    None
                }
            };
            let Some(text) = text else { continue };
            applied.push(path.clone());
            // Includes splice per file so a `config-file =` path resolves
            // against its own directory, not the chain's.
            let mut visited = std::collections::HashSet::new();
            if let Ok(canon) = path.canonicalize() {
                visited.insert(canon);
            }
            let mut warnings = Vec::new();
            let expanded = expand_includes(&text, path, &mut visited, &mut warnings);
            errors.extend(warnings);
            texts.push_str(&expanded);
            // `config-default-files = false` ends the chain after this
            // file's own lines have applied.
            if !Self::parse(&expanded).0.config_default_files {
                break;
            }
        }
        let (mut cfg, errs) = Self::parse(&texts);
        errors.extend(errs);
        // `config_files` records the default locations actually applied
        // (the chain stops early on `config-default-files = false`).
        applied.extend(std::mem::take(&mut cfg.config_files));
        cfg.config_files = applied;
        (cfg, errors)
    }

    pub fn load(path: &Path) -> (Self, Vec<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut visited = std::collections::HashSet::new();
                if let Ok(canon) = path.canonicalize() {
                    visited.insert(canon);
                }
                let mut warnings = Vec::new();
                let expanded = expand_includes(&text, path, &mut visited, &mut warnings);
                let (cfg, mut errors) = Self::parse(&expanded);
                errors.splice(0..0, warnings);
                (cfg, errors)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(path, TEMPLATE);
                (Self::default(), Vec::new())
            }
            Err(e) => (
                Self::default(),
                vec![format!("reading {}: {e}", path.display())],
            ),
        }
    }
}

/// `config-file = <path>` include expansion: each directive's file text is
/// spliced in after the line (the directive itself stays so `parse` records
/// it in `config_files`). Paths are relative to the including file's
/// directory; `~` expands. Cycles and unreadable files warn, not fail —
/// matching Ghostty's include semantics.
pub(super) fn expand_includes(
    text: &str,
    containing: &Path,
    visited: &mut std::collections::HashSet<PathBuf>,
    warnings: &mut Vec<String>,
) -> String {
    let dir = containing
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        out.push_str(line);
        out.push('\n');
        let t = line.trim();
        let Some((key, value)) = t.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("config-file") {
            let value = value.trim().trim_matches('"');
            let raw = expand_home(value);
            let path = if raw.is_absolute() {
                raw
            } else {
                dir.join(&raw)
            };
            let canon = path.canonicalize().unwrap_or_else(|_| path.clone());
            if !visited.insert(canon) {
                warnings.push(format!("config-file cycle: {}", path.display()));
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(body) => {
                    out.push_str(&expand_includes(&body, &path, visited, warnings));
                }
                Err(e) => {
                    warnings.push(format!("config-file {}: {e}", path.display()));
                }
            }
        }
    }
    out
}
pub(super) fn parse_cell_adjust(value: &str) -> Option<CellAdjust> {
    let v = value.trim();
    if let Some(p) = v.strip_suffix('%') {
        let f: f32 = p.trim().parse().ok()?;
        return (-50.0..=100.0)
            .contains(&f)
            .then_some(CellAdjust::Fraction(f / 100.0));
    }
    if let Some(p) = v.strip_suffix("px") {
        let f: f32 = p.trim().parse().ok()?;
        return (-100.0..=200.0)
            .contains(&f)
            .then_some(CellAdjust::Points(f));
    }
    let f: f32 = v.parse().ok()?;
    (-50.0..=100.0)
        .contains(&f)
        .then_some(CellAdjust::Fraction(f / 100.0))
}

/// `theme = light:<name>,dark:<name>` — Ghostty's per-mode theme pair.
/// Either order; both keys required; each name must resolve to the
/// catalog. Returns `Some((light, dark))` only on a full pair.
pub(super) fn parse_theme_pair(value: &str) -> Option<(String, String)> {
    let mut light = None;
    let mut dark = None;
    for field in value.split(',') {
        let field = field.trim();
        if let Some(v) = field.strip_prefix("light:") {
            light = Some(v.trim().to_string());
        } else if let Some(v) = field.strip_prefix("dark:") {
            dark = Some(v.trim().to_string());
        }
    }
    let (light, dark) = (light?, dark?);
    if Theme::by_name(&light).is_none() || Theme::by_name(&dark).is_none() {
        return None;
    }
    Some((light, dark))
}

/// `quick-terminal-size = <a>[,<b>]` — each extent is `N%` or `Npx`;
/// a bare number is a config error (Ghostty).
pub(super) fn parse_quick_term_size(
    value: &str,
) -> Result<Option<(QuickTermSize, Option<QuickTermSize>)>, String> {
    pub(super) fn one(v: &str) -> Result<QuickTermSize, String> {
        let v = v.trim();
        if let Some(p) = v.strip_suffix('%') {
            return p
                .trim()
                .parse::<f64>()
                .map(QuickTermSize::Percent)
                .map_err(|_| format!("bad quick-terminal-size {v:?}"));
        }
        if let Some(p) = v.strip_suffix("px") {
            return p
                .trim()
                .parse::<f64>()
                .map(QuickTermSize::Px)
                .map_err(|_| format!("bad quick-terminal-size {v:?}"));
        }
        Err(format!("quick-terminal-size {v:?} needs a % or px suffix"))
    }
    let mut parts = value.splitn(2, ',');
    let a = one(parts.next().unwrap_or_default())?;
    let b = match parts.next() {
        Some(v) => Some(one(v)?),
        None => None,
    };
    Ok(Some((a, b)))
}

/// `notify-on-command-finish-after` duration — `5s`, `500ms`, `1m`,
/// `1h`, or a bare number of seconds (Ghostty accepts its duration
/// spellings; we cover the same ground).
pub(super) fn parse_notify_after(value: &str) -> Option<f64> {
    let v = value.trim();
    for (suffix, scale) in [("ms", 0.001), ("s", 1.0), ("m", 60.0), ("h", 3600.0)] {
        if let Some(n) = v.strip_suffix(suffix) {
            return n
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|x| *x >= 0.0)
                .map(|x| x * scale);
        }
    }
    v.parse::<f64>().ok().filter(|x| *x >= 0.0)
}

/// `~/…` expands to `$HOME/…`; anything else passes through verbatim.
pub(super) fn expand_home(value: &str) -> PathBuf {
    if let Some(rest) = value.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(value)
}

/// `cell-foreground` / `cell-background` / a direct color —
/// Ghostty `TerminalColor` (the two `cell-*` values since 1.2.0).
pub(super) fn parse_cell_color(value: &str) -> Option<CellColor> {
    match value {
        "cell-foreground" => Some(CellColor::CellForeground),
        "cell-background" => Some(CellColor::CellBackground),
        _ => parse_rgb(value).map(CellColor::Rgb),
    }
}

/// `#rgb` / `#rrggbb` / `0xrrggbb` → a terminal RGB. No names,
/// no alpha — those live in the theme, not the override keys.
pub(super) fn parse_rgb(value: &str) -> Option<Rgb> {
    let hex = value
        .strip_prefix('#')
        .or_else(|| value.strip_prefix("0x"))
        .or_else(|| value.strip_prefix("0X"))?;
    let u32_from_hex = |s: &str| u32::from_str_radix(s, 16).ok();
    match hex.len() {
        3 => u32_from_hex(hex).map(|v| {
            let r = ((v >> 8) & 0xf) as u8;
            let g = ((v >> 4) & 0xf) as u8;
            let b = (v & 0xf) as u8;
            Rgb {
                r: r * 17,
                g: g * 17,
                b: b * 17,
            }
        }),
        6 => u32_from_hex(hex).map(|v| Rgb {
            r: ((v >> 16) & 0xff) as u8,
            g: ((v >> 8) & 0xff) as u8,
            b: (v & 0xff) as u8,
        }),
        _ => None,
    }
}

/// Parse `U+AAAA[-U+BBBB]=Family Name` (Ghostty `font-codepoint-map`).
pub(super) fn parse_codepoint_map(value: &str) -> Option<(u32, u32, String)> {
    let (range, family) = value.split_once('=')?;
    let family = family.trim();
    if family.is_empty() {
        return None;
    }
    let hex =
        |s: &str| -> Option<u32> { u32::from_str_radix(s.trim().strip_prefix("U+")?, 16).ok() };
    let mut parts = range.splitn(2, '-');
    let lo = hex(parts.next()?)?;
    let hi = match parts.next() {
        Some(h) => hex(h)?,
        None => lo,
    };
    (hi >= lo).then(|| (lo, hi, family.to_string()))
}

/// Parse `U+AAAA[-U+BBBB]=U+XXXX` or `=literal` (Ghostty
/// `clipboard-codepoint-map`): the replacement is a single
/// codepoint when written `U+XXXX`, else verbatim text.
pub(super) fn parse_clipboard_codepoint_map(value: &str) -> Option<(u32, u32, String)> {
    let (range, to) = value.split_once('=')?;
    let hex =
        |s: &str| -> Option<u32> { u32::from_str_radix(s.trim().strip_prefix("U+")?, 16).ok() };
    let mut parts = range.splitn(2, '-');
    let lo = hex(parts.next()?)?;
    let hi = match parts.next() {
        Some(h) => hex(h)?,
        None => lo,
    };
    let to = to.trim();
    if to.is_empty() || hi < lo {
        return None;
    }
    let repl = match to.strip_prefix("U+") {
        Some(h) => char::from_u32(u32::from_str_radix(h, 16).ok()?)?.to_string(),
        None => to.to_string(),
    };
    Some((lo, hi, repl))
}

/// Every action name the `keybind` parser accepts — printed by
/// `+list-actions`. Parameterized forms show their argument shape.
pub const ACTION_NAMES: &[&str] = &[
    "ignore",
    "copy_to_clipboard",
    "copy_url_to_clipboard",
    "copy_title_to_clipboard",
    "new_tab",
    "close_tab",
    "close_surface",
    "new_window",
    "next_tab",
    "previous_tab",
    "goto_tab:<n>",
    "move_tab:<±n>",
    "increase_font_size[:pt]",
    "decrease_font_size[:pt]",
    "set_font_size:<pt>",
    "reset_font_size",
    "clear_scrollback",
    "clear_screen",
    "reset",
    "start_search",
    "end_search",
    "search_selection",
    "search:<text>",
    "navigate_search:<next|previous>",
    "search",
    "jump_to_prompt:<±n>",
    "select_all",
    "start_selection",
    "last_tab",
    "close_window",
    "close_all_tabs",
    "close_other_tabs",
    "toggle_tab_bar",
    "scroll_to_top",
    "scroll_to_bottom",
    "scroll_page_up",
    "scroll_page_down",
    "scroll_page_lines:<±n>",
    "scroll_page_fractional:<±f>",
    "url_hints",
    "copy_last_output",
    "open_scrollback_editor",
    "reload_config",
    "write_screen_file[:open|copy|paste]",
    "write_scrollback_file[:open|copy|paste]",
    "write_selection_file[:open|copy|paste]",
    "write_last_output_file[:open|copy|paste]",
    "open_config",
    "scroll_to_selection",
    "clear_selection",
    "text:\"…\"",
    "csi:\"…\"",
    "esc:\"…\"",
    "scroll_to_fraction:<0-1>",
    "scroll_to_row:<n>",
    "paste_from_clipboard",
    "paste_from_selection",
    "prompt_surface_title",
    "prompt_tab_title",
    "set_surface_title:<text>",
    "set_tab_title:<text>",
    "inspector[:toggle|show|hide]",
    "toggle_mouse_visibility",
    "adjust_selection:<left|right|up|down|home|end|page_up|page_down|escape>",
    "quit",
    "toggle_fullscreen",
    "toggle_maximize",
    "toggle_window_float_on_top",
    "toggle_window_decorations",
    "toggle_background_opacity",
    "toggle_command_palette",
    "settings",
    "new_split:<right|down|left|up|auto>",
    "goto_split:<left|right|up|down|previous|next|top|bottom>",
    "resize_split:<left|right|up|down>[,px]",
    "goto_split:<previous|next>  (pane focus cycle)",
    "toggle_split_zoom",
    "equalize_splits",
    "sequence:<a,b,…>  (run every action on one chord)",
    "undo",
    "redo",
    "toggle_mark",
    "jump_to_mark:<previous|next>",
    "cursor_key:<up|down|left|right|home|end|page_up|page_down>",
    "hide_all_windows",
    "move_tab_to_new_window",
    "prompt_window_title",
    "set_window_title:<text>",
    "toggle_mouse_reporting",
    "toggle_readonly",
    "cancel",
    "open_url",
    "next_split",
    "previous_split",
    "<table>/<trigger>=<action>  (key table binds)",
    "activate_key_table:<name>",
    "activate_key_table_once:<name>",
    "deactivate_key_table",
    "deactivate_all_key_tables",
    "none | unbind  (disable a chord; unbound keys reach the pty)",
];

/// Ghostty `command`/`initial-command` value → argv: `direct:` splits
/// verbatim argv, `shell:` or a bare value goes through `sh -c`
/// (the reference's `Command` union — bare values are shell-expanded).
pub(super) fn parse_command(value: &str) -> Option<Vec<String>> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    if let Some(rest) = v.strip_prefix("direct:") {
        let argv: Vec<String> = rest.split_whitespace().map(String::from).collect();
        return (!argv.is_empty()).then_some(argv);
    }
    let script = v.strip_prefix("shell:").map(str::trim).unwrap_or(v);
    Some(vec!["/bin/sh".into(), "-c".into(), script.to_string()])
}

/// `1h30m`-style compound duration → milliseconds (Ghostty `Duration`
/// — every number+unit pair adds in; sub-ms units round to 0).
pub(super) fn parse_duration_ms(value: &str) -> Option<u64> {
    let mut rest = value.trim();
    // Bare `0` reads naturally for "disabled" (`undo-timeout = 0`).
    if rest == "0" {
        return Some(0);
    }
    let mut total: u64 = 0;
    let mut seen = false;
    while !rest.is_empty() {
        let dlen = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if dlen == 0 {
            return None;
        }
        let n: u64 = rest[..dlen].parse().ok()?;
        let after_num = &rest[dlen..];
        let ulen = after_num
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(after_num.len());
        let ms_per = match after_num[..ulen].trim() {
            "y" => 365 * 86_400_000u64,
            "w" => 7 * 86_400_000u64,
            "d" => 86_400_000u64,
            "h" => 3_600_000,
            "m" => 60_000,
            "s" => 1_000,
            "ms" => 1,
            "us" | "µs" | "ns" => 0,
            _ => return None,
        };
        total = total.saturating_add(n.saturating_mul(ms_per));
        seen = true;
        rest = after_num[ulen..].trim_start();
    }
    seen.then_some(total)
}

pub(super) fn bool_value(value: &str, line: usize, errors: &mut Vec<String>) -> bool {
    match value.to_ascii_lowercase().as_str() {
        "true" | "on" => true,
        "false" | "off" => false,
        _ => {
            errors.push(format!("line {}: bad boolean {value:?}", line + 1));
            false
        }
    }
}

/// Split an entry value on top-level commas — a double-quoted span may
/// hold a comma (`action:text:"a,b"`) and backslash escapes.
pub(super) fn split_entry_fields(s: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut esc = false;
    for (i, c) in s.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' if quoted => esc = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                fields.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    fields.push(&s[start..]);
    fields
}

/// Parse `title:T, description:D, action:A` — Ghostty's
/// `command-palette-entry` fields; `title` and `action` are required.
/// Each value passes through `parse_payload`, so a quoted value may
/// carry escapes and commas.
pub(super) fn parse_palette_entry(value: &str) -> Result<PaletteEntryCfg, String> {
    let mut title = None;
    let mut description = String::new();
    let mut action = None;
    for field in split_entry_fields(value) {
        let Some((k, v)) = field.split_once(':') else {
            return Err(format!(
                "bad command-palette-entry field {field:?} (want name:value)"
            ));
        };
        let v = parse_payload(v.trim())?;
        match k.trim() {
            "title" => title = Some(v),
            "description" => description = v,
            "action" => action = Some(v),
            other => {
                return Err(format!("unknown command-palette-entry field {other:?}"));
            }
        }
    }
    Ok(PaletteEntryCfg {
        title: title.ok_or("command-palette-entry needs title:")?,
        description,
        action: action.ok_or("command-palette-entry needs action:")?,
    })
}
