use super::*;

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

#[test]
fn drop_payload_decodes_and_quotes() {
    assert_eq!(
        drop_payload("file:///home/u/plain.txt"),
        "/home/u/plain.txt"
    );
    assert_eq!(
        drop_payload("file:///home/u/a%20b%20c.png"),
        "'/home/u/a b c.png'"
    );
    assert_eq!(drop_payload("file:///tmp/it's.txt"), "'/tmp/it'\\''s.txt'");
    // Multiple items on one drop join space-separated.
    assert_eq!(drop_payload("file:///a%20b\nfile:///c"), "'/a b' /c");
    // Non-URI text passes through (still quoted when needed).
    assert_eq!(drop_payload("/x/y-z"), "/x/y-z");
    // UTF-8 percent sequences decode, not byte-as-char corruption
    // (non-ASCII letters are alphanumeric → stay unquoted).
    assert_eq!(drop_payload("file:///tmp/%C3%A4"), "/tmp/ä");
    assert_eq!(drop_payload("   "), "");
}

#[test]
fn drop_files_preserve_filename_boundaries() {
    use waterui::Url;
    let files = [Url::from_file_path("/tmp/a space.txt").to_string()];
    assert_eq!(drop_file_payload(&files), "'/tmp/a space.txt'");

    let files = [
        Url::from_file_path("/tmp/a space.txt").to_string(),
        Url::from_file_path("/tmp/it's.txt").to_string(),
        "file:///tmp/encoded%20space.txt".to_string(),
    ];
    assert_eq!(
        drop_file_payload(&files),
        "'/tmp/a space.txt' '/tmp/it'\\''s.txt' '/tmp/encoded space.txt'"
    );
    assert_eq!(drop_file_payload(&[]), "");
}

#[test]
fn url_at_finds_url_under_col() {
    let row = chars("see https://example.com/x for docs");
    assert_eq!(
        url_at(&row, 10, &[], true),
        Some("https://example.com/x".to_string())
    );
    assert_eq!(url_at(&row, 0, &[], true), None);
    assert_eq!(url_at(&row, 30, &[], true), None);
}

#[test]
fn url_at_trims_trailing_punct() {
    let row = chars("open https://a.b/c, then");
    assert_eq!(
        url_at(&row, 6, &[], true),
        Some("https://a.b/c".to_string())
    );
}

#[test]
fn url_at_trims_brackets() {
    let row = chars("[x](https://a.b/?q=(r)) ");
    // Click inside the link: parens stop the scan.
    assert_eq!(
        url_at(&row, 8, &[], true),
        Some("https://a.b/?q=".to_string())
    );
}

#[test]
fn url_spans_finds_both_links() {
    let s = chars("open https://a.io/x then https://b.dev/y.");
    let spans = url_spans(&s, &[], true);
    assert_eq!(spans.len(), 2);
    assert_eq!(
        s[spans[0].0..spans[0].1].iter().collect::<String>(),
        "https://a.io/x"
    );
    assert_eq!(
        s[spans[1].0..spans[1].1].iter().collect::<String>(),
        "https://b.dev/y"
    );
}

#[test]
fn url_at_second_of_two() {
    let row = chars("https://a.b/ and http://c.d/e");
    assert_eq!(
        url_at(&row, 22, &[], true),
        Some("http://c.d/e".to_string())
    );
}

#[test]
fn link_regex_span() {
    // `link = GH-[0-9]+` matches a plain-text pattern with no
    // scheme; multi-byte chars before it keep byte→char mapping.
    let re = regex::Regex::new(r"GH-\d+").unwrap();
    let row = chars("fix GH-42 中GH-7 done");
    assert_eq!(
        url_at(&row, 6, std::slice::from_ref(&re), true),
        Some("GH-42".to_string())
    );
    // Inside the post-CJK match.
    assert_eq!(
        url_at(&row, 12, std::slice::from_ref(&re), true),
        Some("GH-7".to_string())
    );
    // `link-url = false` drops scheme matches but keeps patterns.
    let row = chars("see https://a.b/ GH-9");
    assert_eq!(url_at(&row, 5, std::slice::from_ref(&re), false), None);
    assert_eq!(
        url_at(&row, 18, std::slice::from_ref(&re), false),
        Some("GH-9".to_string())
    );
}

#[test]
fn bell_flash_holds_then_clears() {
    let t0 = Instant::now();
    assert!((bell_flash_alpha(Some(t0), t0) - BELL_FLASH_ALPHA).abs() < 1e-6);
    let mid = t0 + Duration::from_secs_f32(BELL_FLASH_SECS / 2.0);
    assert!((bell_flash_alpha(Some(t0), mid) - BELL_FLASH_ALPHA).abs() < 1e-6);
    let past = t0 + Duration::from_secs_f32(BELL_FLASH_SECS + 0.05);
    assert_eq!(bell_flash_alpha(Some(t0), past), 0.0);
    assert_eq!(bell_flash_alpha(None, t0), 0.0);
}

#[test]
fn blink_phase_follows_the_half_period_cadence() {
    assert_eq!(blink_phase(Duration::ZERO), 0);
    assert!(blink_on_phase(0));
    assert_eq!(blink_phase(Duration::from_millis(529)), 0);
    assert_eq!(blink_phase(BLINK_HALF), 1);
    assert!(!blink_on_phase(1));
    assert_eq!(blink_phase(Duration::from_millis(1059)), 1);
    assert_eq!(blink_phase(Duration::from_millis(1060)), 2);
    assert!(blink_on_phase(2));
}

// -- logical-line model ---------------------------------------------------

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use waterui::log::subscriber::DefaultGuard;
use waterui::log::subscriber::set_default;
use waterui_graphics::backend::{
    CanvasSession, CanvasView, NextFrame, SceneFrame, SceneResources, SceneUpdate,
};

#[derive(Clone, Copy)]
struct Sz(usize, usize);
impl Dimensions for Sz {
    fn total_lines(&self) -> usize {
        self.0
    }
    fn screen_lines(&self) -> usize {
        self.0
    }
    fn columns(&self) -> usize {
        self.1
    }
}

fn feed(term: &mut Term<VoidListener>, bytes: &str) {
    let mut p: Processor = Processor::new();
    p.advance(term, bytes.as_bytes());
}

/// A match that crosses a soft wrap is ONE hit whose highlight covers
/// the correct cells on both rows — match positions are computed on
/// the grid as it is laid out, soft wraps included.
#[test]
fn search_match_spanning_soft_wrap() {
    let mut term = Term::new(Config::default(), &Sz(24, 20), VoidListener);
    feed(&mut term, "see https://example.com/alpha here");
    let grid = term.grid();
    let top = -(grid.history_size() as i32);
    let bottom = grid.screen_lines() as i32 - 1;
    let query: Vec<char> = "https://example.com"
        .chars()
        .flat_map(char::to_lowercase)
        .collect();
    let hits: Vec<Vec<(usize, usize, i32)>> = logical_lines(grid, top, bottom)
        .iter()
        .flat_map(|lm| line_map_matches(lm, &query, grid.columns()))
        .collect();
    assert_eq!(hits.len(), 1, "wrap-crossing URL is one match: {hits:?}");
    // "see " occupies cols 0..4 of row 0; "https://example." fills
    // cols 4..20, then "com" continues on row 1 cols 0..3.
    assert_eq!(hits[0], vec![(4, 20, 0), (0, 3, 1)]);
}

/// URL detection on logical lines: a link split across a soft wrap is
/// one span that maps back to cells on both rows.
#[test]
fn url_span_maps_across_soft_wrap() {
    let mut term = Term::new(Config::default(), &Sz(24, 20), VoidListener);
    feed(&mut term, "see https://example.com/alpha here");
    let grid = term.grid();
    let lm = logical_line_at(grid, 0);
    let spans = url_spans(&lm.chars, &[], true);
    assert_eq!(spans.len(), 1, "{spans:?}");
    let (s, e) = spans[0];
    let url: String = lm.chars[s..e].iter().collect();
    assert_eq!(url, "https://example.com/alpha");
    // cols 4..20 of row 0 ("https://example."), then "com/alpha" on
    // row 1 cols 0..9.
    assert_eq!(
        span_segments(&lm, s, e, grid.columns()),
        vec![(4, 20, 0), (0, 9, 1)]
    );
}

/// Wide chars occupy two cells: match segments span cells, not chars.
#[test]
fn match_segments_span_wide_chars() {
    let mut term = Term::new(Config::default(), &Sz(24, 20), VoidListener);
    feed(&mut term, "你好ab");
    let grid = term.grid();
    let lm = logical_line_at(grid, 0);
    let query: Vec<char> = "好a".chars().flat_map(char::to_lowercase).collect();
    assert_eq!(
        line_map_matches(&lm, &query, grid.columns()),
        vec![vec![(2, 5, 0)]]
    );
}

/// `scroll_to_selection`: the delta puts the selection start at the
/// viewport top — positive scrolls up into scrollback, negative back
/// toward live, clamped to the scrollback bounds.
#[test]
fn scroll_to_selection_delta_math() {
    // history 100, offset 40: start at grid line -80 → target 80.
    assert_eq!(scroll_to_selection_delta(-80, 100, 40), 40);
    // Start inside the screen (line 5) while scrolled → scroll to live.
    assert_eq!(scroll_to_selection_delta(5, 100, 40), -40);
    // Start above scrollback top clamps to the top.
    assert_eq!(scroll_to_selection_delta(-200, 100, 40), 60);
    // Already at the target → no movement.
    assert_eq!(scroll_to_selection_delta(-60, 100, 60), 0);
}

/// `cursor-click-to-move`: right clicks emit `\e[C`, left `\e[D`,
/// one sequence per column of delta.
#[test]
fn cursor_click_seq_emits_arrows() {
    assert_eq!(cursor_click_seq(3), b"\x1b[C\x1b[C\x1b[C".to_vec());
    assert_eq!(cursor_click_seq(-2), b"\x1b[D\x1b[D".to_vec());
    assert!(cursor_click_seq(0).is_empty());
}

struct MountedCanvas {
    view: CanvasView,
    session: CanvasSession,
}

fn mount_canvas_view(canvas: Canvas) -> MountedCanvas {
    use waterui::{Environment, View};
    let env = Environment::new();
    let boxed: Box<dyn std::any::Any> = Box::new(canvas.body(&env));
    let view = *boxed
        .downcast::<CanvasView>()
        .expect("Canvas lowers to CanvasView");
    MountedCanvas {
        view,
        session: CanvasSession::new(),
    }
}

/// Presents one host frame at a deterministic frame-clock instant, following
/// the real canvas host contract: `prepare` edits the installed recording and
/// `record` runs only when it asks for a fresh install.
fn present_canvas_frame(
    canvas: &mut MountedCanvas,
    resources: &SceneResources,
    width: f32,
    height: f32,
    time: waterui_graphics::backend::draw::Instant,
) -> NextFrame {
    use waterui_graphics::backend::draw::{Content, LayoutSize};

    let frame = SceneFrame::new(width, height, 1.0, time);
    match canvas.view.prepare(&mut canvas.session, resources, frame) {
        SceneUpdate::Retained { next } => next,
        SceneUpdate::Record => {
            let mut next = NextFrame::Idle;
            let _content = Content::record(&LayoutSize::new(), |recorder| {
                next = canvas
                    .view
                    .record(&mut canvas.session, recorder, resources, frame);
            });
            next
        }
    }
}

fn record_canvas_frame(
    canvas: &mut MountedCanvas,
    resources: &SceneResources,
    width: f32,
    height: f32,
) {
    use waterui_graphics::backend::draw::Instant;
    // First pass applies layout box (`size`); second pass records any stale
    // `Cx::scope` region triggered by the box change and publishes statuses.
    for _ in 0..2 {
        present_canvas_frame(canvas, resources, width, height, Instant::now());
    }
}

struct InputFixture {
    app: AppState,
    session: Rc<crate::app::Session>,
    canvas: MountedCanvas,
}

/// A surface with its PTY still deferred: input writes queue inside
/// `Terminal`, so tests can observe exactly what the input path would
/// write without depending on a spawned shell.
fn surface_input_fixture() -> InputFixture {
    use crate::app::Instance;

    let app = AppState::new(None, None, Instance::new());
    let session = app
        .focused_session()
        .expect("AppState::new spawns the first tab's session");
    let surface = TermSurface::new(
        session.clone(),
        app.clone(),
        Rc::new(RefCell::new(Palette::default())),
        crate::fonts::test_font_collection(),
    );
    let (canvas, _, _) = surface.into_canvas();
    InputFixture {
        app,
        session,
        canvas: mount_canvas_view(canvas),
    }
}

#[test]
fn paste_input_event_writes_text_to_pty() {
    let fx = surface_input_fixture();
    fx.canvas
        .view
        .input(&SurfaceInputEvent::Paste(Str::from("paste-alpha")));
    assert_eq!(
        fx.session.terminal.pending_input_bytes().as_slice(),
        b"paste-alpha"
    );
}

#[test]
fn paste_input_event_wraps_bracketed_paste() {
    let fx = surface_input_fixture();
    {
        let mut term = fx.session.terminal.term.lock();
        let mut processor: Processor = Processor::new();
        processor.advance(&mut *term, b"\x1b[?2004h");
        assert!(term.mode().contains(TermMode::BRACKETED_PASTE));
    }

    fx.canvas
        .view
        .input(&SurfaceInputEvent::Paste(Str::from("bracketed")));
    assert_eq!(
        fx.session.terminal.pending_input_bytes().as_slice(),
        b"\x1b[200~bracketed\x1b[201~"
    );
}

#[test]
fn paste_input_event_routes_multiline_to_protection() {
    let fx = surface_input_fixture();
    fx.app.cfg.borrow_mut().config.paste_protection = true;

    fx.canvas
        .view
        .input(&SurfaceInputEvent::Paste(Str::from("one\ntwo")));
    assert_eq!(
        fx.session
            .pending_paste
            .snapshot()
            .map(|text| text.to_string()),
        Some("one\ntwo".to_string())
    );
    assert!(fx.session.terminal.pending_input_bytes().is_empty());

    fx.canvas.view.input(&SurfaceInputEvent::Key {
        pressed: true,
        key: Key::Named(NamedKey::Enter),
        code: Code::Enter,
        modifiers: Modifiers::empty(),
        repeat: false,
    });
    assert!(fx.session.pending_paste.snapshot().is_none());
    assert_eq!(
        fx.session.terminal.pending_input_bytes().as_slice(),
        b"one\ntwo"
    );
}

/// Binding a [`CanvasSession`] to a replacement engine's resources must
/// seamlessly re-register the semantic `background-image` `ImageSource`.
#[test]
fn rebuild_for_engine_re_registers_background_image() {
    use crate::app::Instance;
    use std::collections::HashSet;
    use std::sync::mpsc::channel;
    use waterui_graphics::backend::SceneResources;
    use waterui_graphics::backend::cherenkov::testing::{Null, NullConfig};
    use waterui_graphics::backend::cherenkov::{Engine, ImageLimits};

    const TEST_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x02\x00\x00\x00\x02\x08\x06\x00\x00\x00r\xb6\r$\x00\x00\x00\x15IDATx\x9cc\xf8\xef\xd0\xf0\x1f\x84\x19\x1a\xfe;\xfc\x07a\x00a\xcc\n\xf9\xaf\xad\xee\xea\x00\x00\x00\x00IEND\xaeB`\x82";

    let app = AppState::new(None, None, Instance::new());
    let session = app
        .focused_session()
        .expect("AppState::new spawns the first tab's session");

    let png = std::env::temp_dir().join(format!("hydroterm-bg-test-{}.png", std::process::id()));
    std::fs::write(&png, TEST_PNG).expect("write the PNG fixture");
    app.cfg.borrow_mut().config.background_image = Some(png.clone());

    let surface = TermSurface::new(
        session,
        app,
        Rc::new(RefCell::new(Palette::default())),
        crate::fonts::test_font_collection(),
    );
    let bg_cache = Rc::clone(&surface.bg_img);
    let (canvas, _, _) = surface.into_canvas();
    let mut view = mount_canvas_view(canvas);

    let make_resources = || {
        let (events, _probe) = channel();
        let engine = Rc::new(
            Engine::<Null>::new(NullConfig {
                events,
                reject: HashSet::new(),
                image_limits: ImageLimits::UNLIMITED,
            })
            .expect("the null engine failed to start"),
        );
        SceneResources::with_shaders(engine.clone(), engine)
    };

    let res1 = make_resources();
    record_canvas_frame(&mut view, &res1, 100.0, 100.0);
    assert!(bg_cache.borrow().1.is_some());

    let res2 = make_resources();
    record_canvas_frame(&mut view, &res2, 100.0, 100.0);
    let cache = bg_cache.borrow();
    let (ref src, _, _, _) = *cache.1.as_ref().expect("background image stays ready");
    assert_eq!(src.status().snapshot(), ImageStatus::Ready);
    drop(cache);

    let _ = std::fs::remove_file(&png);
}

struct LimitedFixtures {
    app: AppState,
    session: Rc<crate::app::Session>,
    resources: SceneResources,
    logs: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    _guard: DefaultGuard,
}

fn limited_fixtures() -> LimitedFixtures {
    use crate::app::Instance;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex, mpsc::channel};
    use waterui_graphics::backend::SceneResources;
    use waterui_graphics::backend::cherenkov::testing::{Null, NullConfig};
    use waterui_graphics::backend::cherenkov::{Engine, ImageLimits};

    struct LogSink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for LogSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let app = AppState::new(None, None, Instance::new());
    let session = app
        .focused_session()
        .expect("AppState::new spawns the first tab's session");
    let (events, _probe) = channel();
    let limits = ImageLimits {
        max_dimension: 4,
        max_bytes: 64,
        ..ImageLimits::UNLIMITED
    };
    let engine = Rc::new(
        Engine::<Null>::new(NullConfig {
            events,
            reject: HashSet::new(),
            image_limits: limits,
        })
        .expect("the null engine failed to start"),
    );
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = logs.clone();
    let guard = set_default(
        tracing_subscriber::fmt()
            .with_writer(move || LogSink(sink.clone()))
            .with_ansi(false)
            .without_time()
            .finish(),
    );
    LimitedFixtures {
        app,
        session,
        resources: SceneResources::with_shaders(engine.clone(), engine),
        logs,
        _guard: guard,
    }
}

#[test]
fn bg_image_too_large_surfaces_config_error() {
    const BIG_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x08\x00\x00\x00\x08\x08\x06\x00\x00\x00\xc4\x0f\xbe\x8b\x00\x00\x00\x12IDATx\x9cc\xf8\xcf\xc0\xf0\x1f\x1ff\x18\x19\n\x00\xc2\xd7\x7f\x81/q\xe0\x01\x00\x00\x00\x00IEND\xaeB`\x82";

    let fx = limited_fixtures();
    let png = std::env::temp_dir().join(format!("hydroterm-bg-big-{}.png", std::process::id()));
    std::fs::write(&png, BIG_PNG).expect("write the PNG fixture");
    fx.app.cfg.borrow_mut().config.background_image = Some(png.clone());

    let surface = TermSurface::new(
        fx.session,
        fx.app,
        Rc::new(RefCell::new(Palette::default())),
        crate::fonts::test_font_collection(),
    );
    let bg_cache = Rc::clone(&surface.bg_img);
    let (canvas, _, _) = surface.into_canvas();
    let mut view = mount_canvas_view(canvas);
    record_canvas_frame(&mut view, &fx.resources, 100.0, 100.0);

    let cache = bg_cache.borrow();
    assert!(cache.0.is_some() && cache.1.is_none());
    drop(cache);
    let logs = fx.logs.lock().unwrap();
    let text = String::from_utf8_lossy(&logs);
    assert!(
        text.contains("hydroterm config: background-image")
            && text.contains("8x8")
            && text.contains("exceeding the image limits"),
        "config error missing from the log: {text}"
    );
    let _ = std::fs::remove_file(&png);
}

#[test]
fn kitty_image_too_large_drops_placement() {
    let fx = limited_fixtures();
    let data =
        crate::kitty::KittyPixels::new(8, 8, vec![0u8; 256]).expect("well-formed image data");
    fx.session
        .kitty
        .borrow_mut()
        .images
        .push(crate::kitty::KittyImage {
            id: 7,
            data,
            line: 0,
            col: 0,
            cols: 0,
            rows: 0,
            z: 1,
            placement: 0,
            px_w: 8,
            px_h: 8,
        });

    let surface = TermSurface::new(
        fx.session.clone(),
        fx.app,
        Rc::new(RefCell::new(Palette::default())),
        crate::fonts::test_font_collection(),
    );
    let (canvas, _, _) = surface.into_canvas();
    let mut view = mount_canvas_view(canvas);
    record_canvas_frame(&mut view, &fx.resources, 800.0, 600.0);

    assert!(fx.session.kitty.borrow().images.is_empty());
    let logs = fx.logs.lock().unwrap();
    let text = String::from_utf8_lossy(&logs);
    assert!(
        text.contains("kitty image 7 8x8 exceeds the image limits"),
        "warn missing from the log: {text}"
    );
}

/// Regression test for water-rs/hydroterm#66: the input closure runs
/// `bump_frame` after handling an event that needs a redraw. `frame_tick`
/// is the same signal the draw pass scopes on, and nami notifies watchers
/// synchronously — so with the watcher live, the input call reenters the
/// draw closure before returning. The pre-split single `RefCell` panicked
/// here (`already borrowed`): the input closure still held its borrow of
/// the one cell the draw closure needed. Drive a focus and a key event
/// through a mounted, already-framed canvas; completing this test at all
/// is the assertion.
#[test]
fn input_driven_frame_bump_does_not_reenter_borrowed_state() {
    use waterui::graphics::input::{Code, Key, Modifiers, SurfaceInputEvent};

    let fx = limited_fixtures();
    let surface = TermSurface::new(
        fx.session,
        fx.app,
        Rc::new(RefCell::new(Palette::default())),
        crate::fonts::test_font_collection(),
    );
    let (canvas, _, _) = surface.into_canvas();
    let mut view = mount_canvas_view(canvas);
    // Frame once so the `frame_tick`/`size` scope watcher is live before
    // input arrives.
    record_canvas_frame(&mut view, &fx.resources, 800.0, 600.0);

    for event in [
        SurfaceInputEvent::Focus(true),
        SurfaceInputEvent::Key {
            pressed: true,
            key: Key::Character("a".to_string()),
            code: Code::KeyA,
            modifiers: Modifiers::empty(),
            repeat: false,
        },
        SurfaceInputEvent::Key {
            pressed: false,
            key: Key::Character("a".to_string()),
            code: Code::KeyA,
            modifiers: Modifiers::empty(),
            repeat: false,
        },
        SurfaceInputEvent::TextInput(Str::from("a")),
        SurfaceInputEvent::Focus(false),
    ] {
        view.view.input(&event);
    }

    // A normal frame still completes afterwards.
    record_canvas_frame(&mut view, &fx.resources, 800.0, 600.0);
}

// -- framework clock scheduling -------------------------------------------

fn clock_fixture_with(
    cursor_blink: bool,
    prepare: impl FnOnce(&mut TermSurface),
) -> (LimitedFixtures, MountedCanvas, Binding<u64>) {
    let fx = limited_fixtures();
    fx.app.cfg.borrow_mut().config.cursor_blink = Some(cursor_blink);
    let mut surface = TermSurface::new(
        fx.session.clone(),
        fx.app.clone(),
        Rc::new(RefCell::new(Palette::default())),
        crate::fonts::test_font_collection(),
    );
    prepare(&mut surface);
    let frame_tick = surface.frame_tick.clone();
    let (canvas, _, _) = surface.into_canvas();
    (fx, mount_canvas_view(canvas), frame_tick)
}

fn clock_fixture(cursor_blink: bool) -> (LimitedFixtures, MountedCanvas, Binding<u64>) {
    clock_fixture_with(cursor_blink, |_| {})
}

/// Cursor blink files the framework's discrete deadlines: an unrelated frame
/// before the transition changes nothing, the transition frame re-records the
/// terminal exactly once, and the next deadline is the following transition.
#[test]
fn blink_clock_files_deadlines_and_invalidates_only_at_transitions() {
    use waterui_graphics::backend::draw::Instant;

    let (fx, mut canvas, frame_tick) = clock_fixture(true);
    let t0 = Instant::now();
    let first = present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, t0);
    assert_eq!(first, NextFrame::At(t0 + BLINK_HALF));
    let initial_tick = frame_tick.snapshot();

    let early = t0 + Duration::from_millis(200);
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, early),
        NextFrame::At(t0 + BLINK_HALF)
    );
    assert_eq!(
        frame_tick.snapshot(),
        initial_tick,
        "a frame before the periodic deadline must not re-record the terminal"
    );

    let transition = t0 + BLINK_HALF;
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, transition),
        NextFrame::At(t0 + BLINK_HALF * 2)
    );
    assert_eq!(
        frame_tick.snapshot(),
        initial_tick + 1,
        "the phase transition bumps the terminal scope exactly once"
    );
}

/// With blink and continuous animation off the canvas files no time-driven
/// frame at all: the idle state costs zero frames.
#[test]
fn idle_surface_files_no_frame_request() {
    use waterui_graphics::backend::draw::Instant;

    let (fx, mut canvas, _) = clock_fixture(false);
    let t0 = Instant::now();
    for at in [t0, t0 + Duration::from_secs(2)] {
        assert_eq!(
            present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, at),
            NextFrame::Idle
        );
    }
}

/// A live visual bell observes the framework's continuous clock, which files
/// continuous frames through `NextFrame::Perpetual`.
#[test]
fn live_bell_animation_files_continuous_frames() {
    let (fx, mut canvas, _) = clock_fixture_with(false, |surface| {
        surface.bell_at = Some(std::time::Instant::now());
    });
    let t0 = waterui_graphics::backend::draw::Instant::now();
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, t0),
        NextFrame::Perpetual,
        "the bell flash is live"
    );
}

/// An already-expired bell leaves the continuous clock unobserved, so the
/// canvas files no time-driven frames. The wall-clock expiry crossing itself
/// is covered by `bell_flash_holds_then_clears`; host integration cannot move
/// that wall clock deterministically.
#[test]
fn expired_bell_animation_returns_to_idle() {
    let (fx, mut canvas, _) = clock_fixture_with(false, |surface| {
        surface.bell_at = Some(
            std::time::Instant::now()
                .checked_sub(Duration::from_secs_f32(BELL_FLASH_SECS + 0.05))
                .expect("the test process has been up longer than the bell flash"),
        );
    });
    let t0 = waterui_graphics::backend::draw::Instant::now();
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, t0),
        NextFrame::Idle
    );
}

/// Turning blink off drops the clock observation: the next render files no
/// further deadline, without cancelling any hydroterm-owned timer.
#[test]
fn disabling_blink_drops_the_deadline() {
    use waterui_graphics::backend::draw::Instant;

    let (fx, mut canvas, frame_tick) = clock_fixture(true);
    let t0 = Instant::now();
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, t0),
        NextFrame::At(t0 + BLINK_HALF)
    );
    fx.app.cfg.borrow_mut().config.cursor_blink = Some(false);
    frame_tick.set(frame_tick.snapshot().wrapping_add(1));
    assert_eq!(
        present_canvas_frame(
            &mut canvas,
            &fx.resources,
            800.0,
            600.0,
            t0 + Duration::from_millis(20)
        ),
        NextFrame::Idle
    );
}

/// The clock is created once for the canvas mount: an unrelated terminal
/// re-recording before the transition must not restart its phase cadence.
#[test]
fn blink_cadence_survives_unrelated_terminal_re_recording() {
    use waterui_graphics::backend::draw::Instant;

    let (fx, mut canvas, frame_tick) = clock_fixture(true);
    let t0 = Instant::now();
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, t0),
        NextFrame::At(t0 + BLINK_HALF)
    );
    frame_tick.set(frame_tick.snapshot().wrapping_add(1));
    let early = t0 + Duration::from_millis(200);
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, early),
        NextFrame::At(t0 + BLINK_HALF),
        "the re-recorded terminal still uses the mount-time clock, so its deadline is unchanged"
    );
}

/// A host that misses deadlines presents one catch-up frame, not a cascade:
/// the periodic clock advances to the latest completed step and rearms at the
/// next phase boundary.
#[test]
fn blink_clock_catches_up_once_after_a_late_frame() {
    use waterui_graphics::backend::draw::Instant;

    let (fx, mut canvas, frame_tick) = clock_fixture(true);
    let t0 = Instant::now();
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, t0),
        NextFrame::At(t0 + BLINK_HALF)
    );
    let initial_tick = frame_tick.snapshot();
    let late = t0 + Duration::from_millis(1200);
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, late),
        NextFrame::At(t0 + Duration::from_millis(1590))
    );
    assert_eq!(
        frame_tick.snapshot(),
        initial_tick + 1,
        "two missed transitions coalesce into one terminal re-recording"
    );
}

/// Collapsing the canvas drops the observations its last visible frame left
/// registered: a zero-extent surface does not keep producing time-driven
/// frames for a cursor nobody can see.
#[test]
fn zero_extent_canvas_drops_clock_observations() {
    use waterui_graphics::backend::draw::Instant;

    let (fx, mut canvas, _) = clock_fixture(true);
    let t0 = Instant::now();
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 800.0, 600.0, t0),
        NextFrame::At(t0 + BLINK_HALF)
    );
    assert_eq!(
        present_canvas_frame(&mut canvas, &fx.resources, 0.0, 0.0, t0),
        NextFrame::Idle
    );
}
