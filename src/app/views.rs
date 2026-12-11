use super::*;
use waterui_core::handler::ViewBuilder;

/// One terminal pane: the `SceneView` running `TermSurface` plus the
/// search bar sibling above it. A `View` impl (not free-standing view code)
/// because the host-shared font collection lives in the environment — grabbing it
/// in `body` is what math/chart do, and it lets a pane that outlives a
/// subtree rebuild keep the same collection handle.
pub(super) struct PaneLeaf {
    pub(super) session: Rc<Session>,
    pub(super) state: AppState,
    /// The owning tab's id and its focused-pane record — `.focused` on
    /// the surface reads `AppState::focus_owner`, the dim compares this.
    pub(super) tab_id: u64,
    pub(super) focused: Binding<u64>,
}

impl View for PaneLeaf {
    fn body(self, env: &Environment) -> impl View {
        let font_collection = FontCollection::from_env(env);
        let menu_enabled = self.session.context_menu_enabled.clone();
        // `right-click-action = context-menu` — the pane's `.context_menu`
        // item list collapses to empty while the program reports mouse
        // input (a secondary click is program input under DECSET
        // 1000/1002/1006). Built outside `assemble` so the `when` below
        // can attach the modifier on the menu branch — the zstack isn't
        // Clone, so the attach wraps the branch's returned AnyView.
        let reporting = self.session.mouse_reporting.clone();
        let menu_ctx = self.session.menu_ctx.clone();
        let menu_state = self.state.clone();
        // Clipboard liveness for the Paste row is checked when the menu
        // items evaluate (menu open), not on pointer moves.
        let menu_clip = waterkit_clipboard::Clipboard::new()
            .inspect_err(|err| log::warn!(%err, "clipboard unavailable: Paste stays disabled"))
            .ok();
        let menu = zip(zip(reporting, menu_enabled.clone()), menu_ctx)
            .map(move |((reporting, menu_enabled), ctx)| -> Vec<MenuItem> {
                if reporting || !menu_enabled {
                    Vec::new()
                } else {
                    let mut items: Vec<MenuItem> = Vec::new();
                    // Link rows appear only when the secondary click landed
                    // on a link — the pane stashes the URL at press time.
                    if let Some(url) = ctx
                        .url
                        .as_ref()
                        .map(Str::to_string)
                        .filter(|s| !s.is_empty())
                    {
                        items.push({
                            let open = url.clone();
                            "Open Link"
                                .action(move |s: PaneSession| {
                                    s.push_action(TermAction::OpenUrl(open.clone()))
                                })
                                .subtitle(url.clone())
                                .into()
                        });
                        items.push(
                            "Copy Link"
                                .action(|s: PaneSession| {
                                    s.push_action(TermAction::CopyUrlToClipboard)
                                })
                                .into(),
                        );
                        items.push(MenuItem::Divider);
                    }
                    macro_rules! item_sc {
                        ($cmd:expr, $act:expr) => {
                            match menu_shortcut(&menu_state, &$act) {
                                Some(sc) => $cmd.shortcut(sc).into(),
                                None => $cmd.into(),
                            }
                        };
                    }
                    items.extend([
                        item_sc!(
                            "Copy"
                                .action(|s: PaneSession| s.push_action(TermAction::Copy))
                                .disabled(!ctx.sel),
                            TermAction::Copy
                        ),
                        item_sc!(
                            "Paste"
                                .action(|s: PaneSession| s.push_action(TermAction::Paste))
                                .disabled(!menu_clip.as_ref().is_some_and(|c| {
                                    c.has_text()
                                        .inspect_err(|err| {
                                            log::warn!(%err, "clipboard query failed: Paste disabled");
                                        })
                                        .unwrap_or(false)
                                })),
                            TermAction::Paste
                        ),
                        item_sc!(
                            "Select All"
                                .action(|s: PaneSession| s.push_action(TermAction::SelectAll)),
                            TermAction::SelectAll
                        ),
                        item_sc!(
                            "Clear"
                                .action(|s: PaneSession| s.push_action(TermAction::ClearScrollback)),
                            TermAction::ClearScrollback
                        ),
                        item_sc!(
                            "Search".action(|s: PaneSession| s.push_action(TermAction::Search)),
                            TermAction::Search
                        ),
                    ]);
                    items
                }
            })
            .computed();
        let session_state = PaneSession(self.session.clone());
        let assemble = std::rc::Rc::new(move || -> AnyView {
            let query = self.session.search_query.clone();
            let status = self.session.search_status.clone();
            let open = self.session.search_open.clone();
            let tab_id = self.tab_id;
            let shader_cfg = self.state.shader_cfg.clone();
            let surf_session = self.session.clone();
            let surf_state = self.state.clone();
            let surf_fonts = font_collection.clone();
            let surface = watch(shader_cfg, move |(shader_paths, shader_anim)| {
                let term_surface = TermSurface::new(
                    surf_session.clone(),
                    surf_state.clone(),
                    surf_state.palette.clone(),
                    surf_fonts.clone(),
                );
                let (canvas, hover_cursor, install_wake) = term_surface.into_canvas();
                let canvas = canvas
                    .on_appear(install_wake)
                    .focused(&surf_state.focus_owner, (tab_id, surf_session.id))
                    .cursor(hover_cursor)
                    .drop_destination(move |files: Files, session: PaneSession| {
                        session.push_action(TermAction::DropFiles(
                            files.urls().iter().map(|url| url.to_string()).collect(),
                        ));
                    })
                    .drop_destination(move |text: Str, session: PaneSession| {
                        session.push_action(TermAction::DropText(text.to_string()));
                    })
                    .drop_destination(move |url: Url, session: PaneSession| {
                        session.push_action(TermAction::DropFiles(vec![url.to_string()]));
                    })
                    .drop_destination({
                        let app = surf_state.clone();
                        move |drag: TabDrag, _session: PaneSession| {
                            app.detach_tab_to_window(drag.tab_id);
                        }
                    });
                let config_dir = surf_state
                    .cfg
                    .borrow()
                    .path
                    .parent()
                    .map(std::path::Path::to_path_buf);
                wrap_with_custom_shaders(
                    canvas,
                    &shader_paths,
                    config_dir.as_deref(),
                    shader_anim,
                    &surf_session.shader,
                )
            });
            let surface = Frame::new(surface);

            let session = PaneSession(self.session.clone());
            // Modal confirmation dialogs (`Dialog::new`) for paste-protection,
            // confirm-close-surface, and OSC 52 `clipboard-read = ask`.
            let paste_open = binding(self.session.pending_paste.snapshot().is_some());
            let paste_msg = self
                .session
                .pending_paste
                .map(|opt| {
                    opt.map(|t| {
                        let lines = t.lines().count();
                        let first: String = t
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(60)
                            .collect();
                        Str::from(format!("{lines} lines starting with: {first}…"))
                    })
                    .unwrap_or_default()
                })
                .computed();
            let close_open = binding(self.session.pending_close.snapshot().is_some());
            let close_title = self
                .session
                .pending_close
                .map(|opt| match opt.map(|(_, scope)| scope) {
                    Some(CloseScope::Quit) => Str::from("Quit hydroterm?"),
                    Some(CloseScope::Window) => Str::from("Close window?"),
                    Some(CloseScope::Tab) => Str::from("Close tab?"),
                    Some(CloseScope::Pane) | None => Str::from("Close terminal?"),
                })
                .computed();
            let close_action_label = self
                .session
                .pending_close
                .map(|opt| match opt.map(|(_, scope)| scope) {
                    Some(CloseScope::Quit) => Str::from("Quit"),
                    _ => Str::from("Close"),
                })
                .computed();
            let close_msg = self
                .session
                .pending_close
                .map(|opt| {
                    opt.map(|(prog, _)| Str::from(format!("{prog} is still running.")))
                        .unwrap_or_default()
                })
                .computed();
            let pending_clip = session.0.pending_clipboard_read.clone();

            let search_focus = session.0.search_field_focus.clone();
            let search_chrome = self.state.chrome.clone();
            let bar = AnyView::new(when(open, move || {
                let bar_bg = Color::from_signal(search_chrome.map(|c| c.bar_bg));
                let bar_border = Color::from_signal(search_chrome.map(|c| c.border));
                let muted_fg = Color::from_signal(search_chrome.map(|c| c.tab_muted_fg));
                vstack((
                    hstack((
                        field("Find in buffer", &query)
                            .focused(&search_focus, ())
                            .on_key_press(|press: KeyPress, s: PaneSession| match press.key() {
                                Key::Named(NamedKey::Enter) => {
                                    s.push_action(TermAction::NavigateSearch(
                                        if press.modifiers().contains(Modifiers::SHIFT) {
                                            -1
                                        } else {
                                            1
                                        },
                                    ));
                                    KeyHandling::Handled
                                }
                                Key::Named(NamedKey::Escape) => {
                                    s.push_action(TermAction::EndSearch);
                                    KeyHandling::Handled
                                }
                                _ => KeyHandling::Ignored,
                            })
                            .max_width(320.0),
                        text(status.clone()).caption().foreground(muted_fg.clone()),
                        Spacer::flexible(),
                        button("\u{2191}")
                            .borderless()
                            .action(|s: PaneSession| s.push_action(TermAction::NavigateSearch(-1)))
                            .a11y_label("Previous match")
                            .tooltip("Previous match (Shift+Enter)"),
                        button("\u{2193}")
                            .borderless()
                            .action(|s: PaneSession| s.push_action(TermAction::NavigateSearch(1)))
                            .a11y_label("Next match")
                            .tooltip("Next match (Enter)"),
                        button("\u{00d7}")
                            .borderless()
                            .action(|s: PaneSession| s.push_action(TermAction::EndSearch))
                            .a11y_label("Close search")
                            .tooltip("Close search (Esc)"),
                    ))
                    .spacing(6.0)
                    .padding_horizontal(10.0)
                    .padding_vertical(4.0)
                    .background(bar_bg)
                    .on_tap(|app: AppState, s: PaneSession| app.refocus(s.0.id)),
                    Frame::new(bar_border).height(1.0).max_width(f32::INFINITY),
                ))
                .spacing(0.0)
            }));

            let session_id = session.0.id;
            let pane_alpha = zip(
                self.focused.equal_to(session_id),
                session.0.unfocused_opacity.clone(),
            )
            .map(|(is_focused, unfocused)| if is_focused { 1.0 } else { unfocused });

            let resize_label = session.0.resize_label.clone();
            let show_resize = resize_label.is_some();
            use crate::config::ResizeOverlayPosition as ROP;
            let chip_anchor = match self.state.config(|c| c.resize_overlay_position) {
                ROP::Center => UnitPoint::CENTER,
                ROP::TopLeft => UnitPoint::TOP_LEADING,
                ROP::TopCenter => UnitPoint::TOP,
                ROP::TopRight => UnitPoint::TOP_TRAILING,
                ROP::BottomLeft => UnitPoint::BOTTOM_LEADING,
                ROP::BottomCenter => UnitPoint::BOTTOM,
                ROP::BottomRight => UnitPoint::BOTTOM_TRAILING,
            };
            let resize_badge = absolute((when(show_resize, move || {
                text(resize_label.unwrap_or_default().computed())
                    .foreground(Foreground)
                    .padding_horizontal(10.0)
                    .padding_vertical(4.0)
                    .background(Surface)
            })
            .padding_with(8.0)
            .position_in(chip_anchor),));

            let link_hover = session.0.link_hover_text.clone();
            let show_link_hover = link_hover.condition(|u| !u.is_empty());
            let link_chip = absolute((when(show_link_hover, move || {
                text(link_hover.computed())
                    .foreground(Foreground)
                    .padding_horizontal(10.0)
                    .padding_vertical(4.0)
                    .background(Surface)
            })
            .padding_with(8.0)
            .position_in(UnitPoint::BOTTOM_LEADING),));

            let title_prompt_open = session.0.title_prompt_open.clone();
            let title_query = session.0.title_query.clone();
            let title_focus = session.0.title_field_focus.clone();
            let title_label = session.0.title_prompt_label.clone();
            let title_prompt = absolute((when(title_prompt_open, move || {
                Card::new(
                    vstack((
                        field(title_label.computed(), &title_query)
                            .on_submit(|app: AppState, s: PaneSession| {
                                let q = s.0.title_query.snapshot();
                                match s.0.title_prompt_target.get() {
                                    TitleTarget::Tab => {
                                        app.set_tab_title(s.0.id, Some(q.to_string()));
                                    }
                                    TitleTarget::Window => {
                                        app.window_title.set(app.title_with_subtitle(&q));
                                    }
                                    TitleTarget::Surface => {
                                        app.set_session_title(s.0.id, q);
                                    }
                                }
                                s.0.title_prompt_open.set(false);
                                s.0.title_field_focus.set(None);
                                app.refocus(s.0.id);
                            })
                            .focused(&title_focus, ())
                            .on_key_press(|press: KeyPress, app: AppState, s: PaneSession| {
                                if matches!(press.key(), Key::Named(NamedKey::Escape)) {
                                    s.0.title_prompt_open.set(false);
                                    s.0.title_field_focus.set(None);
                                    app.refocus(s.0.id);
                                    KeyHandling::Handled
                                } else {
                                    KeyHandling::Ignored
                                }
                            }),
                        text("Enter: rename · Esc: cancel").muted(),
                    ))
                    .spacing(8.0),
                )
                .style(CardStyle::Elevated)
                .padding_with(24.0)
            })
            .position_in(UnitPoint::CENTER),));

            let inspector_open = session.0.inspector_open.clone();
            let inspector_label = session.0.inspector_label.clone();
            let inspector_badge = absolute((when(inspector_open, move || {
                text(inspector_label.computed())
                    .foreground(Foreground)
                    .padding_horizontal(10.0)
                    .padding_vertical(4.0)
                    .background(Surface)
            })
            .padding_vertical(8.0)
            .position_in(UnitPoint::BOTTOM),));

            let abnormal_notice = session.0.abnormal_notice.clone();
            let abnormal_overlay = absolute((when(abnormal_notice.is_some(), move || {
                Card::new(
                    hstack((
                        text(abnormal_notice.unwrap_or_default().computed()),
                        button("Close")
                            .bordered_prominent()
                            .action(|s: PaneSession| s.push_action(TermAction::CloseSurface)),
                    ))
                    .spacing(12.0),
                )
                .style(CardStyle::Elevated)
            })
            .padding_with(16.0)
            .position_in(UnitPoint::BOTTOM),));

            let toast_slot = AnyView::new(Spacer::new(0.0).on_appear(
                |manager: SnackbarManager, s: PaneSession| {
                    *s.0.snackbar.borrow_mut() = Some(manager);
                },
            ));

            let paste_open_sync = paste_open.clone();
            let close_open_sync = close_open.clone();
            let paste_session_cancel = session.clone();
            let paste_session_ok = session.clone();
            let close_session_cancel = session.clone();
            let close_session_ok = session.clone();
            let clip_session_deny = session.clone();
            let clip_session_allow = session.clone();

            let stack = zstack((
                vstack((bar, surface)).spacing(0.0).opacity(pane_alpha),
                resize_badge,
                link_chip,
                title_prompt,
                inspector_badge,
                abnormal_overlay,
                toast_slot,
            ))
            .on_change(&session.0.pending_paste, move |val: Option<Str>| {
                let want = val.is_some();
                if paste_open_sync.snapshot() != want {
                    paste_open_sync.set(want);
                }
            })
            .on_change(
                &session.0.pending_close,
                move |val: Option<(Str, CloseScope)>| {
                    let want = val.is_some();
                    if close_open_sync.snapshot() != want {
                        close_open_sync.set(want);
                    }
                },
            )
            .dialog(
                Dialog::new(&paste_open, "Paste multiple lines?")
                    .message(paste_msg)
                    .action(DialogAction::cancel("Cancel", move || {
                        paste_session_cancel.push_action(TermAction::PasteCancel);
                    }))
                    .action(DialogAction::new("Paste", move || {
                        paste_session_ok.push_action(TermAction::PasteConfirm);
                    })),
            )
            .dialog(
                Dialog::new(&close_open, close_title)
                    .message(close_msg)
                    .action(DialogAction::cancel("Cancel", move |app: AppState| {
                        app.cancel_close_prompt(close_session_cancel.0.id);
                    }))
                    .action(DialogAction::destructive(
                        close_action_label,
                        move |app: AppState| {
                            app.confirm_close(close_session_ok.0.id);
                        },
                    )),
            )
            .dialog(
                Dialog::new(&pending_clip, "Allow clipboard access?")
                    .message("A running program wants to read the system clipboard.")
                    .action(DialogAction::cancel("Deny", move || {
                        clip_session_deny.push_action(TermAction::ClipboardReadDeny);
                    }))
                    .action(DialogAction::new("Allow", move || {
                        clip_session_allow.push_action(TermAction::ClipboardReadConfirm);
                    })),
            );
            AnyView::new(stack.state(&session))
        });
        // `right-click-action`: only `context-menu` attaches the framework
        // modifier — an attached modifier registers a menu target that
        // claims every secondary click (debug builds also mount the
        // inspect item even over an empty item list), so copy / paste /
        // ignore must carry no target at all and let the scene's own
        // Secondary arm handle the button.
        let assemble_menu = assemble.clone();
        let menu_items = menu.clone();
        when(menu_enabled, move || {
            assemble_menu()
                .context_menu(menu_items.clone())
                .state(&session_state)
        })
        .otherwise(move || assemble())
    }
}

/// Render one pane node as WaterUI views.
pub(super) fn pane_view(
    node: &SplitNode,
    focused: &Binding<u64>,
    tab_id: u64,
    state: &AppState,
) -> AnyView {
    match node {
        SplitNode::Leaf(sid) => {
            let session = state.session(*sid);
            match session {
                Some(session) => AnyView::new(PaneLeaf {
                    session,
                    state: state.clone(),
                    tab_id,
                    focused: focused.clone(),
                }),
                None => AnyView::new(text("pane closed")),
            }
        }
        SplitNode::Split {
            dir,
            children,
            sizes,
        } => {
            let k = children.len();
            if sizes.snapshot().len() != k {
                let seeded: Vec<f32> = children
                    .iter()
                    .map(|c| subtree_px(c, state, *dir))
                    .collect();
                if seeded.iter().all(|s| *s > MIN_PANE_PX / 2.0) {
                    sizes.set(seeded);
                }
            }
            let sized = sizes.snapshot().len() == k && sizes.snapshot().iter().all(|s| *s > 0.0);
            let mut views: Vec<AnyView> = Vec::with_capacity(2 * k - 1);
            for (j, child) in children.iter().enumerate() {
                if j > 0 {
                    views.push(AnyView::new(divider_handle(
                        *dir,
                        j,
                        children,
                        sizes,
                        state.clone(),
                    )));
                }
                let framed = when(sized, {
                    let sz = sizes.clone();
                    let extent =
                        sz.map(move |v: Vec<f32>| v.as_slice().get(j).copied().unwrap_or(0.0));
                    let child = child.clone();
                    let foc = focused.clone();
                    let st = state.clone();
                    let d = *dir;
                    move || {
                        let child_view = pane_view(&child, &foc, tab_id, &st);
                        let ext = extent.clone();
                        let frame = Frame::new(child_view);
                        match d {
                            SplitDir::Row => frame.width(ext),
                            SplitDir::Column => frame.height(ext),
                        }
                    }
                })
                .otherwise({
                    let child = child.clone();
                    let foc = focused.clone();
                    let st = state.clone();
                    move || pane_view(&child, &foc, tab_id, &st)
                });
                views.push(AnyView::new(framed));
            }
            match dir {
                SplitDir::Row => {
                    AnyView::new(views.into_iter().collect::<HStack<_>>().spacing(0.0))
                }
                SplitDir::Column => {
                    AnyView::new(views.into_iter().collect::<VStack<_>>().spacing(0.0))
                }
            }
        }
    }
}

/// A 1pt theme-Border line padded to a 7pt grab zone that drags the two
/// panes it separates — `children[j-1]` against `children[j]`.
pub(super) fn divider_handle(
    dir: SplitDir,
    j: usize,
    children: &[SplitNode],
    sizes: &Binding<Vec<f32>>,
    state: AppState,
) -> impl View {
    use waterui::cursor::CursorStyle;
    use waterui::gesture::{DragEvent, DragGesture, GesturePhase};
    use waterui_core::extract::State;

    let left = children[j - 1].clone();
    let right = children[j].clone();
    let grab = Binding::<Option<(f32, f32)>>::default();
    let sizes = sizes.clone();
    let app = state.clone();
    let cursor = match dir {
        SplitDir::Row => CursorStyle::ResizeLeftRight,
        SplitDir::Column => CursorStyle::ResizeUpDown,
    };
    let custom = app.config(|c| c.split_divider_color);
    let handle = match (dir, custom) {
        (SplitDir::Row, Some(c)) => AnyView::new(
            Frame::new(Color::srgb(c.r, c.g, c.b))
                .width(DIVIDER_PX)
                .max_height(f32::INFINITY),
        ),
        (SplitDir::Row, None) => AnyView::new(
            Frame::new(hstack((
                Spacer::flexible(),
                Frame::new(Color::new(Border))
                    .width(1.0)
                    .max_height(f32::INFINITY),
                Spacer::flexible(),
            )))
            .width(DIVIDER_PX)
            .max_height(f32::INFINITY),
        ),
        (SplitDir::Column, Some(c)) => AnyView::new(
            Frame::new(Color::srgb(c.r, c.g, c.b))
                .height(DIVIDER_PX)
                .max_width(f32::INFINITY),
        ),
        (SplitDir::Column, None) => AnyView::new(
            Frame::new(vstack((
                Spacer::flexible(),
                Frame::new(Color::new(Border))
                    .height(1.0)
                    .max_width(f32::INFINITY),
                Spacer::flexible(),
            )))
            .height(DIVIDER_PX)
            .max_width(f32::INFINITY),
        ),
    };
    handle
        .cursor(cursor)
        .gesture(
            DragGesture::new(0.0),
            move |event: DragEvent,
                  State(sizes): State<Binding<Vec<f32>>>,
                  State(grab): State<Binding<Option<(f32, f32)>>>| {
                log::debug!(
                    ?dir,
                    phase = ?event.phase(),
                    t = ?event.translation(),
                    "divider"
                );
                match event.phase() {
                    GesturePhase::Started => {
                        for leaf in left.leaves().into_iter().chain(right.leaves()) {
                            if let Some(s) = app.session(leaf) {
                                let had = s.terminal.term.lock().selection.take().is_some();
                                log::debug!(leaf, had, "divider clears selection");
                            }
                        }
                        grab.set(Some((
                            subtree_px(&left, &app, dir),
                            subtree_px(&right, &app, dir),
                        )));
                    }
                    GesturePhase::Updated => {
                        let Some((l, r)) = grab.snapshot() else {
                            return;
                        };
                        let trans = event.translation();
                        let delta = match dir {
                            SplitDir::Row => trans.x,
                            SplitDir::Column => trans.y,
                        };
                        // Clamp at the smaller pane's minimum: keep the
                        // pair's total constant so neighbours don't shift.
                        let clamped = delta.clamp(MIN_PANE_PX - l, r - MIN_PANE_PX);
                        let mut v = sizes.snapshot();
                        if j < v.len() {
                            v[j - 1] = l + clamped;
                            v[j] = r - clamped;
                            sizes.set(v);
                        }
                    }
                    GesturePhase::Ended | GesturePhase::Cancelled => {
                        grab.set(None);
                    }
                }
            },
        )
        .state(&sizes)
        .state(&grab)
}

/// Root view builder of every `hydroterm` window (`main`, `quick`,
/// `new_window`, and `detach_tab_to_window`), installing `.snackbar_host()`
/// strictly for transient copy/config-reload toasts.
#[derive(Clone)]
pub struct AppWindowRoot {
    pub state: AppState,
}

impl ViewBuilder for AppWindowRoot {
    type Output = Self;

    fn build(&self) -> Self::Output {
        self.clone()
    }
}

impl View for AppWindowRoot {
    fn body(self, env: &Environment) -> impl View {
        self.state
            .instance
            .install_quit_handle(env.get::<Quit>().cloned());
        let mount_state = self.state.clone();
        tabs_view(self.state).snackbar_host().on_appear(move || {
            mount_state.start_quick_listener();
            if mount_state.config(|c| c.window_save_state)
                && let Some(frame) = mount_state.window_frame.borrow().clone()
            {
                let window_state = mount_state.window_state.clone();
                spawn_local(async move {
                    let mut last = Rect::new(Point::new(f32::NAN, f32::NAN), Size::zero());
                    loop {
                        sleep(std::time::Duration::from_millis(500)).await;
                        if window_state.snapshot() == WindowState::Closed {
                            break;
                        }
                        let f = frame.snapshot();
                        if f != last {
                            last = f;
                            save_window_state(f);
                        }
                    }
                })
                .detach();
            }
        })
    }
}

pub(super) fn tab_content(tab: PaneTab, app: AppState) -> impl View {
    watch(tab.zoomed.clone(), {
        let app = app.clone();
        let tree = tab.tree.clone();
        let tab_focused = tab.focused.clone();
        let tab_id = tab.id;
        move |z: Option<u64>| {
            if let Some(z) = z.filter(|z| app.session(*z).is_some()) {
                pane_view(&SplitNode::Leaf(z), &tab_focused, tab_id, &app)
            } else {
                AnyView::new(watch(tree.clone(), {
                    let app = app.clone();
                    let tab_focused = tab_focused.clone();
                    move |node: SplitNode| pane_view(&node, &tab_focused, tab_id, &app)
                }))
            }
        }
    })
}

pub fn tabs_view(state: AppState) -> impl View {
    let palette_overlay = AnyView::new(when(state.palette_open.clone(), {
        let state = state.clone();
        move || palette_view(state.clone())
    }));
    let settings_overlay = AnyView::new(when(state.settings_open.clone(), {
        let state = state.clone();
        move || settings_view(state.clone())
    }));

    let show_strip = zip(
        zip(state.tab_count.clone(), state.tab_bar_min.clone()),
        state.tab_bar_forced.clone(),
    )
    .map(|((count, min), forced)| forced.unwrap_or(count >= min));
    let top_bleed_bg = Color::from_signal(zip(state.chrome.clone(), show_strip.clone()).map(
        |(chrome, shown)| {
            if shown {
                chrome.bar_bg
            } else {
                chrome.titlebar_bg
            }
        },
    ));
    // In `FullSizeContentView` (macOS), the window's top safe-area inset is the
    // transparent native titlebar band (~28pt). Extending a zero-height header
    // strip's background through `EdgeSet::TOP` paints the titlebar band with
    // the exact terminal/tab-bar palette color (including under translucent
    // blur) without double-compositing over the terminal canvas below.
    let titlebar_bleed = Spacer::new(0.0)
        .max_width(f32::INFINITY)
        .background(top_bleed_bg.ignore_safe_area(EdgeSet::TOP));

    let new_tab_hovered = binding(false);
    let strip_bar = when(show_strip, {
        let state = state.clone();
        let new_tab_hovered = new_tab_hovered.clone();
        move || {
            let strip = {
                let app = state.clone();
                HStack::for_each(state.tabs.clone(), move |tab: PaneTab| {
                    let app = app.clone();
                    let tab_id = tab.id;
                    let active = app.selected.equal_to(tab_id);
                    let hovered = binding(false);
                    let label_color = Color::from_signal(
                        zip(active.clone(), app.chrome.clone()).map(|(is_active, chrome)| {
                            if is_active {
                                chrome.tab_fg
                            } else {
                                chrome.tab_muted_fg
                            }
                        }),
                    );
                    let pill_bg = Color::from_signal(
                        zip(zip(active.clone(), hovered.clone()), app.chrome.clone()).map(
                            |((is_active, is_hovered), chrome)| {
                                if is_active {
                                    chrome.tab_active_bg
                                } else if is_hovered {
                                    chrome.tab_hover_bg
                                } else {
                                    Color::srgb(0, 0, 0).with_opacity(0.0)
                                }
                            },
                        ),
                    );
                    let pill_border = Color::from_signal(
                        zip(active.clone(), app.chrome.clone()).map(|(is_active, chrome)| {
                            if is_active {
                                chrome.border
                            } else {
                                Color::srgb(0, 0, 0).with_opacity(0.0)
                            }
                        }),
                    );
                    let accent_color = Color::from_signal(app.chrome.map(|c| c.accent));
                    let close_fg = Color::from_signal(app.chrome.map(|c| c.tab_muted_fg));
                    let show_close = zip(active.clone(), hovered.clone())
                        .map(|(a, h)| if a || h { 1.0_f32 } else { 0.0_f32 });
                    hstack((
                        hstack((
                            when(tab.activity.clone(), {
                                let accent_color = accent_color.clone();
                                move || text("●").caption().foreground(accent_color.clone())
                            }),
                            when(tab.badge.clone(), || text("🔔").caption()),
                            text(tab.title.clone())
                                .font(Font::from(Body).family(app.title_font_family.clone()))
                                .caption()
                                .foreground(label_color),
                        ))
                        .spacing(5.0)
                        .gesture(
                            gesture::TapGesture::new().buttons(
                                gesture::PointerButtons::PRIMARY | gesture::PointerButtons::MIDDLE,
                            ),
                            move |event: gesture::TapEvent, app: AppState| {
                                if event.button() == gesture::PointerButton::Middle {
                                    app.try_close_tab(tab_id);
                                } else {
                                    app.selected.set(tab_id);
                                }
                            },
                        )
                        .a11y_role(AccessibilityRole::Tab)
                        .a11y_label(tab.title.clone())
                        .a11y_state(active.map(|a| AccessibilityState::new().selected(a))),
                        text("×")
                            .caption()
                            .foreground(close_fg)
                            .opacity(show_close)
                            .padding_horizontal(4.0)
                            .padding_vertical(2.0)
                            .a11y_label("Close tab")
                            .a11y_role(AccessibilityRole::Button)
                            .gesture(
                                gesture::TapGesture::new().buttons(
                                    gesture::PointerButtons::PRIMARY
                                        | gesture::PointerButtons::MIDDLE,
                                ),
                                move |_: gesture::TapEvent, app: AppState| {
                                    app.try_close_tab(tab_id)
                                },
                            )
                            .tooltip("Close tab"),
                    ))
                    .spacing(4.0)
                    .padding_horizontal(10.0)
                    .height(TAB_STRIP_HEIGHT - 8.0)
                    .background(RoundedRectangle::new(6.0).fill(pill_bg))
                    .border(pill_border, 1.0)
                    .clip(RoundedRectangle::new(6.0))
                    .padding_vertical(4.0)
                    .state(&hovered)
                    .on_hover_enter(|State(h): State<Binding<bool>>| h.set(true))
                    .on_hover_exit(|State(h): State<Binding<bool>>| h.set(false))
                    .draggable(TabDrag { tab_id })
                    .drop_destination(move |drag: TabDrag, app: AppState| {
                        app.move_tab_before(drag.tab_id, tab_id);
                    })
                    .gesture(
                        gesture::TapGesture::new().buttons(gesture::PointerButtons::MIDDLE),
                        move |_: gesture::TapEvent, app: AppState| app.try_close_tab(tab_id),
                    )
                })
                .spacing(4.0)
            };
            let new_tab_bg = Color::from_signal(
                zip(new_tab_hovered.clone(), state.chrome.clone()).map(|(h, chrome)| {
                    if h {
                        chrome.tab_hover_bg
                    } else {
                        Color::srgb(0, 0, 0).with_opacity(0.0)
                    }
                }),
            );
            let new_tab_fg = Color::from_signal(state.chrome.map(|c| c.tab_muted_fg));
            let bar_bg = Color::from_signal(state.chrome.map(|c| c.bar_bg));
            let bar_border = Color::from_signal(state.chrome.map(|c| c.border));
            vstack((
                hstack((
                    strip.a11y_role(AccessibilityRole::TabList),
                    text("+")
                        .foreground(new_tab_fg)
                        .size(24.0, 24.0)
                        .background(RoundedRectangle::new(6.0).fill(new_tab_bg))
                        .state(&new_tab_hovered)
                        .on_hover_enter(|State(h): State<Binding<bool>>| h.set(true))
                        .on_hover_exit(|State(h): State<Binding<bool>>| h.set(false))
                        .a11y_label("New tab")
                        .a11y_role(AccessibilityRole::Button)
                        .on_tap(|app: AppState| _ = app.new_tab())
                        .tooltip("New tab"),
                    Spacer::flexible(),
                ))
                .spacing(6.0)
                .padding_horizontal(8.0)
                .height(TAB_STRIP_HEIGHT)
                .background(bar_bg),
                Frame::new(bar_border).height(1.0).max_width(f32::INFINITY),
            ))
            .spacing(0.0)
        }
    });

    let content = {
        let app = state.clone();
        Frame::new(ZStack::for_each(state.tabs.clone(), move |tab: PaneTab| {
            let app = app.clone();
            tab_content(tab.clone(), app.clone()).visible(app.selected.equal_to(tab.id))
        }))
        .max_width(f32::INFINITY)
        .max_height(f32::INFINITY)
    };

    zstack((
        vstack((titlebar_bleed, strip_bar, content))
            .spacing(0.0)
            .leading(),
        palette_overlay,
        settings_overlay,
    ))
    .on_key_press(|press: KeyPress, app: AppState| app.dispatch_bind_press(&press))
    // `Window::state` write-back — the runner writes `Closed` on
    // `CloseRequested`; under `StayResident` the
    // `quit-after-last-window-closed` semantics run app-side
    // (`on_window_state_change`), and the first non-`Closed` state
    // marks that a real window was shown for `initial-window = false`.
    .on_change(&state.window_state, {
        let app = state.clone();
        move |_: WindowState| app.on_window_state_change()
    })
    // Tab switch → grant embedded focus to that tab's remembered pane;
    // also track the previously-selected tab for `last_tab`.
    .on_change(&state.selected, {
        let app = state.clone();
        let prev_seen = Rc::new(std::cell::Cell::new(0u64));
        move |sel: u64| {
            let prev = prev_seen.get();
            if prev != sel {
                app.last_tab_id.set(prev);
                prev_seen.set(sel);
            }
            if let Some(t) = app.tabs.iter().find(|t| t.id == sel) {
                t.activity.set(false);
                app.focus_owner.set(Some((sel, t.focused.snapshot())));
            }
        }
    })
    // Pointer/programmatic focus write-back → keep the per-tab focus
    // record (unfocused dim, title sync) following the real owner. Only
    // the selected tab can ever appear here, so a hidden tab's pane can
    // never be recorded as focused.
    .on_change(&state.focus_owner, {
        let app = state.clone();
        let prev_focus = Rc::new(std::cell::Cell::new(
            state.focus_owner.snapshot().unwrap_or((0, 0)),
        ));
        move |o: Option<(u64, u64)>| {
            let Some((tab_id, session_id)) = o else {
                return;
            };
            let Some(t) = app.tabs.iter().find(|t| t.id == tab_id) else {
                return;
            };
            if t.focused.snapshot() != session_id {
                t.focused.set(session_id);
                if t.title_override.snapshot().is_none()
                    && let Some(s) = app.session(session_id)
                {
                    t.title.set(s.title.snapshot());
                }
            }
            // The window title follows the newly focused surface (tab
            // switch, pane switch, tab detach) — but not on a re-assert
            // of the same owner, which would clobber an explicitly set
            // window title (`set_window_title` / prompt).
            if prev_focus.replace((tab_id, session_id)) != (tab_id, session_id) {
                app.bell_title(session_id);
            }
        }
    })
    .state(&state)
}
