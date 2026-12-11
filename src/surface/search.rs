use super::*;

/// Time window for double/triple click detection.
/// One soft-wrap chain joined into a logical line, plus a map back to
/// the grid cells that produced each char.
pub(super) struct LineMap {
    /// Joined cell text — one char per `cell_text` item; wide-char
    /// spacers contribute nothing and a cell's zerowidths follow its
    /// base char.
    pub(super) chars: Vec<char>,
    /// `(index into `chars`, grid line, start col, cell width)` per
    /// contributing cell, in document order.
    pub(super) marks: Vec<(usize, i32, usize, usize)>,
}

/// The grid cell that produced `lm.chars[i]` as `(line, col, width)`.
/// `lm.marks` must be non-empty.
pub(super) fn line_cell(lm: &LineMap, i: usize) -> (i32, usize, usize) {
    let m = match lm.marks.binary_search_by_key(&i, |m| m.0) {
        Ok(k) => lm.marks[k],
        Err(0) => lm.marks[0],
        Err(k) => lm.marks[k - 1],
    };
    (m.1, m.2, m.3)
}

/// A grid `line`'s row carries the soft-wrap flag on its last cell.
pub(super) fn row_wraps(
    grid: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
    line: i32,
) -> bool {
    grid[Line(line)]
        .last()
        .is_some_and(|c| c.flags.contains(Flags::WRAPLINE))
}

/// Join `top..=bottom` grid rows into logical lines: a row whose last
/// cell is flagged WRAPLINE continues into the next row.
pub(super) fn logical_lines(
    grid: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
    top: i32,
    bottom: i32,
) -> Vec<LineMap> {
    let mut out = Vec::new();
    let mut lm = LineMap {
        chars: Vec::new(),
        marks: Vec::new(),
    };
    for line in top..=bottom {
        let row = &grid[Line(line)];
        let mut col = 0;
        for cell in &row[..] {
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                col += 1;
                continue;
            }
            let width = usize::from(cell.flags.contains(Flags::WIDE_CHAR)) + 1;
            lm.marks.push((lm.chars.len(), line, col, width));
            lm.chars.extend(crate::scene::cell_text(cell).chars());
            col += 1;
        }
        if !row_wraps(grid, line) {
            out.push(lm);
            lm = LineMap {
                chars: Vec::new(),
                marks: Vec::new(),
            };
        }
    }
    if !lm.marks.is_empty() {
        out.push(lm);
    }
    out
}

/// The logical line covering grid `line` — walks to the chain's edges.
pub(super) fn logical_line_at(
    grid: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
    line: i32,
) -> LineMap {
    let top = -(grid.history_size() as i32);
    let bottom = grid.screen_lines() as i32 - 1;
    let mut first = line.clamp(top, bottom);
    while first > top && row_wraps(grid, first - 1) {
        first -= 1;
    }
    let mut last = line.clamp(top, bottom);
    while last < bottom && row_wraps(grid, last) {
        last += 1;
    }
    logical_lines(grid, first, last).into_iter().next().unwrap()
}

/// `(start col, end col exclusive, grid line)` highlight segments
/// covering `lm.chars[s..e]` — one entry per covered row, so a match
/// crossing a soft wrap highlights both parts.
pub(super) fn span_segments(
    lm: &LineMap,
    s: usize,
    e: usize,
    cols: usize,
) -> Vec<(usize, usize, i32)> {
    debug_assert!(s < e);
    let (l0, c0, _) = line_cell(lm, s);
    let (l1, c1, w1) = line_cell(lm, e - 1);
    if l0 == l1 {
        vec![(c0, c1 + w1, l0)]
    } else {
        let mut segs = vec![(c0, cols, l0)];
        for l in l0 + 1..l1 {
            segs.push((0, cols, l));
        }
        segs.push((0, c1 + w1, l1));
        segs
    }
}

/// Every `query` hit in one logical line — each match is a list of
/// `(start col, end col exclusive, grid line)` segments (more than one
/// when the match crosses a soft wrap). `query` is lowercase chars.
pub(super) fn line_map_matches(
    lm: &LineMap,
    query: &[char],
    cols: usize,
) -> Vec<Vec<(usize, usize, i32)>> {
    if lm.marks.is_empty() || query.is_empty() {
        return Vec::new();
    }
    // Lowercase char-wise with a remap back to `chars` indices, so owner
    // lookups survive expansion (e.g. `İ` → `i` + combining dot).
    let mut lower = Vec::with_capacity(lm.chars.len());
    let mut remap = Vec::with_capacity(lm.chars.len());
    for (i, &c) in lm.chars.iter().enumerate() {
        for lc in c.to_lowercase() {
            lower.push(lc);
            remap.push(i);
        }
    }
    let q = query.len();
    if lower.len() < q {
        return Vec::new();
    }
    let mut out = Vec::new();
    for j in 0..=(lower.len() - q) {
        if lower[j..j + q] == query[..] {
            out.push(span_segments(lm, remap[j], remap[j + q - 1] + 1, cols));
        }
    }
    out
}

/// Max cell distance for a multi-click to count as same-cell.
pub(super) const MULTI_CLICK_RANGE: usize = 1;
/// Min spacing between X11 bell rings — throttles tab-completion storms.
pub(super) const BELL_AUDIO_MIN: Duration = Duration::from_millis(120);

/// In-surface text search state (Ctrl+Shift+F).
pub(super) struct Search {
    pub(super) query: String,
    /// One entry per match — `(start col, end col exclusive, grid
    /// line)` segments; a match crossing a soft wrap has one segment
    /// per covered row. Grid lines go negative into scrollback.
    pub(super) matches: Vec<Vec<(usize, usize, i32)>>,
    pub(super) active: usize,
    /// `(cols, history, screen lines, content gen)` at the last run —
    /// any change (reflow on resize, new output) re-runs the search so
    /// highlights stay on the moved match cells.
    pub(super) stamp: (usize, usize, usize, u64),
}

/// URL hint mode state — numbered link chips + the digits typed so far.
pub(super) struct HintState {
    /// One chip per visible link, in reading order.
    pub(super) spans: Vec<HintSpan>,
    /// Same order as `spans` — label `n` opens `urls[n - 1]`.
    pub(super) urls: Vec<String>,
    /// Digits accumulated by `hint_key`.
    pub(super) digits: String,
}

impl SurfaceShared {
    /// The URI under `point`: an OSC8 hyperlink first, then a
    /// plain-text URL scanned off the row. `link-url = false` gates
    /// only the detected-URL scan — `link = <regex>` patterns still
    /// apply (they are a separate feature in the reference).
    /// `link-osc8 = false` disables the stored-OSC8 side entirely
    /// (Ghostty: the cell keeps the annotation; it just does not act
    /// as a link).
    pub(super) fn link_at(&self, point: Point) -> Option<String> {
        let term = self.session.terminal.term.lock();
        let osc8 = self.app.config(|c| c.link_osc8);
        let uri = osc8
            .then(|| term.grid()[point].hyperlink().map(|h| h.uri().to_string()))
            .flatten();
        uri.or_else(|| {
            let lm = logical_line_at(term.grid(), point.line.0);
            let idx = lm
                .marks
                .iter()
                .rfind(|m| m.1 == point.line.0 && m.2 <= point.column.0)
                .map(|m| m.0)?;
            let (url_on, patterns) = self.app.config(|c| (c.link_url, c.link_patterns.clone()));
            url_at(&lm.chars, idx, &patterns, url_on)
        })
    }

    /// Open the link under `point` (like xterm/kitty Ctrl+click).
    pub(super) fn open_link_at(&self, point: Point) -> bool {
        if let Some(uri) = self.link_at(point) {
            self.open_uri(&uri);
            return true;
        }
        false
    }

    /// `open-link-with` overrides the URL launcher; when unset or failing,
    /// `waterkit-deeplink::open_url` opens the URI natively.
    pub(super) fn open_uri(&self, uri: &str) {
        if let Some(cmdline) = self.app.config(|c| c.open_link_with.clone()) {
            let mut parts = cmdline.split_whitespace();
            if let Some(prog) = parts.next() {
                let mut args: Vec<String> = parts.map(str::to_string).collect();
                if args.iter().any(|a| a.contains("{}")) {
                    for a in &mut args {
                        *a = a.replace("{}", uri);
                    }
                } else {
                    args.push(uri.to_string());
                }
                if std::process::Command::new(prog)
                    .args(&args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .is_ok()
                {
                    return;
                }
            }
        }
        open_url(uri);
    }

    /// (col, row) the active search match should scroll to center.
    pub(super) fn search_scroll_target(&self) -> Option<i32> {
        let guard = self.search.borrow();
        let search = guard.as_ref()?;
        let line = search.matches.get(search.active)?.first()?.2;
        // Target display_offset so the match sits mid-viewport.
        Some(-line + self.geometry.get().lines as i32 / 2)
    }

    /// Sync local search state with the session bindings: the WaterUI
    /// search bar owns open/close and the query text; the surface owns the
    /// match list and which match is active. Called every frame while open.
    pub(super) fn sync_search(&self) {
        let open = self.session.search_open.snapshot();
        if open != self.search.borrow().is_some() {
            *self.search.borrow_mut() = open.then_some(Search {
                query: String::new(),
                matches: Vec::new(),
                active: 0,
                stamp: (0, 0, 0, 0),
            });
        }
        let q = self.session.search_query.snapshot().to_string();
        let stale = {
            let guard = self.search.borrow();
            guard.as_ref().is_some_and(|s| s.query != q)
        };
        if stale {
            self.search.borrow_mut().as_mut().unwrap().query = q;
            self.run_search(true);
        }
    }

    /// Search the whole buffer for `query`; fills `matches`, scrolls to #1.
    /// Matches are found on logical lines (soft wraps joined) and mapped
    /// back to grid cells of the grid as it is laid out NOW — the stamp
    /// makes a reflow or new output re-run the search.
    pub(super) fn run_search(&self, reset_active: bool) {
        let generation = self.content_gen.get();
        // One mutation burst: the guard drops before the `search_status`
        // signal write below — no borrow ever spans a signal write.
        let mut guard = self.search.borrow_mut();
        let Some(search) = guard.as_mut() else {
            return;
        };
        let keep_active = search.active;
        let term = self.session.terminal.term.lock();
        let grid = term.grid();
        let (cols, history, lines) = (grid.columns(), grid.history_size(), grid.screen_lines());
        search.stamp = (cols, history, lines, generation);
        search.matches.clear();
        if !search.query.is_empty() {
            let query: Vec<char> = search.query.chars().flat_map(char::to_lowercase).collect();
            for lm in logical_lines(grid, -(history as i32), lines as i32 - 1) {
                search.matches.extend(line_map_matches(&lm, &query, cols));
            }
        }
        drop(term);
        let n = search.matches.len();
        // A stamp-triggered re-run (reflow / new output) keeps the match
        // cursor — `push_action`'s request_frame bumps `content_gen`, so
        // resetting here would undo `search_step` in the same frame.
        search.active = if reset_active {
            0
        } else {
            keep_active.min(n.saturating_sub(1))
        };
        let status = format_search_status(&search.query, search.active, n);
        drop(guard);
        self.session.search_status.set_from(status);
        if let Some(target) = self.search_scroll_target() {
            let cur = self.session.terminal.term.lock().grid().display_offset() as i32;
            let delta = target - cur;
            if delta != 0 {
                self.session
                    .terminal
                    .term
                    .lock()
                    .scroll_display(Scroll::Delta(delta));
            }
        }
    }

    /// URL hint mode — chips over every visible link, digits + Enter open.
    ///
    /// Numbered spans are collected at activation time; any further input
    /// or scroll clears the mode (the grid may have moved).
    pub(super) fn url_hints(&self) {
        if !self.app.config(|c| c.link_url) {
            return;
        }
        let term = self.session.terminal.term.lock();
        let grid = term.grid();
        let (cols, history, lines) = (grid.columns(), grid.history_size(), grid.screen_lines());
        let offset = grid.display_offset() as i32;
        let screen = lines as i32;
        let mut spans: Vec<HintSpan> = Vec::new();
        let mut urls: Vec<String> = Vec::new();
        let patterns = self.app.config(|c| c.link_patterns.clone());
        // URLs are detected on logical lines (soft wraps joined) so a
        // link spanning a wrap is one span, then mapped back to cells —
        // the badge anchors on its first visible row part.
        'outer: for lm in logical_lines(grid, -(history as i32), lines as i32 - 1) {
            for (s, e) in url_spans(&lm.chars, &patterns, true) {
                let segments: Vec<(usize, usize, usize)> = span_segments(&lm, s, e, cols)
                    .into_iter()
                    .filter_map(|(c0, c1, l)| {
                        let r = l + offset;
                        (r >= 0 && r < screen).then_some((c0, c1, r as usize))
                    })
                    .collect();
                if segments.is_empty() {
                    continue;
                }
                urls.push(lm.chars[s..e].iter().collect());
                spans.push(HintSpan {
                    segments,
                    label: spans.len() + 1,
                });
                if spans.len() >= 99 {
                    break 'outer;
                }
            }
        }
        drop(term);
        *self.hints.borrow_mut() = if spans.is_empty() {
            None
        } else {
            Some(HintState {
                spans,
                urls,
                digits: String::new(),
            })
        };
    }

    /// Keyboard selection mode (`start_selection`): arrows/Home/End/
    /// PageUp/PageDown move the mark's end cell-wise; Enter copies and
    /// clears; Escape cancels. Any other key exits mode and falls
    /// through to normal key handling (returns false).
    pub(super) fn keysel_key(&self, key: &Key) -> bool {
        let Some((anchor, mut cur)) = self.keysel.get() else {
            return false;
        };
        let mut term = self.session.terminal.term.lock();
        let history = term.grid().history_size() as i32;
        let rows = term.grid().screen_lines() as i32;
        let cols = term.grid().columns();
        match key {
            Key::Named(NamedKey::Escape) => {
                term.selection = None;
                self.keysel.set(None);
                return true;
            }
            Key::Named(NamedKey::Enter) => {
                drop(term);
                self.copy_selection();
                self.session.terminal.term.lock().selection = None;
                self.keysel.set(None);
                return true;
            }
            Key::Named(NamedKey::ArrowLeft) => cur.column = Column(cur.column.0.saturating_sub(1)),
            Key::Named(NamedKey::ArrowRight) => {
                cur.column = Column((cur.column.0 + 1).min(cols - 1))
            }
            Key::Named(NamedKey::ArrowUp) => cur.line = Line((cur.line.0 - 1).max(-history)),
            Key::Named(NamedKey::ArrowDown) => cur.line = Line((cur.line.0 + 1).min(rows - 1)),
            Key::Named(NamedKey::Home) => cur.column = Column(0),
            Key::Named(NamedKey::End) => cur.column = Column(cols - 1),
            Key::Named(NamedKey::PageUp) => cur.line = Line((cur.line.0 - rows).max(-history)),
            Key::Named(NamedKey::PageDown) => cur.line = Line((cur.line.0 + rows).min(rows - 1)),
            // Modifier presses are inert: the chord's own Shift/Ctrl/Alt
            // key-downs arrive as separate events before the real key,
            // and must not exit the mode they are part of.
            Key::Named(
                NamedKey::Shift
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::AltGraph
                | NamedKey::Meta
                | NamedKey::CapsLock
                | NamedKey::NumLock
                | NamedKey::ScrollLock,
            ) => return true,
            // Any other key exits the mode and falls through.
            _ => {
                self.keysel.set(None);
                return false;
            }
        }
        // Rebuild each move like a pointer drag past the anchor: the
        // earlier point is the left end, the later one the right end.
        let (start, end) = if (cur.line.0, cur.column.0) < (anchor.line.0, anchor.column.0) {
            (cur, anchor)
        } else {
            (anchor, cur)
        };
        let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
        sel.update(end, Side::Right);
        term.selection = Some(sel);
        self.keysel.set(Some((anchor, cur)));
        true
    }

    /// Keys while hint mode is active. Returns false when the key should
    /// fall through to normal handling (mode was cleared).
    pub(super) fn hint_key(&self, key: &Key) -> bool {
        match key {
            Key::Named(NamedKey::Escape) => *self.hints.borrow_mut() = None,
            Key::Named(NamedKey::Enter) => {
                // Take in a burst so the guard drops before `open_uri`.
                let taken = self.hints.borrow_mut().take();
                if let Some(h) = taken
                    && let Ok(n) = h.digits.parse::<usize>()
                    && let Some(url) = h.urls.get(n.wrapping_sub(1))
                    && n >= 1
                {
                    self.open_uri(url);
                }
            }
            Key::Named(NamedKey::Backspace) => {
                if let Some(h) = self.hints.borrow_mut().as_mut() {
                    h.digits.pop();
                }
            }
            Key::Character(t) if t.chars().all(|c| c.is_ascii_digit()) => {
                if let Some(h) = self.hints.borrow_mut().as_mut() {
                    h.digits.push_str(t.as_str());
                }
            }
            // Anything else cancels the mode and falls through.
            _ => {
                *self.hints.borrow_mut() = None;
                return false;
            }
        }
        true
    }

    /// Step the search-match cursor by `dir` (+1 next, -1 prev), wrapping.
    pub(super) fn search_step(&self, dir: i32) {
        let next_status = {
            let mut guard = self.search.borrow_mut();
            if let Some(s) = guard.as_mut()
                && !s.matches.is_empty()
            {
                let len = s.matches.len() as i32;
                s.active = ((s.active as i32 + dir).rem_euclid(len)) as usize;
                Some(format_search_status(&s.query, s.active, s.matches.len()))
            } else {
                None
            }
        };
        if let Some(status) = next_status {
            self.session.search_status.set_from(status);
        }
        if let Some(target) = self.search_scroll_target() {
            let cur = self.session.terminal.term.lock().grid().display_offset() as i32;
            self.session
                .terminal
                .term
                .lock()
                .scroll_display(Scroll::Delta(target - cur));
        }
    }
}

pub(crate) fn format_search_status(query: &str, active: usize, total: usize) -> String {
    if query.is_empty() {
        String::new()
    } else if total == 0 {
        "No matches".to_string()
    } else {
        format!("{}/{total}", active + 1)
    }
}

/// Recognized URL schemes for plain-text detection.
pub(super) const URL_SCHEMES: [&str; 7] = [
    "https://",
    "http://",
    "file://",
    "ssh://",
    "git://",
    "ftp://",
    "gemini://",
];

/// Scan `chars` (one grid row) for a scheme:// run or `link` regex
/// match covering `col`; `url_on=false` skips the scheme scan (the
/// `link-url` gate — custom patterns are independent). Returns the
/// matched text; wraps at row boundaries are not followed.
pub(super) fn url_at(
    chars: &[char],
    col: usize,
    patterns: &[regex::Regex],
    url_on: bool,
) -> Option<String> {
    if url_on {
        for scheme in URL_SCHEMES {
            let sc: Vec<char> = scheme.chars().collect();
            let mut off = 0;
            while off + sc.len() <= chars.len() {
                if chars[off..off + sc.len()] == sc[..] {
                    let mut end = off + sc.len();
                    while end < chars.len() && is_url_char(chars[end]) {
                        end += 1;
                    }
                    // Trailing sentence punctuation is almost never part of the URL.
                    while end > off + sc.len()
                        && matches!(chars[end - 1], '.' | ',' | ';' | ':' | '!' | '?')
                    {
                        end -= 1;
                    }
                    if col >= off && col < end {
                        return Some(chars[off..end].iter().collect());
                    }
                    off = end;
                } else {
                    off += 1;
                }
            }
        }
    }
    for (s, e) in regex_spans(chars, patterns) {
        if col >= s && col < e {
            return Some(chars[s..e].iter().collect());
        }
    }
    None
}

/// Bytes allowed inside a bare URL — printable ASCII minus delimiters
/// and brackets (so `](https://x)` and `<https://x>` trim correctly).
pub(super) fn is_url_char(c: char) -> bool {
    c.is_ascii_graphic()
        && !matches!(
            c,
            '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '`'
        )
}

/// Every scheme:// run and `link` regex match in `chars` as
/// `(start, end-exclusive)` column pairs; `url_on` gates the scheme
/// scan like `url_at`. Powers hover underline and URL hint mode.
pub(super) fn url_spans(
    chars: &[char],
    patterns: &[regex::Regex],
    url_on: bool,
) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    if url_on {
        for scheme in URL_SCHEMES {
            let sc: Vec<char> = scheme.chars().collect();
            let mut off = 0;
            while off + sc.len() <= chars.len() {
                if chars[off..off + sc.len()] == sc[..] {
                    let mut end = off + sc.len();
                    while end < chars.len() && is_url_char(chars[end]) {
                        end += 1;
                    }
                    while end > off + sc.len()
                        && matches!(chars[end - 1], '.' | ',' | ';' | ':' | '!' | '?')
                    {
                        end -= 1;
                    }
                    spans.push((off, end));
                    off = end;
                } else {
                    off += 1;
                }
            }
        }
    }
    spans.extend(regex_spans(chars, patterns));
    spans.sort_unstable();
    spans.dedup();
    spans
}

/// `link = <regex>` matches on the row as `(start, end)` char-column
/// pairs — regex byte ranges map back through the char offsets so
/// multi-byte cells land correctly.
pub(super) fn regex_spans(chars: &[char], patterns: &[regex::Regex]) -> Vec<(usize, usize)> {
    if patterns.is_empty() {
        return Vec::new();
    }
    let text: String = chars.iter().collect();
    // Byte offset of each char; append one past the end for match ends.
    let mut offs: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
    offs.push(text.len());
    let to_char = |b: usize| offs.partition_point(|&o| o < b);
    let mut out = Vec::new();
    for re in patterns {
        for m in re.find_iter(&text) {
            let (s, e) = (to_char(m.start()), to_char(m.end()));
            if s < e {
                out.push((s, e));
            }
        }
    }
    out
}

/// `file://` URI → filesystem path with percent-decoding; non-URI
/// input returns verbatim.
pub(super) fn file_uri_to_path(text: &str) -> String {
    let Some(rest) = text.strip_prefix("file://") else {
        return text.to_string();
    };
    // Strip an optional authority (`file://host/path`); localhost and
    // the empty authority both map to this machine.
    let path = match rest.split_once('/') {
        Some(("", p)) | Some(("localhost", p)) => format!("/{p}"),
        Some((host, p)) => format!("//{host}/{p}"),
        None => rest.to_string(),
    };
    let mut out: Vec<u8> = Vec::with_capacity(path.len());
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&path[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
