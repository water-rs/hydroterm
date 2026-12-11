//! Procedural cell-exact vector rendering for Unicode Box Drawing
//! (`U+2500..=U+257F`), Block Elements (`U+2580..=U+259F`), and Braille
//! Patterns (`U+2800..=U+28FF`).
//!
//! Drawing these ranges directly onto the canvas with snapped cell bounds
//! eliminates font-metric mismatches, vertical drift, and hairline seams
//! between adjacent cells (borders, TUI panels, progress bars, and `btop`
//! Braille graphs).

use waterui::canvas::{Cap, Cx, Path, StrokeStyle};
use waterui::color::WorkingColor;
use waterui::layout::{Point as UiPoint, Rect as UiRect, Size as UiSize};

/// Cubic Bézier handle ratio for a 90° circular arc: `4 * (sqrt(2) - 1) / 3`.
const ARC_KAPPA: f32 = 0.552_284_8;

/// Whether `ch` belongs to one of the procedurally rendered Unicode blocks:
/// Box Drawing (`U+2500..=U+257F`), Block Elements (`U+2580..=U+259F`), or
/// Braille Patterns (`U+2800..=U+28FF`).
#[inline]
pub fn is_procedural(ch: char) -> bool {
    matches!(ch, '\u{2500}'..='\u{259F}' | '\u{2800}'..='\u{28FF}')
}

/// If `text` is a single Unicode scalar (no trailing zero-width combining
/// characters) in a procedurally rendered block, return that scalar.
#[inline]
pub fn procedural_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && is_procedural(ch)).then_some(ch)
}

/// Render one procedural box-drawing, block-element, or Braille cell covering
/// `[x, x + cw] × [y, y + ch]`.
pub fn draw_cell(cx: &mut Cx, ch: char, x: f32, y: f32, cw: f32, cell_h: f32, paint: WorkingColor) {
    draw_cell_into(cx, ch, x, y, cw, cell_h, paint);
}

trait DrawSink {
    fn fill_rect(&mut self, rect: UiRect, color: WorkingColor);
    fn fill_path(&mut self, path: Path, color: WorkingColor);
    fn stroke_path(&mut self, path: Path, style: StrokeStyle, color: WorkingColor);
}

impl DrawSink for Cx {
    fn fill_rect(&mut self, rect: UiRect, color: WorkingColor) {
        self.fill(rect, color);
    }

    fn fill_path(&mut self, path: Path, color: WorkingColor) {
        self.fill(path, color);
    }

    fn stroke_path(&mut self, path: Path, style: StrokeStyle, color: WorkingColor) {
        self.stroke(path, style, color);
    }
}

/// Snapped cell bounds and shared stroke geometry derived from the cell pitch.
#[derive(Clone, Copy, Debug)]
struct CellGeom {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    w: f32,
    h: f32,
    light: f32,
    /// Light vertical bar `[vx_l0, vx_l1]`.
    vx_l0: f32,
    vx_l1: f32,
    /// Heavy vertical bar `[vx_h0, vx_h1]`.
    vx_h0: f32,
    vx_h1: f32,
    /// Double vertical rails: left `[vx_d0, vx_d0 + light]`, right `[vx_d1, vx_d1 + light]`.
    vx_d0: f32,
    vx_d1: f32,
    /// Light horizontal bar `[hy_l0, hy_l1]`.
    hy_l0: f32,
    hy_l1: f32,
    /// Heavy horizontal bar `[hy_h0, hy_h1]`.
    hy_h0: f32,
    hy_h1: f32,
    /// Double horizontal rails: top `[hy_d0, hy_d0 + light]`, bottom `[hy_d1, hy_d1 + light]`.
    hy_d0: f32,
    hy_d1: f32,
}

impl CellGeom {
    fn new(x: f32, y: f32, cw: f32, ch: f32) -> Self {
        let x0 = x.floor();
        let y0 = y.floor();
        let x1 = (x + cw).floor();
        let y1 = (y + ch).floor();
        let w = (x1 - x0).max(1.0);
        let h = (y1 - y0).max(1.0);

        let light = (cw / 8.0).clamp(1.0, 2.0).round().min(w).min(h);
        let heavy = (light * 2.0).min(w).min(h);

        let vx_l0 = x0 + ((w - light) * 0.5).floor();
        let vx_l1 = vx_l0 + light;
        let vx_h0 = x0 + ((w - heavy) * 0.5).floor();
        let vx_h1 = vx_h0 + heavy;
        let vx_d0 = (vx_l0 - light).max(x0);
        let vx_d1 = (vx_l0 + light).min(x1 - light).max(x0);

        let hy_l0 = y0 + ((h - light) * 0.5).floor();
        let hy_l1 = hy_l0 + light;
        let hy_h0 = y0 + ((h - heavy) * 0.5).floor();
        let hy_h1 = hy_h0 + heavy;
        let hy_d0 = (hy_l0 - light).max(y0);
        let hy_d1 = (hy_l0 + light).min(y1 - light).max(y0);

        Self {
            x0,
            y0,
            x1,
            y1,
            w,
            h,
            light,
            vx_l0,
            vx_l1,
            vx_h0,
            vx_h1,
            vx_d0,
            vx_d1,
            hy_l0,
            hy_l1,
            hy_h0,
            hy_h1,
            hy_d0,
            hy_d1,
        }
    }

    #[inline]
    fn frac_x(&self, num: u32, den: u32) -> f32 {
        self.x0 + (self.w * num as f32 / den as f32).round()
    }

    #[inline]
    fn frac_y(&self, num: u32, den: u32) -> f32 {
        self.y0 + (self.h * num as f32 / den as f32).round()
    }
}

#[inline]
fn rect_xy(x0: f32, y0: f32, x1: f32, y1: f32) -> UiRect {
    UiRect::new(
        UiPoint::new(x0, y0),
        UiSize::new((x1 - x0).max(0.0), (y1 - y0).max(0.0)),
    )
}

#[inline]
fn fill_box<S: DrawSink>(sink: &mut S, x0: f32, y0: f32, x1: f32, y1: f32, color: WorkingColor) {
    if x1 > x0 && y1 > y0 {
        sink.fill_rect(rect_xy(x0, y0, x1, y1), color);
    }
}

#[inline]
fn with_alpha(mut color: WorkingColor, alpha: f32) -> WorkingColor {
    color.components[3] *= alpha;
    color
}

fn draw_cell_into<S: DrawSink>(
    sink: &mut S,
    ch: char,
    x: f32,
    y: f32,
    cw: f32,
    cell_h: f32,
    paint: WorkingColor,
) {
    let g = CellGeom::new(x, y, cw, cell_h);
    match ch {
        '\u{2500}'..='\u{257F}' => draw_box_drawing(sink, ch, &g, paint),
        '\u{2580}'..='\u{259F}' => draw_block_element(sink, ch, &g, paint),
        '\u{2800}'..='\u{28FF}' => draw_braille(sink, ch, &g, paint),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Box Drawing (U+2500..=U+257F)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Weight {
    None,
    Light,
    Heavy,
    Double,
}

#[derive(Clone, Copy, Debug)]
enum BoxGlyph {
    /// Orthogonal arms `(up, right, down, left)`.
    Arms(Weight, Weight, Weight, Weight),
    /// Dashed line: `(horizontal, heavy, count)`.
    Dash {
        horizontal: bool,
        heavy: bool,
        count: u8,
    },
    /// Rounded 90° corner arc.
    Arc(Corner),
    /// Full-cell diagonal(s): `(up_right_to_down_left, up_left_to_down_right)`.
    Diagonal(bool, bool),
}

#[derive(Clone, Copy, Debug)]
enum Corner {
    DownRight, // ╭ U+256D
    DownLeft,  // ╮ U+256E
    UpLeft,    // ╯ U+256F
    UpRight,   // ╰ U+2570
}

fn classify_box(ch: char) -> BoxGlyph {
    use BoxGlyph::{Arc, Arms, Dash, Diagonal};
    use Weight::{Double as D, Heavy as H, Light as L, None as N};
    match ch {
        '\u{2500}' => Arms(N, L, N, L), // ─
        '\u{2501}' => Arms(N, H, N, H), // ━
        '\u{2502}' => Arms(L, N, L, N), // │
        '\u{2503}' => Arms(H, N, H, N), // ┃
        '\u{2504}' => Dash {
            horizontal: true,
            heavy: false,
            count: 3,
        }, // ┄
        '\u{2505}' => Dash {
            horizontal: true,
            heavy: true,
            count: 3,
        }, // ┅
        '\u{2506}' => Dash {
            horizontal: false,
            heavy: false,
            count: 3,
        }, // ┆
        '\u{2507}' => Dash {
            horizontal: false,
            heavy: true,
            count: 3,
        }, // ┇
        '\u{2508}' => Dash {
            horizontal: true,
            heavy: false,
            count: 4,
        }, // ┈
        '\u{2509}' => Dash {
            horizontal: true,
            heavy: true,
            count: 4,
        }, // ┉
        '\u{250A}' => Dash {
            horizontal: false,
            heavy: false,
            count: 4,
        }, // ┊
        '\u{250B}' => Dash {
            horizontal: false,
            heavy: true,
            count: 4,
        }, // ┋
        '\u{250C}' => Arms(N, L, L, N), // ┌
        '\u{250D}' => Arms(N, H, L, N), // ┍
        '\u{250E}' => Arms(N, L, H, N), // ┎
        '\u{250F}' => Arms(N, H, H, N), // ┏
        '\u{2510}' => Arms(N, N, L, L), // ┐
        '\u{2511}' => Arms(N, N, L, H), // ┑
        '\u{2512}' => Arms(N, N, H, L), // ┒
        '\u{2513}' => Arms(N, N, H, H), // ┓
        '\u{2514}' => Arms(L, L, N, N), // └
        '\u{2515}' => Arms(L, H, N, N), // ┕
        '\u{2516}' => Arms(H, L, N, N), // ┖
        '\u{2517}' => Arms(H, H, N, N), // ┗
        '\u{2518}' => Arms(L, N, N, L), // ┘
        '\u{2519}' => Arms(L, N, N, H), // ┙
        '\u{251A}' => Arms(H, N, N, L), // ┚
        '\u{251B}' => Arms(H, N, N, H), // ┛
        '\u{251C}' => Arms(L, L, L, N), // ├
        '\u{251D}' => Arms(L, H, L, N), // ┝
        '\u{251E}' => Arms(H, L, L, N), // ┞
        '\u{251F}' => Arms(L, L, H, N), // ┟
        '\u{2520}' => Arms(H, L, H, N), // ┠
        '\u{2521}' => Arms(H, H, L, N), // ┡
        '\u{2522}' => Arms(L, H, H, N), // ┢
        '\u{2523}' => Arms(H, H, H, N), // ┣
        '\u{2524}' => Arms(L, N, L, L), // ┤
        '\u{2525}' => Arms(L, N, L, H), // ┥
        '\u{2526}' => Arms(H, N, L, L), // ┦
        '\u{2527}' => Arms(L, N, H, L), // ┧
        '\u{2528}' => Arms(H, N, H, L), // ┨
        '\u{2529}' => Arms(H, N, L, H), // ┩
        '\u{252A}' => Arms(L, N, H, H), // ┪
        '\u{252B}' => Arms(H, N, H, H), // ┫
        '\u{252C}' => Arms(N, L, L, L), // ┬
        '\u{252D}' => Arms(N, L, L, H), // ┭
        '\u{252E}' => Arms(N, H, L, L), // ┮
        '\u{252F}' => Arms(N, H, L, H), // ┯
        '\u{2530}' => Arms(N, L, H, L), // ┰
        '\u{2531}' => Arms(N, L, H, H), // ┱
        '\u{2532}' => Arms(N, H, H, L), // ┲
        '\u{2533}' => Arms(N, H, H, H), // ┳
        '\u{2534}' => Arms(L, L, N, L), // ┴
        '\u{2535}' => Arms(L, L, N, H), // ┵
        '\u{2536}' => Arms(L, H, N, L), // ┶
        '\u{2537}' => Arms(L, H, N, H), // ┷
        '\u{2538}' => Arms(H, L, N, L), // ┸
        '\u{2539}' => Arms(H, L, N, H), // ┹
        '\u{253A}' => Arms(H, H, N, L), // ┺
        '\u{253B}' => Arms(H, H, N, H), // ┻
        '\u{253C}' => Arms(L, L, L, L), // ┼
        '\u{253D}' => Arms(L, L, L, H), // ┽
        '\u{253E}' => Arms(L, H, L, L), // ┾
        '\u{253F}' => Arms(L, H, L, H), // ┿
        '\u{2540}' => Arms(H, L, L, L), // ╀
        '\u{2541}' => Arms(L, L, H, L), // ╁
        '\u{2542}' => Arms(H, L, H, L), // ╂
        '\u{2543}' => Arms(H, L, L, H), // ╃
        '\u{2544}' => Arms(H, H, L, L), // ╄
        '\u{2545}' => Arms(L, L, H, H), // ╅
        '\u{2546}' => Arms(L, H, H, L), // ╆
        '\u{2547}' => Arms(H, H, L, H), // ╇
        '\u{2548}' => Arms(L, H, H, H), // ╈
        '\u{2549}' => Arms(H, L, H, H), // ╉
        '\u{254A}' => Arms(H, H, H, L), // ╊
        '\u{254B}' => Arms(H, H, H, H), // ╋
        '\u{254C}' => Dash {
            horizontal: true,
            heavy: false,
            count: 2,
        }, // ╌
        '\u{254D}' => Dash {
            horizontal: true,
            heavy: true,
            count: 2,
        }, // ╍
        '\u{254E}' => Dash {
            horizontal: false,
            heavy: false,
            count: 2,
        }, // ╎
        '\u{254F}' => Dash {
            horizontal: false,
            heavy: true,
            count: 2,
        }, // ╏
        '\u{2550}' => Arms(N, D, N, D), // ═
        '\u{2551}' => Arms(D, N, D, N), // ║
        '\u{2552}' => Arms(N, D, L, N), // ╒
        '\u{2553}' => Arms(N, L, D, N), // ╓
        '\u{2554}' => Arms(N, D, D, N), // ╔
        '\u{2555}' => Arms(N, N, L, D), // ╕
        '\u{2556}' => Arms(N, N, D, L), // ╖
        '\u{2557}' => Arms(N, N, D, D), // ╗
        '\u{2558}' => Arms(L, D, N, N), // ╘
        '\u{2559}' => Arms(D, L, N, N), // ╙
        '\u{255A}' => Arms(D, D, N, N), // ╚
        '\u{255B}' => Arms(L, N, N, D), // ╛
        '\u{255C}' => Arms(D, N, N, L), // ╜
        '\u{255D}' => Arms(D, N, N, D), // ╝
        '\u{255E}' => Arms(L, D, L, N), // ╞
        '\u{255F}' => Arms(D, L, D, N), // ╟
        '\u{2560}' => Arms(D, D, D, N), // ╠
        '\u{2561}' => Arms(L, N, L, D), // ╡
        '\u{2562}' => Arms(D, N, D, L), // ╢
        '\u{2563}' => Arms(D, N, D, D), // ╣
        '\u{2564}' => Arms(N, D, L, D), // ╤
        '\u{2565}' => Arms(N, L, D, L), // ╥
        '\u{2566}' => Arms(N, D, D, D), // ╦
        '\u{2567}' => Arms(L, D, N, D), // ╧
        '\u{2568}' => Arms(D, L, N, L), // ╨
        '\u{2569}' => Arms(D, D, N, D), // ╩
        '\u{256A}' => Arms(L, D, L, D), // ╪
        '\u{256B}' => Arms(D, L, D, L), // ╫
        '\u{256C}' => Arms(D, D, D, D), // ╬
        '\u{256D}' => Arc(Corner::DownRight), // ╭
        '\u{256E}' => Arc(Corner::DownLeft), // ╮
        '\u{256F}' => Arc(Corner::UpLeft), // ╯
        '\u{2570}' => Arc(Corner::UpRight), // ╰
        '\u{2571}' => Diagonal(true, false), // ╱
        '\u{2572}' => Diagonal(false, true), // ╲
        '\u{2573}' => Diagonal(true, true), // ╳
        '\u{2574}' => Arms(N, N, N, L), // ╴
        '\u{2575}' => Arms(L, N, N, N), // ╵
        '\u{2576}' => Arms(N, L, N, N), // ╶
        '\u{2577}' => Arms(N, N, L, N), // ╷
        '\u{2578}' => Arms(N, N, N, H), // ╸
        '\u{2579}' => Arms(H, N, N, N), // ╹
        '\u{257A}' => Arms(N, H, N, N), // ╺
        '\u{257B}' => Arms(N, N, H, N), // ╻
        '\u{257C}' => Arms(N, H, N, L), // ╼
        '\u{257D}' => Arms(L, N, H, N), // ╽
        '\u{257E}' => Arms(N, L, N, H), // ╾
        '\u{257F}' => Arms(H, N, L, N), // ╿
        _ => unreachable!("classify_box called outside U+2500..=U+257F"),
    }
}

fn draw_box_drawing<S: DrawSink>(sink: &mut S, ch: char, g: &CellGeom, paint: WorkingColor) {
    match classify_box(ch) {
        BoxGlyph::Arms(up, right, down, left) => {
            if matches!(
                (up, right, down, left),
                (Weight::Double, _, _, _)
                    | (_, Weight::Double, _, _)
                    | (_, _, Weight::Double, _)
                    | (_, _, _, Weight::Double)
            ) {
                draw_arms_double(sink, up, right, down, left, g, paint);
            } else {
                draw_arms_single(sink, up, right, down, left, g, paint);
            }
        }
        BoxGlyph::Dash {
            horizontal,
            heavy,
            count,
        } => draw_dashed(sink, horizontal, heavy, count, g, paint),
        BoxGlyph::Arc(corner) => draw_arc(sink, corner, g, paint),
        BoxGlyph::Diagonal(slash, backslash) => draw_diagonal(sink, slash, backslash, g, paint),
    }
}

/// Draw orthogonal light/heavy box-drawing arms (no double arms present).
fn draw_arms_single<S: DrawSink>(
    sink: &mut S,
    up: Weight,
    right: Weight,
    down: Weight,
    left: Weight,
    g: &CellGeom,
    paint: WorkingColor,
) {
    // Fast path for continuous full-span straight lines (avoids center overdraw).
    if left == right && left != Weight::None {
        let (hy0, hy1) = if left == Weight::Heavy {
            (g.hy_h0, g.hy_h1)
        } else {
            (g.hy_l0, g.hy_l1)
        };
        fill_box(sink, g.x0, hy0, g.x1, hy1, paint);
    } else {
        // Horizontal junction extent along X is determined by any vertical arm;
        // when no vertical arm exists, each horizontal arm meets at its own weight's center.
        let vx_any = match (up, down) {
            (Weight::Heavy, _) | (_, Weight::Heavy) => Some((g.vx_h0, g.vx_h1)),
            (Weight::Light, _) | (_, Weight::Light) => Some((g.vx_l0, g.vx_l1)),
            _ => None,
        };
        if left != Weight::None {
            let (hy0, hy1, end_x) = if left == Weight::Heavy {
                (g.hy_h0, g.hy_h1, vx_any.map_or(g.vx_h1, |(_, x1)| x1))
            } else {
                (g.hy_l0, g.hy_l1, vx_any.map_or(g.vx_l1, |(_, x1)| x1))
            };
            fill_box(sink, g.x0, hy0, end_x, hy1, paint);
        }
        if right != Weight::None {
            let (hy0, hy1, start_x) = if right == Weight::Heavy {
                (g.hy_h0, g.hy_h1, vx_any.map_or(g.vx_h0, |(x0, _)| x0))
            } else {
                (g.hy_l0, g.hy_l1, vx_any.map_or(g.vx_l0, |(x0, _)| x0))
            };
            fill_box(sink, start_x, hy0, g.x1, hy1, paint);
        }
    }

    if up == down && up != Weight::None {
        let (vx0, vx1) = if up == Weight::Heavy {
            (g.vx_h0, g.vx_h1)
        } else {
            (g.vx_l0, g.vx_l1)
        };
        fill_box(sink, vx0, g.y0, vx1, g.y1, paint);
    } else {
        let hy_any = match (left, right) {
            (Weight::Heavy, _) | (_, Weight::Heavy) => Some((g.hy_h0, g.hy_h1)),
            (Weight::Light, _) | (_, Weight::Light) => Some((g.hy_l0, g.hy_l1)),
            _ => None,
        };
        if up != Weight::None {
            let (vx0, vx1, end_y) = if up == Weight::Heavy {
                (g.vx_h0, g.vx_h1, hy_any.map_or(g.hy_h1, |(_, y1)| y1))
            } else {
                (g.vx_l0, g.vx_l1, hy_any.map_or(g.hy_l1, |(_, y1)| y1))
            };
            fill_box(sink, vx0, g.y0, vx1, end_y, paint);
        }
        if down != Weight::None {
            let (vx0, vx1, start_y) = if down == Weight::Heavy {
                (g.vx_h0, g.vx_h1, hy_any.map_or(g.hy_h0, |(y0, _)| y0))
            } else {
                (g.vx_l0, g.vx_l1, hy_any.map_or(g.hy_l0, |(y0, _)| y0))
            };
            fill_box(sink, vx0, start_y, vx1, g.y1, paint);
        }
    }
}

/// Draw orthogonal double and mixed single/double box-drawing arms with crisp
/// outer and inner corners and unobstructed central gaps.
fn draw_arms_double<S: DrawSink>(
    sink: &mut S,
    up: Weight,
    right: Weight,
    down: Weight,
    left: Weight,
    g: &CellGeom,
    paint: WorkingColor,
) {
    let l = g.light;
    let vx_d0_end = g.vx_d0 + l;
    let vx_d1_end = g.vx_d1 + l;
    let hy_d0_end = g.hy_d0 + l;
    let hy_d1_end = g.hy_d1 + l;

    // Straight full-span double lines (═ and ║).
    if left == Weight::Double
        && right == Weight::Double
        && up == Weight::None
        && down == Weight::None
    {
        fill_box(sink, g.x0, g.hy_d0, g.x1, hy_d0_end, paint);
        fill_box(sink, g.x0, g.hy_d1, g.x1, hy_d1_end, paint);
        return;
    }
    if up == Weight::Double
        && down == Weight::Double
        && left == Weight::None
        && right == Weight::None
    {
        fill_box(sink, g.vx_d0, g.y0, vx_d0_end, g.y1, paint);
        fill_box(sink, g.vx_d1, g.y0, vx_d1_end, g.y1, paint);
        return;
    }

    // Left arm
    match left {
        Weight::Light => {
            let end_x = if right != Weight::None {
                g.vx_l1
            } else if up == Weight::Double && down == Weight::Double {
                vx_d0_end
            } else if up == Weight::Double || down == Weight::Double {
                vx_d1_end
            } else {
                g.vx_l1
            };
            fill_box(sink, g.x0, g.hy_l0, end_x, g.hy_l1, paint);
        }
        Weight::Double => {
            let end_top = if up == Weight::Double {
                vx_d0_end
            } else if right == Weight::Double || down == Weight::Double {
                vx_d1_end
            } else {
                g.vx_l1
            };
            let end_bot = if down == Weight::Double {
                vx_d0_end
            } else if right == Weight::Double || up == Weight::Double {
                vx_d1_end
            } else {
                g.vx_l1
            };
            fill_box(sink, g.x0, g.hy_d0, end_top, hy_d0_end, paint);
            fill_box(sink, g.x0, g.hy_d1, end_bot, hy_d1_end, paint);
        }
        Weight::None | Weight::Heavy => {}
    }

    // Right arm
    match right {
        Weight::Light => {
            let start_x = if left != Weight::None {
                g.vx_l0
            } else if up == Weight::Double && down == Weight::Double {
                g.vx_d1
            } else if up == Weight::Double || down == Weight::Double {
                g.vx_d0
            } else {
                g.vx_l0
            };
            fill_box(sink, start_x, g.hy_l0, g.x1, g.hy_l1, paint);
        }
        Weight::Double => {
            let start_top = if up == Weight::Double {
                g.vx_d1
            } else if left == Weight::Double || down == Weight::Double {
                g.vx_d0
            } else {
                g.vx_l0
            };
            let start_bot = if down == Weight::Double {
                g.vx_d1
            } else if left == Weight::Double || up == Weight::Double {
                g.vx_d0
            } else {
                g.vx_l0
            };
            fill_box(sink, start_top, g.hy_d0, g.x1, hy_d0_end, paint);
            fill_box(sink, start_bot, g.hy_d1, g.x1, hy_d1_end, paint);
        }
        Weight::None | Weight::Heavy => {}
    }

    // Up arm
    match up {
        Weight::Light => {
            let end_y = if down != Weight::None {
                g.hy_l1
            } else if left == Weight::Double && right == Weight::Double {
                hy_d0_end
            } else if left == Weight::Double || right == Weight::Double {
                hy_d1_end
            } else {
                g.hy_l1
            };
            fill_box(sink, g.vx_l0, g.y0, g.vx_l1, end_y, paint);
        }
        Weight::Double => {
            let end_left = if left == Weight::Double {
                hy_d0_end
            } else if down == Weight::Double || right == Weight::Double {
                hy_d1_end
            } else {
                g.hy_l1
            };
            let end_right = if right == Weight::Double {
                hy_d0_end
            } else if down == Weight::Double || left == Weight::Double {
                hy_d1_end
            } else {
                g.hy_l1
            };
            fill_box(sink, g.vx_d0, g.y0, vx_d0_end, end_left, paint);
            fill_box(sink, g.vx_d1, g.y0, vx_d1_end, end_right, paint);
        }
        Weight::None | Weight::Heavy => {}
    }

    // Down arm
    match down {
        Weight::Light => {
            let start_y = if up != Weight::None {
                g.hy_l0
            } else if left == Weight::Double && right == Weight::Double {
                g.hy_d1
            } else if left == Weight::Double || right == Weight::Double {
                g.hy_d0
            } else {
                g.hy_l0
            };
            fill_box(sink, g.vx_l0, start_y, g.vx_l1, g.y1, paint);
        }
        Weight::Double => {
            let start_left = if left == Weight::Double {
                g.hy_d1
            } else if up == Weight::Double || right == Weight::Double {
                g.hy_d0
            } else {
                g.hy_l0
            };
            let start_right = if right == Weight::Double {
                g.hy_d1
            } else if up == Weight::Double || left == Weight::Double {
                g.hy_d0
            } else {
                g.hy_l0
            };
            fill_box(sink, g.vx_d0, start_left, vx_d0_end, g.y1, paint);
            fill_box(sink, g.vx_d1, start_right, vx_d1_end, g.y1, paint);
        }
        Weight::None | Weight::Heavy => {}
    }
}

/// Draw 2-, 3-, or 4-dash horizontal or vertical lines aligned to the exact
/// same bands as solid light/heavy lines.
fn draw_dashed<S: DrawSink>(
    sink: &mut S,
    horizontal: bool,
    heavy: bool,
    count: u8,
    g: &CellGeom,
    paint: WorkingColor,
) {
    let n = f32::from(count);
    if horizontal {
        let (hy0, hy1) = if heavy {
            (g.hy_h0, g.hy_h1)
        } else {
            (g.hy_l0, g.hy_l1)
        };
        let seg = g.w / n;
        for i in 0..count {
            let d0 = g.x0 + ((f32::from(i) + 0.2) * seg).floor();
            let d1 = (g.x0 + ((f32::from(i) + 0.8) * seg).floor())
                .max(d0 + 1.0)
                .min(g.x1);
            fill_box(sink, d0, hy0, d1, hy1, paint);
        }
    } else {
        let (vx0, vx1) = if heavy {
            (g.vx_h0, g.vx_h1)
        } else {
            (g.vx_l0, g.vx_l1)
        };
        let seg = g.h / n;
        for i in 0..count {
            let d0 = g.y0 + ((f32::from(i) + 0.2) * seg).floor();
            let d1 = (g.y0 + ((f32::from(i) + 0.8) * seg).floor())
                .max(d0 + 1.0)
                .min(g.y1);
            fill_box(sink, vx0, d0, vx1, d1, paint);
        }
    }
}

/// Draw rounded light corners (`╭`, `╮`, `╯`, `╰`) whose entry/exit legs sit
/// on the exact centerlines of adjacent `─` and `│` cells.
fn draw_arc<S: DrawSink>(sink: &mut S, corner: Corner, g: &CellGeom, paint: WorkingColor) {
    let cx = g.vx_l0 + g.light * 0.5;
    let cy = g.hy_l0 + g.light * 0.5;
    let r = (cx - g.x0)
        .min(g.x1 - cx)
        .min(cy - g.y0)
        .min(g.y1 - cy)
        .max(0.0);
    let k = r * (1.0 - ARC_KAPPA);

    let path = match corner {
        Corner::DownRight => Path::builder()
            .move_to(UiPoint::new(cx, g.y1))
            .line_to(UiPoint::new(cx, cy + r))
            .cubic_to(
                UiPoint::new(cx, cy + k),
                UiPoint::new(cx + k, cy),
                UiPoint::new(cx + r, cy),
            )
            .line_to(UiPoint::new(g.x1, cy))
            .build(),
        Corner::DownLeft => Path::builder()
            .move_to(UiPoint::new(g.x0, cy))
            .line_to(UiPoint::new(cx - r, cy))
            .cubic_to(
                UiPoint::new(cx - k, cy),
                UiPoint::new(cx, cy + k),
                UiPoint::new(cx, cy + r),
            )
            .line_to(UiPoint::new(cx, g.y1))
            .build(),
        Corner::UpLeft => Path::builder()
            .move_to(UiPoint::new(g.x0, cy))
            .line_to(UiPoint::new(cx - r, cy))
            .cubic_to(
                UiPoint::new(cx - k, cy),
                UiPoint::new(cx, cy - k),
                UiPoint::new(cx, cy - r),
            )
            .line_to(UiPoint::new(cx, g.y0))
            .build(),
        Corner::UpRight => Path::builder()
            .move_to(UiPoint::new(cx, g.y0))
            .line_to(UiPoint::new(cx, cy - r))
            .cubic_to(
                UiPoint::new(cx, cy - k),
                UiPoint::new(cx + k, cy),
                UiPoint::new(cx + r, cy),
            )
            .line_to(UiPoint::new(g.x1, cy))
            .build(),
    };
    sink.stroke_path(path, StrokeStyle::new(g.light).cap(Cap::Butt), paint);
}

/// Draw cell-clipped diagonals (`╱`, `╲`, `╳`) as exact polygons inside
/// `[x0, x1] × [y0, y1]` so diagonally adjacent cells meet seamlessly at
/// cell corners without bleeding outside the cell.
fn draw_diagonal<S: DrawSink>(
    sink: &mut S,
    slash: bool,
    backslash: bool,
    g: &CellGeom,
    paint: WorkingColor,
) {
    let len = g.w.hypot(g.h);
    let ex = ((g.light * 0.5) * len / g.h).min(g.w);
    let ey = ((g.light * 0.5) * len / g.w).min(g.h);

    if slash {
        // ╱: upper-right (x1, y0) to lower-left (x0, y1)
        let path = Path::builder()
            .move_to(UiPoint::new(g.x1, g.y0))
            .line_to(UiPoint::new(g.x1, g.y0 + ey))
            .line_to(UiPoint::new(g.x0 + ex, g.y1))
            .line_to(UiPoint::new(g.x0, g.y1))
            .line_to(UiPoint::new(g.x0, g.y1 - ey))
            .line_to(UiPoint::new(g.x1 - ex, g.y0))
            .close()
            .build();
        sink.fill_path(path, paint);
    }
    if backslash {
        // ╲: upper-left (x0, y0) to lower-right (x1, y1)
        let path = Path::builder()
            .move_to(UiPoint::new(g.x0, g.y0))
            .line_to(UiPoint::new(g.x0 + ex, g.y0))
            .line_to(UiPoint::new(g.x1, g.y1 - ey))
            .line_to(UiPoint::new(g.x1, g.y1))
            .line_to(UiPoint::new(g.x1 - ex, g.y1))
            .line_to(UiPoint::new(g.x0, g.y0 + ey))
            .close()
            .build();
        sink.fill_path(path, paint);
    }
}

// ---------------------------------------------------------------------------
// Block Elements (U+2580..=U+259F)
// ---------------------------------------------------------------------------

fn draw_block_element<S: DrawSink>(sink: &mut S, ch: char, g: &CellGeom, paint: WorkingColor) {
    let mx = g.frac_x(1, 2);
    let my = g.frac_y(1, 2);

    match ch {
        '\u{2580}' => fill_box(sink, g.x0, g.y0, g.x1, my, paint), // ▀ upper half
        '\u{2581}'..='\u{2587}' => {
            // ▁▂▃▄▅▆▇ lower 1/8..7/8
            let k = ch as u32 - 0x2580;
            let top = g.frac_y(8 - k, 8).min(g.y1 - 1.0);
            fill_box(sink, g.x0, top, g.x1, g.y1, paint);
        }
        '\u{2588}' => fill_box(sink, g.x0, g.y0, g.x1, g.y1, paint), // █ full block
        '\u{2589}'..='\u{258F}' => {
            // ▉▊▋▌▍▎▏ left 7/8..1/8
            let k = 8 - (ch as u32 - 0x2588);
            let right = g.frac_x(k, 8).max(g.x0 + 1.0);
            fill_box(sink, g.x0, g.y0, right, g.y1, paint);
        }
        '\u{2590}' => fill_box(sink, mx, g.y0, g.x1, g.y1, paint), // ▐ right half
        '\u{2591}' => fill_box(sink, g.x0, g.y0, g.x1, g.y1, with_alpha(paint, 0.25)), // ░
        '\u{2592}' => fill_box(sink, g.x0, g.y0, g.x1, g.y1, with_alpha(paint, 0.50)), // ▒
        '\u{2593}' => fill_box(sink, g.x0, g.y0, g.x1, g.y1, with_alpha(paint, 0.75)), // ▓
        '\u{2594}' => {
            // ▔ upper one eighth
            let bot = g.frac_y(1, 8).max(g.y0 + 1.0);
            fill_box(sink, g.x0, g.y0, g.x1, bot, paint);
        }
        '\u{2595}' => {
            // ▕ right one eighth
            let left = g.frac_x(7, 8).min(g.x1 - 1.0);
            fill_box(sink, left, g.y0, g.x1, g.y1, paint);
        }
        '\u{2596}'..='\u{259F}' => {
            // Quadrants: bit 0 = TL, bit 1 = TR, bit 2 = BL, bit 3 = BR
            const TL: u8 = 1;
            const TR: u8 = 2;
            const BL: u8 = 4;
            const BR: u8 = 8;
            let mask = match ch {
                '\u{2596}' => BL,           // ▖
                '\u{2597}' => BR,           // ▗
                '\u{2598}' => TL,           // ▘
                '\u{2599}' => TL | BL | BR, // ▙
                '\u{259A}' => TL | BR,      // ▚
                '\u{259B}' => TL | TR | BL, // ▛
                '\u{259C}' => TL | TR | BR, // ▜
                '\u{259D}' => TR,           // ▝
                '\u{259E}' => TR | BL,      // ▞
                '\u{259F}' => TR | BL | BR, // ▟
                _ => unreachable!(),
            };
            if mask & TL != 0 {
                fill_box(sink, g.x0, g.y0, mx, my, paint);
            }
            if mask & TR != 0 {
                fill_box(sink, mx, g.y0, g.x1, my, paint);
            }
            if mask & BL != 0 {
                fill_box(sink, g.x0, my, mx, g.y1, paint);
            }
            if mask & BR != 0 {
                fill_box(sink, mx, my, g.x1, g.y1, paint);
            }
        }
        _ => unreachable!("draw_block_element called outside U+2580..=U+259F"),
    }
}

// ---------------------------------------------------------------------------
// Braille Patterns (U+2800..=U+28FF)
// ---------------------------------------------------------------------------

/// Unicode Braille dot positions `(col, row)` for bits `0..8`:
/// dots 1–3 = left col rows 0–2, dots 4–6 = right col rows 0–2,
/// dot 7 = bottom-left (col 0, row 3), dot 8 = bottom-right (col 1, row 3).
const BRAILLE_DOTS: [(u8, u8); 8] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (1, 0),
    (1, 1),
    (1, 2),
    (0, 3),
    (1, 3),
];

fn draw_braille<S: DrawSink>(sink: &mut S, ch: char, g: &CellGeom, paint: WorkingColor) {
    let bits = (ch as u32) - 0x2800;
    if bits == 0 {
        return;
    }

    let slot_w = g.w / 2.0;
    let slot_h = g.h / 4.0;
    let dot_w = (slot_w * 0.6)
        .round()
        .clamp(1.0, (slot_w - 1.0).floor().max(1.0));
    let dot_h = (slot_h * 0.6)
        .round()
        .clamp(1.0, (slot_h - 1.0).floor().max(1.0));

    for (bit, &(col, row)) in BRAILLE_DOTS.iter().enumerate() {
        if bits & (1 << bit) == 0 {
            continue;
        }
        let cx = g.x0 + (f32::from(col) + 0.5) * slot_w;
        let cy = g.y0 + (f32::from(row) + 0.5) * slot_h;
        let dx0 = (cx - dot_w * 0.5).round().clamp(g.x0, g.x1 - dot_w);
        let dy0 = (cy - dot_h * 0.5).round().clamp(g.y0, g.y1 - dot_h);
        fill_box(sink, dx0, dy0, dx0 + dot_w, dy0 + dot_h, paint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waterui::color::Srgb;

    #[derive(Default)]
    struct TestSink {
        rects: Vec<(UiRect, WorkingColor)>,
        filled_paths: Vec<(UiRect, WorkingColor)>,
        stroked_paths: Vec<(UiRect, f32, WorkingColor)>,
    }

    impl TestSink {
        fn command_count(&self) -> usize {
            self.rects.len() + self.filled_paths.len() + self.stroked_paths.len()
        }
    }

    impl DrawSink for TestSink {
        fn fill_rect(&mut self, rect: UiRect, color: WorkingColor) {
            self.rects.push((rect, color));
        }

        fn fill_path(&mut self, path: Path, color: WorkingColor) {
            self.filled_paths.push((path.bounds(), color));
        }

        fn stroke_path(&mut self, path: Path, style: StrokeStyle, color: WorkingColor) {
            self.stroked_paths.push((path.bounds(), style.width, color));
        }
    }

    fn white() -> WorkingColor {
        Srgb::new_u8(255, 255, 255).resolve()
    }

    #[test]
    fn classification_covers_all_three_blocks_and_excludes_neighbors() {
        for cp in 0x2500..=0x257F {
            let ch = char::from_u32(cp).unwrap();
            assert!(is_procedural(ch), "missing box drawing U+{cp:04X}");
            assert_eq!(procedural_char(&ch.to_string()), Some(ch));
        }
        for cp in 0x2580..=0x259F {
            let ch = char::from_u32(cp).unwrap();
            assert!(is_procedural(ch), "missing block element U+{cp:04X}");
            assert_eq!(procedural_char(&ch.to_string()), Some(ch));
        }
        for cp in 0x2800..=0x28FF {
            let ch = char::from_u32(cp).unwrap();
            assert!(is_procedural(ch), "missing braille U+{cp:04X}");
            assert_eq!(procedural_char(&ch.to_string()), Some(ch));
        }

        // Neighbors and non-single-scalar strings must not match.
        for ch in ['A', ' ', '\u{24FF}', '\u{25A0}', '\u{27FF}', '\u{2900}'] {
            assert!(
                !is_procedural(ch),
                "unexpected match for U+{:04X}",
                ch as u32
            );
        }
        assert_eq!(procedural_char(""), None);
        assert_eq!(procedural_char("─\u{0301}"), None);
        assert_eq!(procedural_char("──"), None);
    }

    #[test]
    fn every_box_drawing_and_block_codepoint_renders_within_cell_bounds() {
        let (x, y, cw, ch_h): (f32, f32, f32, f32) = (10.3, 20.7, 9.0, 18.0);
        let x0 = x.floor();
        let y0 = y.floor();
        let x1 = (x + cw).floor();
        let y1 = (y + ch_h).floor();

        for cp in 0x2500..=0x259F {
            let ch = char::from_u32(cp).unwrap();
            let mut sink = TestSink::default();
            draw_cell_into(&mut sink, ch, x, y, cw, ch_h, white());
            assert!(
                sink.command_count() > 0,
                "U+{cp:04X} ({ch}) produced no drawing commands"
            );
            for (r, _) in &sink.rects {
                assert!(
                    r.width() > 0.0 && r.height() > 0.0,
                    "empty rect for U+{cp:04X}"
                );
                assert!(
                    r.x() >= x0 && r.max_x() <= x1 && r.y() >= y0 && r.max_y() <= y1,
                    "rect {r:?} out of [{x0},{x1}]×[{y0},{y1}] for U+{cp:04X}"
                );
            }
            for (r, _) in &sink.filled_paths {
                assert!(
                    r.x() >= x0 - 1e-4
                        && r.max_x() <= x1 + 1e-4
                        && r.y() >= y0 - 1e-4
                        && r.max_y() <= y1 + 1e-4,
                    "filled path {r:?} out of cell for U+{cp:04X}"
                );
            }
            for (r, width, _) in &sink.stroked_paths {
                let half = width * 0.5 + 1e-4;
                assert!(
                    r.x() >= x0 - half
                        && r.max_x() <= x1 + half
                        && r.y() >= y0 - half
                        && r.max_y() <= y1 + half,
                    "stroked path {r:?} (w={width}) out of cell for U+{cp:04X}"
                );
            }
        }
    }

    #[test]
    fn adjacent_horizontal_and_vertical_lines_join_without_gaps_or_offset() {
        let (x, y, cw, ch_h) = (6.5, 6.5, 8.0, 16.0);
        // Horizontal join: ┌ + ─ + ┐ and ╭ + ─ + ╮ and ╔ + ═ + ╗
        for (left_ch, mid_ch, right_ch) in [('┌', '─', '┐'), ('┏', '━', '┓'), ('╔', '═', '╗')]
        {
            let mut s0 = TestSink::default();
            let mut s1 = TestSink::default();
            let mut s2 = TestSink::default();
            draw_cell_into(&mut s0, left_ch, x, y, cw, ch_h, white());
            draw_cell_into(&mut s1, mid_ch, x + cw, y, cw, ch_h, white());
            draw_cell_into(&mut s2, right_ch, x + 2.0 * cw, y, cw, ch_h, white());

            let seam01 = (x + cw).floor();
            let seam12 = (x + 2.0 * cw).floor();
            let left_edges: Vec<(f32, f32)> = s0
                .rects
                .iter()
                .filter(|(r, _)| (r.max_x() - seam01).abs() < 1e-5)
                .map(|(r, _)| (r.y(), r.max_y()))
                .collect();
            let mid_left_edges: Vec<(f32, f32)> = s1
                .rects
                .iter()
                .filter(|(r, _)| (r.x() - seam01).abs() < 1e-5)
                .map(|(r, _)| (r.y(), r.max_y()))
                .collect();
            let mid_right_edges: Vec<(f32, f32)> = s1
                .rects
                .iter()
                .filter(|(r, _)| (r.max_x() - seam12).abs() < 1e-5)
                .map(|(r, _)| (r.y(), r.max_y()))
                .collect();
            let right_edges: Vec<(f32, f32)> = s2
                .rects
                .iter()
                .filter(|(r, _)| (r.x() - seam12).abs() < 1e-5)
                .map(|(r, _)| (r.y(), r.max_y()))
                .collect();

            assert!(!left_edges.is_empty());
            assert_eq!(
                left_edges, mid_left_edges,
                "seam01 mismatch for {left_ch}{mid_ch}"
            );
            assert_eq!(
                mid_right_edges, right_edges,
                "seam12 mismatch for {mid_ch}{right_ch}"
            );
        }

        // Vertical join: ┌ / │ / └ and ╔ / ║ / ╚
        for (top_ch, mid_ch, bot_ch) in [('┌', '│', '└'), ('┏', '┃', '┗'), ('╔', '║', '╚')]
        {
            let mut s0 = TestSink::default();
            let mut s1 = TestSink::default();
            let mut s2 = TestSink::default();
            draw_cell_into(&mut s0, top_ch, x, y, cw, ch_h, white());
            draw_cell_into(&mut s1, mid_ch, x, y + ch_h, cw, ch_h, white());
            draw_cell_into(&mut s2, bot_ch, x, y + 2.0 * ch_h, cw, ch_h, white());

            let seam01 = (y + ch_h).floor();
            let seam12 = (y + 2.0 * ch_h).floor();
            let top_edges: Vec<(f32, f32)> = s0
                .rects
                .iter()
                .filter(|(r, _)| (r.max_y() - seam01).abs() < 1e-5)
                .map(|(r, _)| (r.x(), r.max_x()))
                .collect();
            let mid_top_edges: Vec<(f32, f32)> = s1
                .rects
                .iter()
                .filter(|(r, _)| (r.y() - seam01).abs() < 1e-5)
                .map(|(r, _)| (r.x(), r.max_x()))
                .collect();
            let mid_bot_edges: Vec<(f32, f32)> = s1
                .rects
                .iter()
                .filter(|(r, _)| (r.max_y() - seam12).abs() < 1e-5)
                .map(|(r, _)| (r.x(), r.max_x()))
                .collect();
            let bot_edges: Vec<(f32, f32)> = s2
                .rects
                .iter()
                .filter(|(r, _)| (r.y() - seam12).abs() < 1e-5)
                .map(|(r, _)| (r.x(), r.max_x()))
                .collect();

            assert!(!top_edges.is_empty());
            assert_eq!(
                top_edges, mid_top_edges,
                "vertical seam01 mismatch for {top_ch}/{mid_ch}"
            );
            assert_eq!(
                mid_bot_edges, bot_edges,
                "vertical seam12 mismatch for {mid_ch}/{bot_ch}"
            );
        }

        // Rounded arc ╭ exits at x1 on the exact centerline of ─ and at y1 on
        // the exact centerline of │, with matching stroke thickness.
        let mut arc = TestSink::default();
        let mut horiz = TestSink::default();
        let mut vert = TestSink::default();
        draw_cell_into(&mut arc, '╭', x, y, cw, ch_h, white());
        draw_cell_into(&mut horiz, '─', x + cw, y, cw, ch_h, white());
        draw_cell_into(&mut vert, '│', x, y + ch_h, cw, ch_h, white());
        assert_eq!(arc.stroked_paths.len(), 1);
        let (arc_bounds, arc_w, _) = arc.stroked_paths[0];
        let horiz_rect = horiz.rects[0].0;
        let vert_rect = vert.rects[0].0;
        assert_eq!(arc_w, horiz_rect.height());
        assert_eq!(arc_w, vert_rect.width());
        assert!((arc_bounds.max_x() - horiz_rect.x()).abs() < 1e-5);
        assert!((arc_bounds.y() - (horiz_rect.y() + arc_w * 0.5)).abs() < 1e-5);
        assert!((arc_bounds.max_y() - vert_rect.y()).abs() < 1e-5);
        assert!((arc_bounds.x() - (vert_rect.x() + arc_w * 0.5)).abs() < 1e-5);

        // Double cross ╬ keeps its central gap unobstructed.
        let mut cross = TestSink::default();
        draw_cell_into(&mut cross, '╬', x, y, cw, ch_h, white());
        let g = CellGeom::new(x, y, cw, ch_h);
        let cx = g.vx_l0 + g.light * 0.5;
        let cy = g.hy_l0 + g.light * 0.5;
        for (r, _) in &cross.rects {
            let covers_center = cx > r.x() && cx < r.max_x() && cy > r.y() && cy < r.max_y();
            assert!(!covers_center, "╬ rect {r:?} occluded the central gap");
        }
    }

    #[test]
    fn block_elements_partition_cell_and_apply_shade_alphas() {
        let (x, y, cw, ch_h) = (4.0, 8.0, 9.0, 17.0);

        // Upper + lower half partition [y0, y1] seamlessly.
        let mut upper = TestSink::default();
        let mut lower = TestSink::default();
        draw_cell_into(&mut upper, '▀', x, y, cw, ch_h, white());
        draw_cell_into(&mut lower, '▄', x, y, cw, ch_h, white());
        assert_eq!(upper.rects[0].0.max_y(), lower.rects[0].0.y());
        assert_eq!(upper.rects[0].0.y(), y);
        assert_eq!(lower.rects[0].0.max_y(), y + ch_h);

        // Left + right half partition [x0, x1] seamlessly.
        let mut left = TestSink::default();
        let mut right = TestSink::default();
        draw_cell_into(&mut left, '▌', x, y, cw, ch_h, white());
        draw_cell_into(&mut right, '▐', x, y, cw, ch_h, white());
        assert_eq!(left.rects[0].0.max_x(), right.rects[0].0.x());
        assert_eq!(left.rects[0].0.x(), x);
        assert_eq!(right.rects[0].0.max_x(), x + cw);

        // Shades apply exact alpha multipliers.
        for (ch, expected_alpha) in [('░', 0.25f32), ('▒', 0.50), ('▓', 0.75)] {
            let mut s = TestSink::default();
            draw_cell_into(&mut s, ch, x, y, cw, ch_h, white());
            assert_eq!(s.rects.len(), 1);
            assert!((s.rects[0].1.components[3] - expected_alpha).abs() < 1e-5);
        }

        // Quadrants emit expected number of non-overlapping quadrant rects.
        let mut q = TestSink::default();
        draw_cell_into(&mut q, '▙', x, y, cw, ch_h, white());
        assert_eq!(q.rects.len(), 3);
    }

    #[test]
    fn all_256_braille_patterns_emit_exact_non_overlapping_dots() {
        let (x, y, cw, ch_h) = (0.0, 0.0, 8.0, 16.0);
        for bits in 0u32..=0xFF {
            let ch = char::from_u32(0x2800 + bits).unwrap();
            let mut sink = TestSink::default();
            draw_cell_into(&mut sink, ch, x, y, cw, ch_h, white());
            assert_eq!(
                sink.rects.len(),
                bits.count_ones() as usize,
                "dot count mismatch for U+{:04X}",
                0x2800 + bits
            );
            for (i, (ri, _)) in sink.rects.iter().enumerate() {
                assert!(
                    ri.x() >= x && ri.max_x() <= x + cw && ri.y() >= y && ri.max_y() <= y + ch_h,
                    "braille dot {ri:?} out of cell for U+{:04X}",
                    0x2800 + bits
                );
                for (rj, _) in &sink.rects[i + 1..] {
                    let disjoint = ri.max_x() <= rj.x()
                        || rj.max_x() <= ri.x()
                        || ri.max_y() <= rj.y()
                        || rj.max_y() <= ri.y();
                    assert!(disjoint, "braille dots overlap: {ri:?} vs {rj:?}");
                }
            }
        }

        // Verify dot bit-to-grid ordering: dot 1 (0x01) is top-left,
        // dot 4 (0x08) is top-right, dot 7 (0x40) is bottom-left,
        // dot 8 (0x80) is bottom-right.
        let single_dot = |bit: u32| -> UiRect {
            let mut s = TestSink::default();
            draw_cell_into(
                &mut s,
                char::from_u32(0x2800 | bit).unwrap(),
                x,
                y,
                cw,
                ch_h,
                white(),
            );
            s.rects[0].0
        };
        let d1 = single_dot(0x01);
        let d2 = single_dot(0x02);
        let d3 = single_dot(0x04);
        let d4 = single_dot(0x08);
        let d7 = single_dot(0x40);
        let d8 = single_dot(0x80);
        assert_eq!(d1.x(), d2.x());
        assert_eq!(d2.x(), d3.x());
        assert_eq!(d3.x(), d7.x());
        assert_eq!(d4.x(), d8.x());
        assert!(d1.x() < d4.x());
        assert!(d1.y() < d2.y() && d2.y() < d3.y() && d3.y() < d7.y());
        assert_eq!(d1.y(), d4.y());
        assert_eq!(d7.y(), d8.y());
    }
}
