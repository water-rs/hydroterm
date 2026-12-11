//! Turn the terminal grid into `waterui::canvas::Cx` commands: background runs,
//! glyph runs with font fallback + ligature shaping, procedural box-drawing /
//! block-element / Braille cells, decorations (underline variants,
//! strikethrough), the selection overlay, the cursor, and the scrollbar.

use std::sync::Arc;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::selection::SelectionRange;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{RenderableCursor, Term, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, NamedColor, Rgb};
use waterui::canvas::{
    Cap, Cx, Extend, Glyph, GlyphRun, GlyphStyle, ImagePattern, ImageSource, Layer,
    Line as CanvasLine, Path, Sampling, StrokeStyle,
};
use waterui::color::WorkingColor;
use waterui::layout::{Affine2, Point as UiPoint, Rect as UiRect, Size as UiSize};

use crate::config::CellColor;
use crate::fonts::TermFonts;
use crate::palette::{Palette, working, working_alpha};
use crate::terminal::EventProxy;

/// Padding around the text area, in logical units (scaled to px at draw).
pub const PADDING: f32 = 6.0;

/// How far the viewport is scrolled back, for the scrollbar.
#[derive(Debug, Clone, Copy)]
pub struct ScrollInfo {
    /// Lines of scrollback currently above the viewport.
    pub display_offset: usize,
    /// Total scrollback lines available.
    pub history_size: usize,
    /// Visible rows.
    pub screen_lines: usize,
}

/// One numbered URL-hint chip over a link span (URL hint mode).
#[derive(Clone)]
pub struct HintSpan {
    /// `(start col, end col exclusive, viewport row)` per visible row
    /// part — a link that crosses a soft wrap has one per covered row.
    /// The badge anchors on the first visible segment.
    pub segments: Vec<(usize, usize, usize)>,
    /// 1-based hint number the user types to open this link.
    pub label: usize,
}

/// `background-image` resolved for one frame: the semantic image source,
/// the fit transform into surface space, the tiling mode and the draw
/// opacity (a `Layer` when < 1.0 — `ImagePattern` carries no alpha).
#[derive(Clone)]
pub struct BgPaint {
    pub image: ImageSource,
    pub transform: Affine2,
    pub extend: Extend,
    pub opacity: f32,
}

/// Runtime state the scene pass needs beyond the term's renderable content.
/// `search-*` color config (Ghostty `TerminalColor` — hex or
/// `cell-foreground`/`cell-background`); `None` takes the reference
/// defaults (black on golden `#FFE082` for candidates, black on soft
/// peach `#F2A57E` for the focused match).
#[derive(Clone, Copy, Default)]
pub struct SearchColors {
    /// `search-foreground` — candidate-match glyph color.
    pub foreground: Option<CellColor>,
    /// `search-background` — candidate-match fill.
    pub background: Option<CellColor>,
    /// `search-selected-foreground` — focused-match glyph color.
    pub selected_foreground: Option<CellColor>,
    /// `search-selected-background` — focused-match fill.
    pub selected_background: Option<CellColor>,
}

impl SearchColors {
    /// Ghostty defaults: black text on golden yellow (candidates).
    const CANDIDATE_BG: Rgb = Rgb {
        r: 0xFF,
        g: 0xE0,
        b: 0x82,
    };
    /// Ghostty defaults: black text on soft peach (focused match).
    const SELECTED_BG: Rgb = Rgb {
        r: 0xF2,
        g: 0xA5,
        b: 0x7E,
    };
    const BLACK: Rgb = Rgb { r: 0, g: 0, b: 0 };
}

pub struct DrawContext<'a> {
    pub palette: &'a Palette,
    pub fonts: &'a mut TermFonts,
    /// Frame size in logical units.
    pub width: f32,
    pub height: f32,
    /// Cursor blink phase — when false a blinking cursor is not drawn.
    pub blink_on: bool,
    /// Whether the surface has keyboard focus (hollow block vs. solid).
    pub focused: bool,
    /// `cursor-invert-fg-bg` — swap cell fg onto the block cursor.
    pub cursor_invert_fg_bg: bool,
    /// `cursor-color` — the block cursor's fill; `cell-*` values and
    /// `None` resolve at draw time (None = theme cursor palette slot).
    pub cursor_color: Option<CellColor>,
    /// `cursor-text` — glyph color under the block cursor (None = the
    /// inverted cell fg).
    pub cursor_text: Option<CellColor>,
    /// `cursor-opacity` — alpha of the block cursor fill over the cell.
    pub cursor_opacity: f32,
    /// IME preedit text shown at the caret, if any: (text, caret byte offset).
    pub preedit: Option<(String, usize)>,
    /// Scrollback overlay data.
    pub scroll: ScrollInfo,
    /// Search match cells to highlight (col,row in viewport coords).
    /// (start col, end col exclusive, row) per match.
    pub search_matches: &'a [(usize, usize, usize)],
    /// Segments of the currently active search match (a wrap-crossing
    /// match highlights its rows on both sides).
    pub search_active: &'a [(usize, usize, usize)],
    /// `search-*` color config.
    pub search_colors: SearchColors,
    /// Alpha for the bell flash overlay.
    pub bell_flash: f32,
    /// Alpha of the default background fill (window transparency; 1.0 =
    /// opaque). Cells with explicit (non-default) backgrounds stay opaque.
    pub bg_opacity: f32,
    /// URL hint chips over link spans (empty = hint mode off).
    pub hints: &'a [HintSpan],
    /// Digits typed so far in hint mode — shown as a status chip.
    pub hint_digits: &'a str,
    /// `bold-color` config — bold-cell color override (bright slot,
    /// a fixed color, or unset).
    pub bold_color: crate::config::BoldColor,
    /// `cursor-style-blink` — `Some` forces the cursor's blink flag
    /// regardless of the program's DECSCUSR request (Ghostty).
    pub cursor_blink: Option<bool>,

    /// `faint-opacity` — opacity of faint (SGR 2) text (1.0 = opaque).
    pub faint_opacity: f32,
    /// `minimum-contrast` — WCAG ratio floor applied to each cell's
    /// resolved fg against its bg (1.0 = off).
    pub min_contrast: f32,
    /// `selection-invert-fg-bg` — selected cells swap their fg/bg
    /// instead of using `selection_bg`/`selection_fg`.
    pub selection_invert: bool,
    /// Ctrl-hovered link span to underline: `(start col, end col
    /// exclusive, viewport row)` per visible part (wrap-safe, like hints).
    pub hover_link: &'a [(usize, usize, usize)],
    /// `background-image` paint ready for the recorder — engine image id,
    /// image→surface transform, tiling and opacity, drawn between the
    /// theme base fill and the cell backgrounds so unstyled cells show
    /// the image (Ghostty `background-image`).
    pub bg_image: Option<BgPaint>,
    /// `unfocused-split-fill` — replaces the pane's default background
    /// while it is unfocused (cells with explicit backgrounds keep them).
    pub unfocused_fill: Option<Rgb>,
    /// `link-osc8` — when false, stored OSC8 hyperlinks draw no
    /// underline (Ghostty "not highlighted"), matching the dead
    /// interaction path.
    pub link_osc8: bool,
    /// `progress-style` — the pane's OSC 9;4 report `(state, percent)`;
    /// a 3px bar along the pane's bottom edge. `None` = hidden.
    pub progress: Option<(u8, u8)>,
    /// Cursor thickness multiplier (Ghostty `adjust-cursor-thickness`);
    /// 1.0 = the default beam/underline size.
    pub cursor_thickness: f32,
    /// Cursor height multiplier (Ghostty `adjust-cursor-height`);
    /// 1.0 = the default. Scales the underline bar and the beam's
    /// vertical extent; the block cursor is the cell background and
    /// stays cell-sized.
    pub cursor_height: f32,
    /// Points added to the font's underline offset and a stroke
    /// multiplier (Ghostty `adjust-underline-position` / `-thickness`).
    pub underline_adjust: (f32, f32),
    /// `font-shaping-break = cursor` (Ghostty 1.2, default on): split
    /// the shaping run at the cursor cell so a ligature never spans it.
    pub shaping_break_cursor: bool,
    /// Same pair for strikethrough (Ghostty
    /// `adjust-strikethrough-position` / `-thickness`).
    pub strikethrough_adjust: (f32, f32),
    /// Grid origin within the frame — `PADDING`, or `PADDING` plus half
    /// the leftover space when `window-padding-balance` centers the grid.
    pub pad_x: f32,
    pub pad_y: f32,
    /// `font-synthetic` — allow fontique embolden / oblique synthesis
    /// (default both); `font-thicken` stays independent.
    pub font_synthetic_bold: bool,
    pub font_synthetic_italic: bool,
    /// `visual-bell-color` — bell flash overlay; `None` = foreground.
    pub bell_color: Option<Rgb>,
    /// `bell-features` `border` — ring around the alerted pane until it
    /// is re-focused or receives input (Ghostty).
    pub bell_border: bool,
    /// `font-thicken` × `font-thicken-strength` — overdraw offset in
    /// px applied to every glyph run (0.0 = off; strength 255 ≈ 0.6px).
    pub font_thicken: f32,
    /// `background-opacity-cells` — alpha applied to cells with an
    /// explicit background color (1.0 = opaque = default).
    pub cell_bg_opacity: f32,
    /// `window-padding-color` — whether edge cell colors extend into
    /// the padding around the grid.
    pub pad_mode: crate::config::WindowPaddingColor,
}

// ---------------------------------------------------------------------------
// Harvest: walk the display grid once, resolving colors/flags into owned data
// ---------------------------------------------------------------------------

const DECO_UNDERLINE: u8 = 1;
const DECO_DOUBLE: u8 = 2;
const DECO_CURL: u8 = 4;
const DECO_DOTTED: u8 = 8;
const DECO_DASHED: u8 = 16;
const DECO_STRIKE: u8 = 32;

fn deco_bits(cell: &Cell, link_osc8: bool) -> u8 {
    let f = cell.flags;
    let mut d = 0u8;
    if f.contains(Flags::UNDERCURL) {
        d |= DECO_CURL;
    } else if f.contains(Flags::DOUBLE_UNDERLINE) {
        d |= DECO_DOUBLE;
    } else if f.contains(Flags::DOTTED_UNDERLINE) {
        d |= DECO_DOTTED;
    } else if f.contains(Flags::DASHED_UNDERLINE) {
        d |= DECO_DASHED;
    } else if f.contains(Flags::UNDERLINE) {
        d |= DECO_UNDERLINE;
    }
    if f.contains(Flags::STRIKEOUT) {
        d |= DECO_STRIKE;
    }
    if link_osc8 && cell.hyperlink().is_some() {
        d |= DECO_UNDERLINE;
    }
    d
}

/// The per-cell style key that decides run boundaries.
#[derive(Clone, Copy, PartialEq)]
struct StyleKey {
    fg: Rgb,
    bg: Rgb,
    bold: bool,
    italic: bool,
    deco: u8,
    /// SGR 58 underline-color override.
    ul_color: Option<Rgb>,
}

/// One harvested cell — owned data, no borrow on the term.
struct CellData {
    text: String,
    style: StyleKey,
}

pub(crate) fn cell_text(cell: &Cell) -> String {
    let mut s = String::with_capacity(8);
    if !cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        s.push(cell.c);
        for ch in cell.zerowidth().unwrap_or(&[]) {
            s.push(*ch);
        }
    }
    s
}

fn lerp_rgb(from: Rgb, to: Rgb, t: f32) -> Rgb {
    let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Rgb {
        r: m(from.r, to.r),
        g: m(from.g, to.g),
        b: m(from.b, to.b),
    }
}

/// Is grid point `p` inside the selection?
fn in_selection(p: Point, sel: &alacritty_terminal::selection::SelectionRange) -> bool {
    if sel.is_block {
        p.line >= sel.start.line
            && p.line <= sel.end.line
            && p.column >= sel.start.column
            && p.column <= sel.end.column
    } else {
        (p.line > sel.start.line || (p.line == sel.start.line && p.column >= sel.start.column))
            && (p.line < sel.end.line || (p.line == sel.end.line && p.column <= sel.end.column))
    }
}

/// Cursor data pulled out of the render pass for the caller.
#[derive(Debug, Clone, Copy)]
pub struct CursorInfo {
    pub shape: CursorShape,
    /// Viewport coords (row, col).
    pub row: i32,
    pub col: usize,
    pub blinking: bool,
}

/// Padding-extension facts derived from one visible row while the terminal
/// was locked. Keeping these beside the cells preserves the exact row state
/// of this frame without giving the painter access to the live grid.
#[derive(Clone, Copy)]
pub(crate) struct RowMeta {
    pub(crate) prompt: bool,
    pub(crate) powerline: bool,
}

/// One consistent frame of terminal state, copied under a short terminal-lock
/// hold. Everything the canvas pass colors, shapes, records, or reports to
/// accessibility comes from this owned value; the terminal itself is unlocked
/// before any of that work starts.
pub(crate) struct TermSnapshot {
    /// Visible rows in viewport order, each one grid column per entry. Extra
    /// cell storage is reference-counted immutable data, so cloning a cell is
    /// normally a fixed-size copy and rarely an atomic refcount increment.
    pub(crate) rows: Vec<Vec<Cell>>,
    pub(crate) num_cols: usize,
    pub(crate) row_meta: Vec<RowMeta>,
    pub(crate) selection: Option<SelectionRange>,
    pub(crate) cursor: RenderableCursor,
    pub(crate) cursor_style: CursorStyle,
    pub(crate) display_offset: usize,
    pub(crate) history_size: usize,
    pub(crate) screen_lines: usize,
    pub(crate) columns: usize,
    pub(crate) mode: TermMode,
    pub(crate) colors: Colors,
    /// Cursor-cell attributes for the inspector overlay.
    pub(crate) cursor_cell: Cell,
    /// The accessibility text previously extracted after drawing; taking it
    /// in the same capture keeps it frame-consistent and avoids a second lock.
    pub(crate) accessibility_value: String,
}

impl TermSnapshot {
    /// Copy the renderable terminal state. This is deliberately a raw viewport
    /// copy: no palette resolution, text extraction, shaping, or scene
    /// recording happens here.
    pub(crate) fn capture(term: &Term<EventProxy>) -> Self {
        let content = term.renderable_content();
        let grid = term.grid();
        let columns = grid.columns();
        let screen_lines = grid.screen_lines();
        let history_size = grid.history_size();
        let display_offset = content.display_offset;

        let mut rows: Vec<Vec<Cell>> = Vec::with_capacity(screen_lines);
        let mut row_meta = Vec::with_capacity(screen_lines);
        let mut num_cols = 0_usize;
        for indexed in content.display_iter {
            let point = indexed.point;
            let cell = indexed.cell;
            let row_idx = (point.line.0 + display_offset as i32) as usize;
            if rows.len() <= row_idx {
                rows.resize_with(row_idx + 1, Vec::new);
                row_meta.resize(
                    row_idx + 1,
                    RowMeta {
                        prompt: false,
                        powerline: false,
                    },
                );
            }
            num_cols = num_cols.max(point.column.0 + 1);
            let meta = &mut row_meta[row_idx];
            meta.prompt |= crate::terminal::cell_has_prompt_mark(cell);
            meta.powerline |= ('\u{e0b0}'..='\u{e0bf}').contains(&cell.c);
            rows[row_idx].push(cell.clone());
        }

        let bottom = screen_lines as i32 - 1;
        let start = bottom.saturating_sub(5).max(-(history_size as i32));
        let accessibility_value = term.bounds_to_string(
            Point::new(Line(start), Column(0)),
            Point::new(Line(bottom), grid.last_column()),
        );
        let cursor_cell = grid[grid.cursor.point].clone();

        Self {
            rows,
            num_cols,
            row_meta,
            selection: content.selection,
            cursor: content.cursor,
            cursor_style: term.cursor_style(),
            display_offset,
            history_size,
            screen_lines,
            columns,
            mode: content.mode,
            colors: *content.colors,
            cursor_cell,
            accessibility_value,
        }
    }

    /// Cursor position/shape in viewport coordinates.
    pub(crate) fn cursor_info(&self, blinking: bool) -> CursorInfo {
        CursorInfo {
            shape: self.cursor.shape,
            row: self.cursor.point.line.0 + self.display_offset as i32,
            col: self.cursor.point.column.0,
            blinking,
        }
    }
}

/// What the harvest produced.
struct Grid {
    /// Per visible row: cells left→right (each entry = one grid column).
    rows: Vec<Vec<CellData>>,
    num_cols: usize,
}

fn harvest(snapshot: &TermSnapshot, ctx: &DrawContext<'_>) -> (Grid, CursorInfo) {
    let palette = ctx.palette;
    let colors = &snapshot.colors;

    let cursor = snapshot.cursor;
    let mut cursor_style = snapshot.cursor_style;
    if let Some(blink) = ctx.cursor_blink {
        cursor_style.blinking = blink;
    }
    let show_block = matches!(cursor.shape, CursorShape::Block)
        && ctx.focused
        && (ctx.blink_on || !cursor_style.blinking);
    let cursor_info = snapshot.cursor_info(cursor_style.blinking);

    let mut rows = Vec::with_capacity(snapshot.rows.len());
    for (row_idx, cells) in snapshot.rows.iter().enumerate() {
        let grid_line = row_idx as i32 - snapshot.display_offset as i32;
        let mut row = Vec::with_capacity(cells.len());
        for (col, cell) in cells.iter().enumerate() {
            let point = Point::new(Line(grid_line), Column(col));
            let is_sel = snapshot
                .selection
                .as_ref()
                .is_some_and(|s| in_selection(point, s));
            let is_cursor = show_block
                && point.line == cursor.point.line
                && point.column == cursor.point.column;

            let pair = palette.resolve(
                colors,
                cell.fg,
                cell.bg,
                cell.flags,
                ctx.bold_color,
                ctx.min_contrast,
                ctx.faint_opacity,
            );
            let (mut fg, mut bg) = (pair.fg, pair.bg);
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            // `search-foreground`/`search-selected-foreground` recolor the
            // matched glyph — Ghostty defaults them to black on the
            // golden/peach fills below; `cell-*` resolves against the
            // cell's own colors. Selection/cursor overrides still win.
            {
                let in_active = ctx
                    .search_active
                    .iter()
                    .any(|&(c0, c1, r)| r == row_idx && col >= c0 && col < c1);
                let in_match = in_active
                    || ctx
                        .search_matches
                        .iter()
                        .any(|&(c0, c1, r)| r == row_idx && col >= c0 && col < c1);
                if in_match {
                    let spec = if in_active {
                        ctx.search_colors.selected_foreground
                    } else {
                        ctx.search_colors.foreground
                    };
                    fg = spec
                        .map(|s| s.resolve(fg, bg))
                        .unwrap_or(SearchColors::BLACK);
                }
            }
            if is_sel {
                // Reference semantics: `selection-invert-fg-bg` always swaps;
                // otherwise each channel takes its configured color or inverts
                // the opposite channel — so the default is always readable.
                let (of, ob) = (fg, bg);
                if ctx.selection_invert {
                    fg = ob;
                    bg = of;
                } else {
                    fg = palette.selection_fg.unwrap_or(ob);
                    bg = palette.selection_bg.unwrap_or(of);
                }
            }
            if is_cursor {
                let (of, ob) = (fg, bg);
                // `cursor-text` wins, then `cursor-invert-fg-bg`'s swap;
                // neither = the glyph keeps its own fg under the block.
                // `cell-*` values resolve against the cell's own colors.
                if let Some(ct) = ctx.cursor_text {
                    fg = ct.resolve(of, ob);
                } else if ctx.cursor_invert_fg_bg {
                    fg = bg;
                }
                let cc = ctx
                    .cursor_color
                    .map(|s| s.resolve(of, ob))
                    .unwrap_or_else(|| palette.named(colors, NamedColor::Cursor));
                bg = if ctx.cursor_opacity < 1.0 {
                    lerp_rgb(bg, cc, ctx.cursor_opacity)
                } else {
                    cc
                };
            }

            row.push(CellData {
                text: cell_text(cell),
                style: StyleKey {
                    fg,
                    bg,
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    deco: deco_bits(cell, ctx.link_osc8),
                    ul_color: cell.underline_color().map(|c| palette.lookup(colors, c)),
                },
            });
        }
        rows.push(row);
    }
    (
        Grid {
            rows,
            num_cols: snapshot.num_cols,
        },
        cursor_info,
    )
}

// ---------------------------------------------------------------------------
// Draw: runs → fills / glyph runs / decorations / cursor / overlays
// ---------------------------------------------------------------------------

fn col_x(pad: f32, cw: f32, col: usize) -> f32 {
    pad + col as f32 * cw
}
fn row_y(pad: f32, ch: f32, row: usize) -> f32 {
    pad + row as f32 * ch
}

/// Fill rect with edges snapped to device pixels. Frame/pad origins land on
/// fractional coordinates (e.g. a half-pixel `rem/2`), and unaligned fill
/// edges anti-alias — two adjacent row rects then each blend their shared
/// edge against the base fill, leaving a hairline seam. Cell pitch is already
/// an integer, so flooring both edges keeps every tiled region contiguous
/// (cursor, decorations, and strokes keep their own sub-pixel geometry).
fn rect(x: f32, y: f32, w: f32, h: f32) -> UiRect {
    let x0 = x.floor();
    let y0 = y.floor();
    let x1 = (x + w).floor();
    let y1 = (y + h).floor();
    UiRect::new(
        UiPoint::new(x0, y0),
        UiSize::new((x1 - x0).max(0.0), (y1 - y0).max(0.0)),
    )
}

fn subpixel_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> UiRect {
    UiRect::new(
        UiPoint::new(x0, y0),
        UiSize::new((x1 - x0).max(0.0), (y1 - y0).max(0.0)),
    )
}

/// Split a row into same-style runs; `break_cell` additionally splits
/// at that column and the one after (the `font-shaping-break = cursor`
/// cut — a ligature can never span the cursor cell).
fn style_runs(row: &[CellData], break_cell: Option<usize>) -> Vec<(usize, usize, StyleKey)> {
    let mut runs = Vec::new();
    let mut start = 0usize;
    for (i, cell) in row.iter().enumerate().skip(1) {
        let cut = break_cell.is_some_and(|c| i == c || i == c + 1);
        if cell.style != row[start].style || cut {
            runs.push((start, i, row[start].style));
            start = i;
        }
    }
    if !row.is_empty() {
        runs.push((start, row.len(), row[start].style));
    }
    runs
}

/// Draw one frame into `cx` from an owned terminal snapshot.
#[allow(clippy::too_many_lines)]
/// Draw the terminal grid. `underlay`, when given, paints between the cell
/// backgrounds/highlights and the text layer — used for z<0 kitty images.
/// Returns the harvested [`CursorInfo`] and, when the cursor lies inside the
/// visible viewport, its `(rect, resolved_color)` for custom shaders (#54).
pub fn draw_term(
    cx: &mut Cx,
    snapshot: &TermSnapshot,
    ctx: &mut DrawContext<'_>,
    underlay: &mut dyn FnMut(&mut Cx),
) -> (CursorInfo, Option<(UiRect, Rgb)>) {
    let m = ctx.fonts.metrics;
    let (cw, ch, padx, pady) = (m.cell_w, m.cell_h, ctx.pad_x, ctx.pad_y);

    let (grid, cursor) = harvest(snapshot, ctx);
    let mode = snapshot.mode;
    let palette = ctx.palette;

    // -- Background fill ---------------------------------------------------
    // `unfocused-split-fill` swaps only the pane's base fill; the
    // cell-skip compare stays against the theme background so unstyled
    // cells still let the unfocused fill show through.
    let theme_bg = palette.background;
    let default_bg = if !ctx.focused {
        ctx.unfocused_fill.unwrap_or(theme_bg)
    } else {
        theme_bg
    };
    cx.fill(
        rect(0.0, 0.0, ctx.width, ctx.height),
        working_alpha(default_bg, ctx.bg_opacity),
    );

    // -- `background-image` under the grid --------------------------------
    // Over the base fill, under cell backgrounds: cells on the default
    // bg skip their own fill so the image shows through unstyled text.
    if let Some(bg) = ctx.bg_image.clone() {
        let pattern = ImagePattern::new(bg.image)
            .transform(bg.transform)
            .extend(bg.extend, bg.extend)
            .sampling(Sampling::default());
        if bg.opacity < 1.0 {
            cx.layer(Layer::opacity(bg.opacity), |r| {
                r.fill(rect(0.0, 0.0, ctx.width, ctx.height), pattern);
            });
        } else {
            cx.fill(rect(0.0, 0.0, ctx.width, ctx.height), pattern);
        }
    }

    for (row_i, row) in grid.rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let y = row_y(pady, ch, row_i);
        for (start, end, style) in style_runs(row, None) {
            // Cells on the default bg are covered by the base fill — skipping
            // them keeps explicit backgrounds opaque over a translucent base.
            if style.bg == theme_bg {
                continue;
            }
            let x = col_x(padx, cw, start);
            let w = (end - start) as f32 * cw;
            let bgc = style.bg;
            cx.fill(rect(x, y, w, ch), working_alpha(bgc, ctx.cell_bg_opacity));
        }
    }

    // -- `window-padding-color`: edge colors extended into the padding --
    if ctx.pad_mode != crate::config::WindowPaddingColor::Background {
        paint_pad_extend(cx, snapshot, &grid, theme_bg, ctx);
    }

    // -- Search highlights --------------------------------------------------
    for &(c0, c1, r) in ctx.search_matches {
        let active = ctx.search_active.contains(&(c0, c1, r));
        let spec = if active {
            ctx.search_colors.selected_background
        } else {
            ctx.search_colors.background
        };
        let color = match spec {
            Some(crate::config::CellColor::Rgb(c)) => c,
            Some(spec) => grid
                .rows
                .get(r)
                .and_then(|row| row.get(c0))
                .map(|cd| spec.resolve(cd.style.fg, cd.style.bg))
                .unwrap_or(theme_bg),
            None => {
                if active {
                    SearchColors::SELECTED_BG
                } else {
                    SearchColors::CANDIDATE_BG
                }
            }
        };
        cx.fill(
            rect(
                col_x(padx, cw, c0),
                row_y(pady, ch, r),
                (c1 - c0) as f32 * cw,
                ch,
            ),
            working(color),
        );
    }

    // -- Images below text --------------------------------------------------
    underlay(cx);

    // -- Text ---------------------------------------------------------------
    for (row_i, row) in grid.rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let baseline_y = row_y(pady, ch, row_i) + m.baseline;
        let break_cell =
            (ctx.shaping_break_cursor && row_i as i32 == cursor.row).then_some(cursor.col);
        for (start, end, style) in style_runs(row, break_cell) {
            draw_text_run(
                cx, row, start, end, style, row_i, padx, pady, baseline_y, ctx,
            );
            draw_decorations(cx, start, end, style, row_i, padx, ch, baseline_y, ctx);
        }
    }

    // -- Ctrl-hover link underline -------------------------------------------
    if !ctx.hover_link.is_empty() {
        let hover_line = working_alpha(palette.accent, 0.85);
        for &(c0, c1, row) in ctx.hover_link {
            let x = col_x(padx, cw, c0);
            let y = row_y(pady, ch, row);
            cx.fill(
                rect(x, y + ch - 1.5, (c1 - c0) as f32 * cw, 1.5),
                hover_line,
            );
        }
    }

    // -- URL hints ------------------------------------------------------------
    if !ctx.hints.is_empty() || !ctx.hint_digits.is_empty() {
        let chip_bg = working(palette.accent);
        let span_line = working_alpha(palette.accent, 0.6);
        for h in ctx.hints {
            let label = h.label.to_string();
            let w = label.chars().count() as f32 * cw;
            for &(c0, c1, row) in &h.segments {
                let x = col_x(padx, cw, c0);
                let y = row_y(pady, ch, row);
                let span_w = (c1 - c0) as f32 * cw;
                cx.fill(rect(x, y + ch - 1.5, span_w, 1.5), span_line);
            }
            let &(bc, _, brow) = &h.segments[0];
            let x = col_x(padx, cw, bc);
            let y = row_y(pady, ch, brow);
            cx.fill(rect(x, y, w, ch), chip_bg);
            draw_chip_text(cx, &label, x, y + m.baseline, palette.accent_fg, ctx);
        }
        if !ctx.hint_digits.is_empty() {
            let label = format!("open: {}", ctx.hint_digits);
            let y = ctx.height - ch - 4.0;
            let w = label.chars().count() as f32 * cw;
            cx.fill(rect(4.0, y, w, ch), chip_bg);
            draw_chip_text(cx, &label, 4.0, y + m.baseline, palette.accent_fg, ctx);
        }
    }

    // -- Cursor --------------------------------------------------------------
    let cursor_uniform = draw_cursor(cx, &grid, &cursor, ctx, mode);

    // -- IME preedit ----------------------------------------------------------
    let preedit = ctx.preedit.clone();
    if let Some((text, caret)) = preedit {
        draw_preedit(cx, &text, caret, &cursor, ctx);
    }

    // -- Scrollbar ------------------------------------------------------------
    draw_scrollbar(cx, ctx);

    // -- Bell flash -----------------------------------------------------------
    if ctx.bell_flash > 0.0 {
        cx.fill(
            rect(0.0, 0.0, ctx.width, ctx.height),
            working_alpha(
                ctx.bell_color.unwrap_or(ctx.palette.foreground),
                ctx.bell_flash,
            ),
        );
    }

    // -- Bell border ----------------------------------------------------------
    if ctx.bell_border {
        cx.stroke(
            rect(
                1.5,
                1.5,
                (ctx.width - 3.0).max(0.0),
                (ctx.height - 3.0).max(0.0),
            ),
            StrokeStyle::new(3.0),
            working(ctx.bell_color.unwrap_or(ctx.palette.accent)),
        );
    }

    // -- OSC 9;4 progress (`progress-style`) ----------------------------------
    if let Some((state, pct)) = ctx.progress {
        let (color, frac, alpha) = match state {
            2 => (palette.at(9), f32::from(pct).min(100.0) / 100.0, 0.9),
            3 => (palette.accent, 1.0, 0.45),
            4 => (palette.at(11), f32::from(pct).min(100.0) / 100.0, 0.9),
            _ => (palette.accent, f32::from(pct).min(100.0) / 100.0, 0.9),
        };
        cx.fill(
            rect(0.0, ctx.height - 3.0, ctx.width * frac, 3.0),
            working_alpha(color, alpha),
        );
    }

    (cursor, cursor_uniform)
}

/// Shape one style run through the host's font collection and emit one scene
/// `GlyphRun` per run the provider split it into. Provider fallback replaces
/// the old hand-rolled coverage cascade; per-cluster cell anchoring keeps every
/// glyph at its grid position (ligatures included). Single-scalar box-drawing,
/// block-element, and Braille cells are split out and drawn procedurally so
/// they cover the exact cell geometry without font-metric drift.
#[allow(clippy::too_many_arguments)]
fn draw_text_run(
    cx: &mut Cx,
    row: &[CellData],
    start: usize,
    end: usize,
    style: StyleKey,
    row_i: usize,
    padx: f32,
    pady: f32,
    baseline_y: f32,
    ctx: &mut DrawContext<'_>,
) {
    let cw = ctx.fonts.metrics.cell_w;
    let cell_h = ctx.fonts.metrics.cell_h;
    let cell_y = row_y(pady, cell_h, row_i);
    let paint = working(style.fg);

    let mut sub_start = start;
    for col in start..end {
        if let Some(ch) = crate::boxdraw::procedural_char(&row[col].text) {
            if sub_start < col {
                draw_shaped_subrun(cx, row, sub_start, col, style, padx, baseline_y, paint, ctx);
            }
            crate::boxdraw::draw_cell(cx, ch, col_x(padx, cw, col), cell_y, cw, cell_h, paint);
            sub_start = col + 1;
        }
    }
    if sub_start < end {
        draw_shaped_subrun(cx, row, sub_start, end, style, padx, baseline_y, paint, ctx);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_shaped_subrun(
    cx: &mut Cx,
    row: &[CellData],
    start: usize,
    end: usize,
    style: StyleKey,
    padx: f32,
    baseline_y: f32,
    paint: WorkingColor,
    ctx: &mut DrawContext<'_>,
) {
    // Sub-run text plus a byte-offset → grid column map the clusters anchor to.
    let mut text = String::new();
    let mut cell_marks: Vec<(usize, usize)> = Vec::with_capacity(end - start);
    for (k, cell) in row[start..end].iter().enumerate() {
        cell_marks.push((text.len(), start + k));
        text.push_str(&cell.text);
    }
    if text.is_empty() {
        return;
    }

    let shaped = ctx.fonts.shape_run(&text, style.bold, style.italic);
    let cw = ctx.fonts.metrics.cell_w;
    let mut glyphs: Vec<Glyph> = Vec::new();

    for run in shaped.runs() {
        glyphs.clear();

        // Anchor each cluster's pen at the cell its text range starts in,
        // then advance the pen inside the cluster — a ligature spanning
        // cells keeps its shaped geometry, wide chars stay on their cell.
        let mut mark_idx = 0usize;
        let mut cur_col = start;
        let mut pen = 0.0f32;
        for cluster in run.clusters() {
            let cs = cluster.text_range.start;
            while mark_idx + 1 < cell_marks.len() && cell_marks[mark_idx + 1].0 <= cs {
                mark_idx += 1;
            }
            let col = cell_marks[mark_idx].1;
            if col != cur_col {
                cur_col = col;
                pen = 0.0;
            }
            let cell_x = col_x(padx, cw, col);
            for g in run.glyphs_for_cluster(cluster) {
                glyphs.push(Glyph {
                    id: g.id,
                    x: cell_x + pen + g.x,
                    y: g.y,
                });
                pen += g.advance;
            }
        }
        if glyphs.is_empty() {
            continue;
        }

        let font = ctx.fonts.font(run.font());
        let synthesis = run.synthesis();
        let shear_x = if ctx.font_synthetic_italic {
            synthesis.skew.map_or(0.0, |deg| (-deg).to_radians().tan())
        } else {
            0.0
        };
        let transform = Affine2::new(1.0, 0.0, shear_x, 1.0, 0.0, baseline_y);
        let out = GlyphRun {
            font,
            size: run.font_size(),
            coords: run
                .coords()
                .iter()
                .map(|bits| f32::from(*bits) / 16384.0)
                .collect(),
            glyphs: Arc::from(glyphs.as_slice()),
            style: GlyphStyle::Fill,
        };
        cx.transform(transform, |r| r.glyphs(out.clone(), paint));

        let synth_dx: f32 = if synthesis.embolden && ctx.font_synthetic_bold {
            0.6
        } else {
            0.0
        };
        let dx = synth_dx.max(ctx.font_thicken);
        if dx > 0.0 {
            cx.transform(Affine2::translate(dx, baseline_y), |r| {
                r.glyphs(out.clone(), paint);
            });
        }
    }
}

/// Underline + strikethrough for one style run.
#[allow(clippy::too_many_arguments)]
fn draw_decorations(
    cx: &mut Cx,
    start: usize,
    end: usize,
    style: StyleKey,
    _row_i: usize,
    padx: f32,
    _ch: f32,
    baseline_y: f32,
    ctx: &mut DrawContext<'_>,
) {
    let m = ctx.fonts.metrics;
    let cw = m.cell_w;
    let x = col_x(padx, cw, start);
    let w = (end - start) as f32 * cw;
    let paint = working(style.ul_color.unwrap_or(style.fg));

    let stroke_w = (m.stroke * ctx.underline_adjust.1).max(1.0);
    let underline_y = baseline_y + m.underline_pos + ctx.underline_adjust.0;
    let band = |y: f32| subpixel_rect(x, y - stroke_w / 2.0, x + w, y + stroke_w / 2.0);

    if style.deco & DECO_UNDERLINE != 0 {
        cx.fill(band(underline_y), paint);
    }
    if style.deco & DECO_DOUBLE != 0 {
        for dy in [0.0, stroke_w * 2.0] {
            cx.fill(band(underline_y + dy), paint);
        }
    }
    if style.deco & DECO_CURL != 0 {
        let mut p = Path::builder().move_to(UiPoint::new(x, underline_y));
        let period = cw * 0.9;
        let amp = (m.stroke * 1.2).max(1.5);
        let mut xx = x;
        let mut up = true;
        while xx < x + w {
            let nx = (xx + period / 2.0).min(x + w);
            let ny = if up {
                underline_y - amp
            } else {
                underline_y + amp * 0.4
            };
            p = p.quad_to(
                UiPoint::new((xx + nx) / 2.0, ny),
                UiPoint::new(nx, underline_y),
            );
            xx = nx;
            up = !up;
        }
        cx.stroke(p.build(), StrokeStyle::new(stroke_w).cap(Cap::Butt), paint);
    }
    if style.deco & (DECO_DOTTED | DECO_DASHED) != 0 {
        let dash = if style.deco & DECO_DOTTED != 0 {
            vec![0.0, stroke_w * 2.2]
        } else {
            vec![stroke_w * 3.0, stroke_w * 2.0]
        };
        cx.stroke(
            CanvasLine::new(
                UiPoint::new(x, underline_y),
                UiPoint::new(x + w, underline_y),
            ),
            StrokeStyle::new(stroke_w).dash(dash, 0.0),
            paint,
        );
    }
    if style.deco & DECO_STRIKE != 0 {
        let y = baseline_y - m.strikeout_pos - ctx.strikethrough_adjust.0;
        let w_stroke = (m.stroke * ctx.strikethrough_adjust.1).max(1.0);
        cx.fill(
            subpixel_rect(x, y - w_stroke / 2.0, x + w, y + w_stroke / 2.0),
            paint,
        );
    }
}

/// Draw the cursor over its cell, returning `(cursor_rect, resolved_color)`
/// when the cursor lies inside the visible viewport.
fn draw_cursor(
    cx: &mut Cx,
    grid: &Grid,
    cursor: &CursorInfo,
    ctx: &mut DrawContext<'_>,
    _mode: TermMode,
) -> Option<(UiRect, Rgb)> {
    if cursor.row < 0 || cursor.row as usize >= ctx.scroll.screen_lines {
        return None;
    }
    let m = ctx.fonts.metrics;
    let (cw, ch, padx, pady) = (m.cell_w, m.cell_h, ctx.pad_x, ctx.pad_y);
    let row = cursor.row as usize;
    let x = col_x(padx, cw, cursor.col);
    let y = row_y(pady, ch, row);
    let resolved_rgb = match ctx.cursor_color {
        Some(spec) => grid
            .rows
            .get(row)
            .and_then(|r| r.get(cursor.col))
            .map_or(ctx.palette.cursor, |cd| {
                spec.resolve(cd.style.fg, cd.style.bg)
            }),
        None => ctx.palette.cursor,
    };
    let paint = working(ctx.palette.cursor);

    let cursor_rect = match cursor.shape {
        CursorShape::Hidden => return None,
        CursorShape::Block => {
            if !ctx.focused {
                let r = subpixel_rect(x + 0.5, y + 0.5, x + cw - 0.5, y + ch - 0.5);
                cx.stroke(r, StrokeStyle::new(1.0), paint);
            }
            UiRect::new(UiPoint::new(x, y), UiSize::new(cw, ch))
        }
        CursorShape::Underline => {
            let t = (3.0 * ctx.cursor_thickness * ctx.cursor_height).clamp(1.0, ch);
            if ctx.blink_on || !cursor.blinking {
                cx.fill(rect(x, y + ch - t, cw, t), paint);
            }
            UiRect::new(UiPoint::new(x, y + ch - t), UiSize::new(cw, t))
        }
        CursorShape::Beam => {
            let t = (2.0 * ctx.cursor_thickness).max(1.0);
            let h = (ch * ctx.cursor_height).min(ch);
            if ctx.blink_on || !cursor.blinking {
                cx.fill(rect(x, y + ch - h, t, h), paint);
            }
            UiRect::new(UiPoint::new(x, y + ch - h), UiSize::new(t, h))
        }
        CursorShape::HollowBlock => {
            let r = subpixel_rect(x + 0.5, y + 0.5, x + cw - 0.5, y + ch - 0.5);
            cx.stroke(r, StrokeStyle::new(1.0), paint);
            UiRect::new(UiPoint::new(x, y), UiSize::new(cw, ch))
        }
    };
    Some((cursor_rect, resolved_rgb))
}

/// IME preedit drawn at the caret with an underline.
fn draw_preedit(
    cx: &mut Cx,
    text: &str,
    _caret: usize,
    cursor: &CursorInfo,
    ctx: &mut DrawContext<'_>,
) {
    if text.is_empty() || cursor.row < 0 {
        return;
    }
    let m = ctx.fonts.metrics;
    let (cw, ch, padx, pady) = (m.cell_w, m.cell_h, ctx.pad_x, ctx.pad_y);
    let baseline_y = row_y(pady, ch, cursor.row as usize) + m.baseline;
    let x0 = col_x(padx, cw, cursor.col);

    let shaped = ctx.fonts.shape_run(text, false, false);
    let paint = working(ctx.palette.foreground);

    let mut pen = 0.0f32;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut glyphs: Vec<Glyph> = Vec::new();
    for run in shaped.runs() {
        let start = glyphs.len();
        for cluster in run.clusters() {
            for g in run.glyphs_for_cluster(cluster) {
                glyphs.push(Glyph {
                    id: g.id,
                    x: x0 + pen + g.x,
                    y: g.y,
                });
                pen += g.advance;
            }
        }
        runs.push((start, glyphs.len()));
    }

    let w = pen.max(cw);
    cx.fill(
        rect(x0, baseline_y - m.baseline, w, ch),
        working_alpha(
            ctx.palette
                .selection_bg
                .unwrap_or_else(|| lerp_rgb(ctx.palette.background, ctx.palette.foreground, 0.15)),
            0.8,
        ),
    );

    for (idx, run) in shaped.runs().iter().enumerate() {
        let (start, end) = runs[idx];
        let font = ctx.fonts.font(run.font());
        let out = GlyphRun {
            font,
            size: run.font_size(),
            coords: run
                .coords()
                .iter()
                .map(|bits| f32::from(*bits) / 16384.0)
                .collect(),
            glyphs: Arc::from(&glyphs[start..end]),
            style: GlyphStyle::Fill,
        };
        cx.transform(Affine2::translate(0.0, baseline_y), |r| {
            r.glyphs(out, paint);
        });
    }
    cx.stroke(
        CanvasLine::new(
            UiPoint::new(x0, baseline_y + m.underline_pos),
            UiPoint::new(x0 + w, baseline_y + m.underline_pos),
        ),
        StrokeStyle::new(1.0),
        paint,
    );
}

/// Small text drawn inside a chip — same `shape_run` + `GlyphRun` path
/// as the IME preedit, without the underline stroke.
fn draw_chip_text(
    cx: &mut Cx,
    text: &str,
    x0: f32,
    baseline_y: f32,
    color: Rgb,
    ctx: &mut DrawContext<'_>,
) {
    let shaped = ctx.fonts.shape_run(text, false, false);
    let paint = working(color);
    let mut pen = 0.0f32;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut glyphs: Vec<Glyph> = Vec::new();
    for run in shaped.runs() {
        let start = glyphs.len();
        for cluster in run.clusters() {
            for g in run.glyphs_for_cluster(cluster) {
                glyphs.push(Glyph {
                    id: g.id,
                    x: x0 + pen + g.x,
                    y: g.y,
                });
                pen += g.advance;
            }
        }
        runs.push((start, glyphs.len()));
    }
    for (idx, run) in shaped.runs().iter().enumerate() {
        let (start, end) = runs[idx];
        let font = ctx.fonts.font(run.font());
        let out = GlyphRun {
            font,
            size: run.font_size(),
            coords: run
                .coords()
                .iter()
                .map(|bits| f32::from(*bits) / 16384.0)
                .collect(),
            glyphs: Arc::from(&glyphs[start..end]),
            style: GlyphStyle::Fill,
        };
        cx.transform(Affine2::translate(0.0, baseline_y), |r| {
            r.glyphs(out, paint);
        });
    }
}

/// Thin scrollbar at the right edge when scrollback exists.
fn draw_scrollbar(cx: &mut Cx, ctx: &DrawContext<'_>) {
    let s = &ctx.scroll;
    if s.history_size == 0 {
        return;
    }
    let total = s.history_size + s.screen_lines;
    let frac = s.screen_lines as f32 / total as f32;
    // display_offset counts lines scrolled back; 0 = live bottom.
    let thumb_top = (s.history_size - s.display_offset) as f32 / total as f32;
    let track_h = ctx.height;
    let bar_h = (track_h * frac).max(24.0);
    let bar_y = (track_h - bar_h) * thumb_top / (1.0 - frac).max(f32::EPSILON);
    cx.fill(
        rect(
            ctx.width - 7.0,
            bar_y.clamp(0.0, (track_h - bar_h).max(0.0)),
            5.0,
            bar_h,
        ),
        working_alpha(ctx.palette.foreground, 0.36),
    );
}

// ---------------------------------------------------------------------------
// `window-padding-color`: edge cell colors extended into the padding
// ---------------------------------------------------------------------------

/// May the vertical (top/bottom) padding bands take the nearest row's
/// color? `background` never extends; `extend-always` always does;
/// `extend` vetoes on the primary screen when the nearest row has any
/// default-background cells, is a prompt row, or has a powerline
/// glyph — the alternate screen always extends.
pub(crate) fn pad_vertical_ok(
    mode: crate::config::WindowPaddingColor,
    alt_screen: bool,
    has_default_bg: bool,
    is_prompt: bool,
    has_powerline: bool,
) -> bool {
    match mode {
        crate::config::WindowPaddingColor::Background => false,
        crate::config::WindowPaddingColor::ExtendAlways => true,
        crate::config::WindowPaddingColor::Extend => {
            alt_screen || !(has_default_bg || is_prompt || has_powerline)
        }
    }
}

/// Paint the padding strips with the adjacent cells' colors
/// (`window-padding-color = extend|extend-always`).
fn paint_pad_extend(
    cx: &mut Cx,
    snapshot: &TermSnapshot,
    grid: &Grid,
    theme_bg: Rgb,
    ctx: &DrawContext<'_>,
) {
    let m = ctx.fonts.metrics;
    let (cw, ch, padx, pady) = (m.cell_w, m.cell_h, ctx.pad_x, ctx.pad_y);
    let alt = snapshot.mode.contains(TermMode::ALT_SCREEN);
    let cols = snapshot.columns;

    // Side strips: each row takes its edge cell's background.
    let grid_right = col_x(padx, cw, grid.num_cols);
    for (row_i, row) in grid.rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let y = row_y(pady, ch, row_i);
        if padx > 0.0 {
            let bg = row[0].style.bg;
            if bg != theme_bg {
                cx.fill(
                    rect(0.0, y, padx, ch),
                    working_alpha(bg, ctx.cell_bg_opacity),
                );
            }
        }
        if grid_right < ctx.width {
            let bg = row[row.len() - 1].style.bg;
            if bg != theme_bg {
                cx.fill(
                    rect(grid_right, y, ctx.width - grid_right, ch),
                    working_alpha(bg, ctx.cell_bg_opacity),
                );
            }
        }
    }

    // Top/bottom bands: per-column extension of the nearest row's bg.
    let last = grid.rows.len().saturating_sub(1);
    for (row_i, band_top) in [(0usize, 0.0f32), (last, row_y(pady, ch, last) + ch)] {
        let h = if row_i == 0 {
            pady
        } else {
            ctx.height - band_top
        };
        if h <= 0.0 {
            continue;
        }
        let Some(row) = grid.rows.get(row_i) else {
            continue;
        };
        if row.is_empty() {
            continue;
        }
        let has_default = style_runs(row, None)
            .iter()
            .any(|(_, _, s)| s.bg == theme_bg);
        let meta = snapshot.row_meta.get(row_i).copied().unwrap_or(RowMeta {
            prompt: false,
            powerline: false,
        });
        let is_prompt = meta.prompt;
        let powerline = meta.powerline;
        if !pad_vertical_ok(ctx.pad_mode, alt, has_default, is_prompt, powerline) {
            continue;
        }
        for (start, end, style) in style_runs(row, None) {
            if style.bg == theme_bg {
                continue;
            }
            let x = col_x(padx, cw, start);
            let w = (end - start) as f32 * cw;
            cx.fill(
                rect(x, band_top, w, h),
                working_alpha(style.bg, ctx.cell_bg_opacity),
            );
        }
        // Corners take the corner cell's color so the padding is one
        // contiguous fill from the grid out to the frame edges.
        if padx > 0.0 {
            for (cell, x0, w0) in [
                (&row[0], 0.0_f32, padx),
                (
                    &row[cols.min(row.len()).saturating_sub(1)],
                    grid_right,
                    ctx.width - grid_right,
                ),
            ] {
                if cell.style.bg != theme_bg {
                    cx.fill(
                        rect(x0, band_top, w0, h),
                        working_alpha(cell.style.bg, ctx.cell_bg_opacity),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WindowPaddingColor;

    #[test]
    fn pad_vertical_veto_matrix() {
        // `background` never extends; `extend-always` always does.
        assert!(!pad_vertical_ok(
            WindowPaddingColor::Background,
            true,
            false,
            false,
            false
        ));
        assert!(pad_vertical_ok(
            WindowPaddingColor::ExtendAlways,
            false,
            true,
            true,
            true
        ));
        // `extend`: alternate screen always extends.
        assert!(pad_vertical_ok(
            WindowPaddingColor::Extend,
            true,
            true,
            true,
            true
        ));
        // Primary screen: veto on any default-bg cell, prompt row, or
        // powerline glyph.
        assert!(!pad_vertical_ok(
            WindowPaddingColor::Extend,
            false,
            true,
            false,
            false
        ));
        assert!(!pad_vertical_ok(
            WindowPaddingColor::Extend,
            false,
            false,
            true,
            false
        ));
        assert!(!pad_vertical_ok(
            WindowPaddingColor::Extend,
            false,
            false,
            false,
            true
        ));
        // A fully-colored non-prompt row extends.
        assert!(pad_vertical_ok(
            WindowPaddingColor::Extend,
            false,
            false,
            false,
            false
        ));
    }
}
