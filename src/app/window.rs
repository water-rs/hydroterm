use super::*;

/// Platform-appropriate window style when `window-decoration = true`:
/// macOS uses `FullSizeContentView` so the transparent titlebar blends
/// seamlessly into the terminal background instead of drawing an opaque
/// contrasting bar above it; other platforms use standard `Titled`.
pub(super) const fn decorated_window_style() -> WindowStyle {
    #[cfg(target_os = "macos")]
    {
        WindowStyle::FullSizeContentView
    }
    #[cfg(not(target_os = "macos"))]
    {
        WindowStyle::Titled
    }
}

pub(super) fn configured_window_background(
    config: &AppConfig,
    palette: &Palette,
    opacity: f32,
) -> WindowBackground {
    if config.background_blur && opacity < 1.0 {
        WindowBackground::Material(Material::UltraThin)
    } else {
        let bg = palette.background;
        WindowBackground::Color(Color::srgb(bg.r, bg.g, bg.b).with_opacity(opacity))
    }
}

/// Strip height for geometry math outside this module (the
/// `vt-window-resize-allowed` content→frame conversion).
pub(crate) fn tab_strip_height() -> f32 {
    TAB_STRIP_HEIGHT
}
/// Load a PNG `window-icon` path into a [`WindowIcon`].
pub(super) fn load_window_icon(
    path: Option<&std::path::Path>,
    config_dir: Option<&std::path::Path>,
) -> Option<WindowIcon> {
    let path = path?;
    let resolved = if path.is_relative()
        && let Some(dir) = config_dir
    {
        dir.join(path)
    } else {
        path.to_path_buf()
    };
    let bytes = match std::fs::read(&resolved) {
        Ok(b) => b,
        Err(err) => {
            log::error!(
                "hydroterm config: window-icon {}: {err}",
                resolved.display()
            );
            return None;
        }
    };
    let (rgba, w, h) = match crate::kitty::decode_png(&bytes) {
        Some(decoded) => decoded,
        None => {
            log::error!(
                "hydroterm config: window-icon {} is not a valid PNG image",
                resolved.display()
            );
            return None;
        }
    };
    match WindowIcon::new(w, h, rgba) {
        Ok(icon) => Some(icon),
        Err(err) => {
            log::error!(
                "hydroterm config: window-icon {}: {err}",
                resolved.display()
            );
            None
        }
    }
}

impl AppState {
    /// Toggle borderless fullscreen on the main window.
    pub fn toggle_fullscreen(&self) {
        let next = match self.window_state.snapshot() {
            WindowState::Fullscreen => WindowState::Normal,
            _ => WindowState::Fullscreen,
        };
        self.window_state.set(next);
    }

    /// `toggle_maximize` — flip between `Maximized` and `Normal` on
    /// the same state binding fullscreen uses (waterui
    /// `WindowState::Maximized`, landed in the #1315 wave).
    pub fn toggle_maximize(&self) {
        let next = match self.window_state.snapshot() {
            WindowState::Maximized => WindowState::Normal,
            _ => WindowState::Maximized,
        };
        self.window_state.set(next);
    }

    /// `toggle_window_float_on_top` — flip the stacking level between
    /// `AlwaysOnTop` and `Normal` (waterui `Window::level`, same wave).
    pub fn toggle_window_float_on_top(&self) {
        let next = match self.window_level.snapshot() {
            WindowLevel::AlwaysOnTop => WindowLevel::Normal,
            _ => WindowLevel::AlwaysOnTop,
        };
        self.window_level.set(next);
    }

    pub fn toggle_window_decorations(&self) {
        let next = match self.window_style.snapshot() {
            WindowStyle::Borderless => decorated_window_style(),
            _ => WindowStyle::Borderless,
        };
        self.window_style.set(next);
        log::info!(?next, "window decorations toggled");
    }

    pub(super) fn update_window_background(&self, config: &AppConfig) {
        let opacity = if self.background_opaque.get() {
            1.0
        } else {
            config.background_opacity
        };
        self.background_opacity.set(opacity);
        let palette = self.palette.borrow();
        self.window_background
            .set(configured_window_background(config, &palette, opacity));
        self.chrome
            .set(ChromePalette::from_palette(&palette, config, opacity));
    }

    pub fn toggle_background_opacity(&self) {
        let config = self.cfg.borrow();
        if config.config.background_opacity >= 1.0 {
            return;
        }
        self.background_opaque.set(!self.background_opaque.get());
        self.update_window_background(&config.config);
        log::info!(
            opacity = self.background_opacity.snapshot(),
            "window background opacity toggled"
        );
        for session in self.sessions.borrow().iter() {
            session.terminal.proxy.request_frame();
        }
    }

    /// The drop-down's own session set — created once, kept across
    /// show/hide cycles so the shell + scrollback persist.
    pub(super) fn quick_app(&self) -> Rc<AppState> {
        if let Some(app) = self.quick_app.borrow().as_ref() {
            return app.clone();
        }
        let app = AppState::new_inner(
            Some(self.cfg.borrow().path.clone()),
            None,
            true,
            self.instance.clone(),
            Some((self.quick_state.clone(), self.quick_frame.clone())),
        );
        app.is_quick.set(true);
        let app = Rc::new(app);
        *self.quick_app.borrow_mut() = Some(app.clone());
        app
    }

    /// True for the drop-down window's own AppState — its surfaces check
    /// this for `quick-terminal-autohide` on Focus(false).
    pub fn is_quick_app(&self) -> bool {
        self.is_quick.get()
    }

    /// Flip the drop-down window open/closed (`GlobalShortcut` F12 or action).
    pub fn toggle_quick(&self) {
        if self.is_quick.get() {
            return;
        }
        match self.quick_state.snapshot() {
            WindowState::Closed => {
                let app = self.quick_app();
                if app.tabs.is_empty() {
                    app.open_first_tab();
                }
                self.quick_state.set(WindowState::Normal);
            }
            _ => self.close_quick(),
        }
    }

    /// Build the single-instance quick-terminal window declared directly on
    /// [`waterui::app::App::window`] and driven by `self.quick_state`.
    pub fn quick_window(&self) -> Window<WindowContent<AppWindowRoot>> {
        let app = self.quick_app();
        let title = app.window_title.clone();
        let level = app.window_level.clone();
        let attention = app.attention.clone();
        let style = app.window_style.clone();
        let background = app.window_background.clone();
        let icon = self.window_icon.clone();
        let frame_binding = binding(Rect::new(Point::zero(), Size::new(800.0, 360.0)));
        *self.quick_frame.borrow_mut() = Some(frame_binding.clone());
        let (vsync, cs) = self.config(|c| (c.window_vsync, c.window_colorspace));
        let mut w = Window::new(
            title,
            AppWindowRoot {
                state: (*app).clone(),
            },
        )
        .state(&self.quick_state)
        .frame(&frame_binding)
        .style(style)
        .resizable(false)
        .background(background)
        .level(level)
        .attention(&attention)
        .icon(icon)
        .present_mode(if vsync {
            PresentMode::DisplaySynchronized
        } else {
            PresentMode::Unsynchronized
        })
        .color_space(WindowColorSpace::Preferred(match cs {
            WindowColorspace::Srgb => WindowColorRange::Standard,
            WindowColorspace::DisplayP3 => WindowColorRange::WideGamut,
        }));
        if let Some(cls) = self.config(|c| c.app_class.clone()) {
            w = w.app_id(Str::from(cls));
        }
        if let Some(inst) = self.config(|c| c.x11_instance_name.clone()) {
            w = w.instance_name(Str::from(inst));
        }
        let selector = match self.config(|c| c.quick_terminal_screen) {
            crate::config::QuickTerminalScreen::Main => MonitorSelector::Focused,
            crate::config::QuickTerminalScreen::Mouse => MonitorSelector::Pointer,
            crate::config::QuickTerminalScreen::MacosMenuBar => MonitorSelector::Primary,
        };
        let w = w.activation(
            match self.config(|c| c.quick_terminal_keyboard_interactivity) {
                crate::config::QuickTerminalKeyboardInteractivity::None => Activation::Never,
                crate::config::QuickTerminalKeyboardInteractivity::OnDemand => Activation::OnClick,
                crate::config::QuickTerminalKeyboardInteractivity::Exclusive => Activation::OnShow,
            },
        );
        let shell = self.clone();
        w.placement(selector, move |monitor| {
            use crate::config::{QuickTermPosition as P, QuickTermSize as S};
            *shell.quick_monitor.borrow_mut() = Some(monitor.clone());
            let frame = monitor.visible_frame();
            let (fx, fy) = (f64::from(frame.origin().x), f64::from(frame.origin().y));
            let (sw, sh) = (
                f64::from(frame.size().width),
                f64::from(frame.size().height),
            );
            let size = shell.config(|c| c.quick_terminal_size);
            let axis = |v: Option<S>, full: f64| match v {
                Some(S::Percent(p)) => full * p / 100.0,
                Some(S::Px(px)) => px,
                None => full,
            };
            let pos = shell.config(|c| c.quick_terminal_position);
            let (x, y, w_px, h_px) = match pos {
                P::Top => {
                    let h = size.map_or(sh * 0.45, |(a, _)| axis(Some(a), sh));
                    let w = size.and_then(|(_, b)| b).map_or(sw, |b| axis(Some(b), sw));
                    ((sw - w) / 2.0, 0.0, w, h)
                }
                P::Bottom => {
                    let h = size.map_or(sh * 0.45, |(a, _)| axis(Some(a), sh));
                    let w = size.and_then(|(_, b)| b).map_or(sw, |b| axis(Some(b), sw));
                    ((sw - w) / 2.0, sh - h, w, h)
                }
                P::Left => {
                    let w = size.map_or(sw * 0.40, |(a, _)| axis(Some(a), sw));
                    let h = size.and_then(|(_, b)| b).map_or(sh, |b| axis(Some(b), sh));
                    (0.0, (sh - h) / 2.0, w, h)
                }
                P::Right => {
                    let w = size.map_or(sw * 0.40, |(a, _)| axis(Some(a), sw));
                    let h = size.and_then(|(_, b)| b).map_or(sh, |b| axis(Some(b), sh));
                    (sw - w, (sh - h) / 2.0, w, h)
                }
                P::Center => {
                    let landscape = sw >= sh;
                    let (a, b) = size.unwrap_or((S::Percent(70.0), Some(S::Percent(70.0))));
                    let primary = axis(Some(a), if landscape { sh } else { sw });
                    let (w, h) = if landscape {
                        (axis(b.or(Some(S::Percent(70.0))), sw), primary)
                    } else {
                        (primary, axis(b.or(Some(S::Percent(70.0))), sh))
                    };
                    ((sw - w) / 2.0, (sh - h) / 2.0, w, h)
                }
            };
            let dock = Rect::new(
                Point::new((fx + x) as f32, (fy + y) as f32),
                Size::new(w_px as f32, h_px as f32),
            );
            *shell.quick_frame.borrow_mut() = Some(frame_binding.clone());
            let secs = shell.config(|c| c.quick_terminal_animation_duration);
            if secs > 0.0
                && let Some(off) = dock_offscreen(pos, dock, monitor.frame())
            {
                frame_binding.set(off);
                animate_frame(&frame_binding, off, dock, secs, None);
            }
            dock
        })
    }

    /// `quick-terminal-animation-duration` close path: slide the
    /// drop-down back off its dock edge, then unmap (`quick_state`
    /// Closed). Falls back to an instant close when the frame binding
    /// is unknown or the duration is 0. Called by `toggle_quick` and
    /// `quick-terminal-autohide`.
    pub fn close_quick(&self) {
        let Some(frame) = self.quick_frame.borrow().clone() else {
            self.quick_state.set(WindowState::Closed);
            return;
        };
        let secs = self.config(|c| c.quick_terminal_animation_duration);
        let cur = frame.snapshot();
        let pos = self.config(|c| c.quick_terminal_position);
        let off = self
            .quick_monitor
            .borrow()
            .as_ref()
            .and_then(|monitor| dock_offscreen(pos, cur, monitor.frame()));
        match off.filter(|_| secs > 0.0) {
            Some(off) => {
                let state = self.quick_state.clone();
                animate_frame(&frame, cur, off, secs, Some(state));
            }
            None => self.quick_state.set(WindowState::Closed),
        }
    }

    /// Build and configure a standard `hydroterm` OS window (`main`,
    /// `new_window`, or `detach_tab_to_window`) with launch geometry,
    /// `present_mode`, `color_space`, `icon`, and `on_close_request`.
    pub fn build_terminal_window(state: &AppState) -> Window<WindowContent<AppWindowRoot>> {
        let frame_binding = binding(Rect::new(Point::zero(), Size::new(800.0, 600.0)));
        Self::apply_launch_geometry(state, &frame_binding);
        *state.window_frame.borrow_mut() = Some(frame_binding.clone());
        let (vsync, cs, step_resize, app_class, inst_name) = state.config(|c| {
            (
                c.window_vsync,
                c.window_colorspace,
                c.window_step_resize,
                c.app_class.clone(),
                c.x11_instance_name.clone(),
            )
        });
        let close_state = state.clone();
        let mut window = Window::new(
            state.window_title.clone(),
            AppWindowRoot {
                state: state.clone(),
            },
        )
        .state(&state.window_state)
        .frame(&frame_binding)
        .style(state.window_style.clone())
        .level(state.window_level.clone())
        .background(state.window_background.clone())
        .attention(&state.attention)
        .icon(state.window_icon.clone())
        .present_mode(if vsync {
            PresentMode::DisplaySynchronized
        } else {
            PresentMode::Unsynchronized
        })
        .color_space(WindowColorSpace::Preferred(match cs {
            WindowColorspace::Srgb => WindowColorRange::Standard,
            WindowColorspace::DisplayP3 => WindowColorRange::WideGamut,
        }))
        .on_close_request(move || {
            let close_state = close_state.clone();
            async move { close_state.confirm_window_close_request().await }
        });
        if step_resize {
            window = window.resize_increments(state.cell_size.clone());
        }
        if let Some(cls) = app_class {
            window = window.app_id(Str::from(cls));
        }
        if let Some(inst) = inst_name {
            window = window.instance_name(Str::from(inst));
        }
        window
    }

    pub(crate) fn apply_launch_geometry(state: &AppState, frame_binding: &Binding<Rect>) {
        let rect = if state.config(|c| c.window_save_state) {
            load_window_state()
        } else {
            None
        };
        if let Some(rect) = rect {
            frame_binding.set(rect);
        } else {
            let (w, h) = state.config(|c| (c.window_width, c.window_height));
            if w > 0.0 || h > 0.0 {
                let frame = frame_binding.snapshot();
                let size = *frame.size();
                frame_binding.set(Rect::new(
                    frame.origin(),
                    Size::new(
                        if w > 0.0 { w } else { size.width },
                        if h > 0.0 { h } else { size.height },
                    ),
                ));
            }
            let (wx, wy) = state.config(|c| (c.window_x, c.window_y));
            if wx.is_some() || wy.is_some() {
                let frame = frame_binding.snapshot();
                let origin = frame.origin();
                frame_binding.set(Rect::new(
                    Point::new(wx.unwrap_or(origin.x), wy.unwrap_or(origin.y)),
                    *frame.size(),
                ));
            }
        }
    }

    /// Spawn a whole new OS window with a fresh session set through the
    /// instance's [`WindowManager`].
    pub fn new_window(&self) {
        let state = AppState::new_inner(
            Some(self.cfg.borrow().path.clone()),
            None,
            false,
            self.instance.clone(),
            None,
        );
        if self.config(|c| c.inherit_working_directory)
            && let Some(cwd) = self
                .focused_session()
                .and_then(|s| s.cwd.lock().unwrap().clone())
        {
            state.cfg.borrow_mut().config.working_directory = Some(cwd);
        }
        state.open_first_tab();
        let window = Self::build_terminal_window(&state);
        if state.config(|c| c.window_fullscreen) {
            state.window_state.set(WindowState::Fullscreen);
        }
        window.show(&self.instance.window_manager);
    }

    /// `move_tab_to_new_window` — detach the tab owning `session_id`
    /// into a new OS window (keybind spelling of drag tear-off).
    pub fn detach_session_tab(&self, session_id: u64) {
        let tab = self.session_tab.lock().unwrap().get(&session_id).copied();
        if let Some(tab_id) = tab {
            self.detach_tab_to_window(tab_id);
        }
    }

    /// Tab tear-off (Ghostty drag-out): move a live tab — its sessions
    /// keep running — into a brand-new window via [`WindowManager`].
    pub fn detach_tab_to_window(&self, tab_id: u64) {
        if self.tabs.len() <= 1 {
            return;
        }
        let tabs = self.tabs.snapshot();
        let Some(pos) = tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let tab = tabs[pos].clone();
        let leaves = tab.tree.snapshot().leaves();
        let focused = tab.focused.snapshot();
        {
            let mut map = self.session_tab.lock().unwrap();
            for sid in &leaves {
                map.remove(sid);
            }
        }
        let _ = self.tabs.clone().remove(pos);
        self.tab_count.set(self.tabs.len());
        if self.selected.snapshot() == tab_id
            && let Some(next) = self.tabs.iter().next()
        {
            self.selected.set(next.id);
        }
        let state = AppState::new_inner(
            Some(self.cfg.borrow().path.clone()),
            None,
            false,
            self.instance.clone(),
            None,
        );
        {
            let mut sessions = self.sessions.borrow_mut();
            let mut map = state.session_tab.lock().unwrap();
            let mut moved = Vec::new();
            for sid in &leaves {
                if let Some(i) = sessions.iter().position(|s| s.id == *sid) {
                    moved.push(sessions.remove(i));
                    map.insert(*sid, tab.id);
                }
            }
            state.sessions.borrow_mut().extend(moved.iter().cloned());
        }
        let mut id_floor = tab.id;
        for s in state.sessions.borrow().iter() {
            id_floor = id_floor.max(s.id);
        }
        state.next_id.fetch_max(id_floor + 1, Ordering::Relaxed);
        state.tabs.clone().push(tab);
        state.tab_count.set(state.tabs.len());
        state.selected.set(tab_id);
        state.focus_owner.set(Some((tab_id, focused)));
        state.bell_title(focused);
        let window = Self::build_terminal_window(&state);
        window.show(&self.instance.window_manager);
    }
}

/// The rect `dock` slides out of on a drop-down close: fully off-screen
/// along the docked edge (`quick-terminal-position`). `None` for
/// `Center` — it mounts/unmounts instantly (no edge to slide along).
pub(super) fn dock_offscreen(
    pos: crate::config::QuickTermPosition,
    dock: Rect,
    monitor_frame: Rect,
) -> Option<Rect> {
    use crate::config::QuickTermPosition as P;
    let o = dock.origin();
    let s = dock.size();
    // Off-screen means past the resolved monitor's edge — with several
    // monitors the visible edge is that monitor's own frame, not (0, 0).
    let fo = monitor_frame.origin();
    let fs = monitor_frame.size();
    let off = match pos {
        P::Top => Point::new(o.x, fo.y - s.height),
        P::Bottom => Point::new(o.x, fo.y + fs.height),
        P::Left => Point::new(fo.x - s.width, o.y),
        P::Right => Point::new(fo.x + fs.width, o.y),
        P::Center => return None,
    };
    Some(Rect::new(off, *s))
}

/// Ease-out lerp of a `Window.frame` binding over `secs` at ~60fps, then
/// (close path) flip `end_state` to Closed. Runs on the UI executor —
/// `sleep` ticks the animation, no frame clock is needed.
pub(super) fn animate_frame(
    frame: &Binding<Rect>,
    from: Rect,
    to: Rect,
    secs: f32,
    end_state: Option<Binding<WindowState>>,
) {
    let frame = frame.clone();
    spawn_local(async move {
        let steps = (secs * 60.0).ceil().max(1.0) as i32;
        let (fo, fe) = (from.origin(), to.origin());
        let (fs, ts) = (*from.size(), *to.size());
        for i in 1..=steps {
            sleep(std::time::Duration::from_secs_f32(secs / steps as f32)).await;
            let t = i as f32 / steps as f32;
            let e = 1.0 - (1.0 - t).powi(3); // ease-out cubic
            frame.set(Rect::new(
                Point::new(fo.x + (fe.x - fo.x) * e, fo.y + (fe.y - fo.y) * e),
                Size::new(
                    fs.width + (ts.width - fs.width) * e,
                    fs.height + (ts.height - fs.height) * e,
                ),
            ));
        }
        frame.set(to);
        if let Some(state) = end_state {
            state.set(WindowState::Closed);
        }
    })
    // The returned handle cancels the task on drop; `detach` lets the
    // animation run to completion (fire-and-forget, like the global-hotkey
    // drains).
    .detach();
}

/// `~/.config/hydroterm/window-state` — sibling of the config file,
/// `x y w h` in points on one line.
pub(super) fn window_state_path() -> std::path::PathBuf {
    crate::config::default_path()
        .parent()
        .map(|d| d.join("window-state"))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp/hydroterm-window-state"))
}

/// Read a persisted window frame; anything malformed yields `None`.
pub fn load_window_state() -> Option<Rect> {
    let text = std::fs::read_to_string(window_state_path()).ok()?;
    let mut it = text.split_whitespace().map(|t| t.parse::<f32>().ok());
    let (x, y, w, h) = (it.next()??, it.next()??, it.next()??, it.next()??);
    (w >= 100.0 && h >= 100.0).then(|| Rect::new(Point::new(x, y), Size::new(w, h)))
}

pub(super) fn save_window_state(frame: Rect) {
    let path = window_state_path();
    let o = frame.origin();
    let s = frame.size();
    let _ = std::fs::write(path, format!("{} {} {} {}\n", o.x, o.y, s.width, s.height));
}

/// The geometry pair `quick_terminal` snapshots at spawn.
pub(super) type QuickGeo = (
    crate::config::QuickTermPosition,
    Option<(
        crate::config::QuickTermSize,
        Option<crate::config::QuickTermSize>,
    )>,
);
