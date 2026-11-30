use super::*;

pub(super) fn bell_flash_alpha(bell_at: Option<Instant>, now: Instant) -> f32 {
    bell_at
        .map(|t| {
            if now.duration_since(t).as_secs_f32() < BELL_FLASH_SECS {
                BELL_FLASH_ALPHA
            } else {
                0.0
            }
        })
        .unwrap_or(0.0)
}
/// Ring the X11 keyboard bell (what xterm rings on BEL), throttled.
pub(super) fn ring_bell(last: &mut Option<Instant>) {
    if last.is_some_and(|t| t.elapsed() < BELL_AUDIO_MIN) {
        return;
    }
    *last = Some(Instant::now());
    let _ = std::process::Command::new("xkbbell").spawn();
}

/// `bell-features` `audio` — play `bell-audio-path` through the first
/// player on PATH (`HYDROTERM_BELL_PLAYER` overrides; order pw-play →
/// aplay → ffplay). `bell-audio-volume` is clamped 0.0..=1.0 at play
/// (Ghostty clamps at use — `application.zig` `std.math.clamp`) and
/// maps onto the player's own flag where it has one (aplay has none).
/// Relative paths resolve against the config file's directory. No
/// path → nothing plays (`config.@"bell-audio-path" orelse break
/// :audio` — Ghostty has no fallback sound). Failures warn, throttled
/// per `warn_at` so a bell storm doesn't flood the log. Same throttle.
pub(super) const BELL_AUDIO_WARN_MIN: Duration = Duration::from_secs(5);
pub(super) fn play_bell_audio(
    path: Option<&str>,
    volume: f64,
    last: &mut Option<Instant>,
    warn_at: &mut Option<Instant>,
    config_dir: &std::path::Path,
) {
    if last.is_some_and(|t| t.elapsed() < BELL_AUDIO_MIN) {
        return;
    }
    *last = Some(Instant::now());
    let Some(path) = path else { return };
    let mut warn = |args: std::fmt::Arguments<'_>| {
        if warn_at.is_some_and(|t| t.elapsed() < BELL_AUDIO_WARN_MIN) {
            return;
        }
        *warn_at = Some(Instant::now());
        log::warn!("{args}");
    };
    let on_path = |name: &str| {
        std::env::var_os("PATH")
            .is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(name).is_file()))
    };
    let player = std::env::var_os("HYDROTERM_BELL_PLAYER")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            ["pw-play", "aplay", "ffplay"]
                .iter()
                .find(|p| on_path(p))
                .map(std::path::PathBuf::from)
        });
    let Some(player) = player else {
        warn(format_args!(
            "bell audio: no player on PATH (need one of pw-play, aplay, ffplay) for {path:?}"
        ));
        return;
    };
    let file = {
        let p = std::path::PathBuf::from(path);
        if p.is_absolute() {
            p
        } else {
            config_dir.join(p)
        }
    };
    if !file.is_file() {
        warn(format_args!("bell audio: file not found {file:?}"));
        return;
    }
    let volume = volume.clamp(0.0, 1.0);
    let stem = player.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let mut cmd = std::process::Command::new(&player);
    match stem {
        "ffplay" => {
            cmd.args(["-nodisp", "-autoexit", "-volume"])
                .arg(format!("{}", (volume * 100.0).round() as i32));
        }
        "pw-play" => {
            cmd.arg(format!("--volume={volume}"));
        }
        _ => {}
    }
    if let Err(e) = cmd
        .arg(&file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        warn(format_args!(
            "bell audio: failed to spawn {player:?} for {file:?}: {e}"
        ));
    }
}

/// `undo` serializer — the session's whole grid (scrollback + screen)
/// as a byte stream cell-faithful enough to replay: characters plus
/// SGR color/attribute runs, WRAPLINE rows joined (no newline), and
/// wide-char spacer cells skipped. Read from `History(-…)` through the
/// last screen line; trailing unstyled spaces are trimmed per row.
/// Replay via `Terminal::inject_output` lands the text above the new
/// shell's first prompt.
pub(crate) fn dump_grid_ansi(session: &Session) -> Vec<u8> {
    use alacritty_terminal::vte::ansi::NamedColor;
    let term = session.terminal.term.lock();
    let grid = term.grid();
    let history = grid.history_size() as i32;
    let lines = grid.screen_lines() as i32;
    let cols = grid.columns();
    let style = Flags::BOLD
        | Flags::DIM
        | Flags::ITALIC
        | Flags::UNDERLINE
        | Flags::INVERSE
        | Flags::STRIKEOUT
        | Flags::HIDDEN;
    let mut out: Vec<u8> = Vec::new();
    let mut cur_flags = Flags::empty();
    let mut cur_fg = AnsiColor::Named(NamedColor::Foreground);
    let mut cur_bg = AnsiColor::Named(NamedColor::Background);
    for l in -history..lines {
        let row = &grid[Line(l)];
        // Last significant column: a cell matters if it isn't a blank
        // with default bg and no style.
        let mut last = cols;
        for c in (0..cols).rev() {
            let cell = &row[Column(c)];
            let styled =
                cell.bg != AnsiColor::Named(NamedColor::Background) || !cell.flags.is_empty();
            if cell.c != ' ' || styled {
                break;
            }
            last = c;
        }
        for c in 0..last {
            let cell = &row[Column(c)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let flags = cell.flags & style;
            if flags != cur_flags || cell.fg != cur_fg || cell.bg != cur_bg {
                out.extend_from_slice(b"\x1b[0m");
                let mut codes = String::new();
                for (flag, code) in [
                    (Flags::BOLD, "1"),
                    (Flags::DIM, "2"),
                    (Flags::ITALIC, "3"),
                    (Flags::UNDERLINE, "4"),
                    (Flags::INVERSE, "7"),
                    (Flags::HIDDEN, "8"),
                    (Flags::STRIKEOUT, "9"),
                ] {
                    if flags.contains(flag) {
                        codes.push_str(code);
                        codes.push(';');
                    }
                }
                push_color(&mut codes, cell.fg, false);
                push_color(&mut codes, cell.bg, true);
                while codes.ends_with(';') {
                    codes.pop();
                }
                if !codes.is_empty() {
                    out.extend_from_slice(format!("\x1b[{codes}m").as_bytes());
                }
                cur_flags = flags;
                cur_fg = cell.fg;
                cur_bg = cell.bg;
            }
            let mut b = [0u8; 4];
            out.extend_from_slice(cell.c.encode_utf8(&mut b).as_bytes());
            if let Some(zs) = cell.zerowidth() {
                for &z in zs {
                    out.extend_from_slice(z.encode_utf8(&mut b).as_bytes());
                }
            }
        }
        // A row whose last cell carries WRAPLINE continues on the next
        // grid row — join them instead of emitting a newline.
        let wrapped = cols > 0 && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
        if !wrapped {
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(b"\x1b[0m");
    out
}

/// SGR operand for one cell color: `38`/`48` + `;5;n` for indexed /
/// named palette colors, `;2;r;g;b` for RGB. Named "default" colors
/// (Foreground/Background) emit 39/49.
pub(super) fn push_color(codes: &mut String, color: AnsiColor, bg: bool) {
    use alacritty_terminal::vte::ansi::NamedColor;
    let base = if bg { "48" } else { "38" };
    let mut index = |n: u8| {
        codes.push_str(base);
        codes.push_str(";5;");
        codes.push_str(&n.to_string());
        codes.push(';');
    };
    match color {
        AnsiColor::Named(n) => match n {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
                codes.push_str(if bg { "49" } else { "39" });
                codes.push(';');
            }
            NamedColor::Background => {
                codes.push_str(if bg { "49" } else { "39" });
                codes.push(';');
            }
            NamedColor::Cursor => {
                codes.push_str(if bg { "49" } else { "39" });
                codes.push(';');
            }
            NamedColor::Black => index(0),
            NamedColor::Red => index(1),
            NamedColor::Green => index(2),
            NamedColor::Yellow => index(3),
            NamedColor::Blue => index(4),
            NamedColor::Magenta => index(5),
            NamedColor::Cyan => index(6),
            NamedColor::White => index(7),
            NamedColor::DimBlack => index(0),
            NamedColor::DimRed => index(1),
            NamedColor::DimGreen => index(2),
            NamedColor::DimYellow => index(3),
            NamedColor::DimBlue => index(4),
            NamedColor::DimMagenta => index(5),
            NamedColor::DimCyan => index(6),
            NamedColor::DimWhite => index(7),
            NamedColor::BrightBlack => index(8),
            NamedColor::BrightRed => index(9),
            NamedColor::BrightGreen => index(10),
            NamedColor::BrightYellow => index(11),
            NamedColor::BrightBlue => index(12),
            NamedColor::BrightMagenta => index(13),
            NamedColor::BrightCyan => index(14),
            NamedColor::BrightWhite => index(15),
        },
        AnsiColor::Indexed(n) => index(n),
        AnsiColor::Spec(rgb) => {
            codes.push_str(base);
            codes.push_str(";2;");
            codes.push_str(&rgb.r.to_string());
            codes.push(';');
            codes.push_str(&rgb.g.to_string());
            codes.push(';');
            codes.push_str(&rgb.b.to_string());
            codes.push(';');
        }
    }
}

/// `osc-color-report-format = 8-bit`: rewrite every `rgb:XXXX/YYYY/ZZZZ`
/// in a color-report reply to `rgb:XX/YY/ZZ` (unscaled — each component
/// keeps its most significant byte, Ghostty `osc_color_report_format`).
pub(super) fn color_reply_8bit(reply: &str) -> String {
    let mut out = String::with_capacity(reply.len());
    let mut rest = reply;
    while let Some(pos) = rest.find("rgb:") {
        out.push_str(&rest[..pos + 4]);
        rest = &rest[pos + 4..];
        for i in 0..3 {
            let end = rest
                .find(|c: char| !(c.is_ascii_hexdigit()))
                .unwrap_or(rest.len());
            let comp = &rest[..end];
            out.push_str(&comp[..comp.len().min(2)]);
            rest = &rest[end..];
            if i < 2 {
                if let Some(sep) = rest.strip_prefix('/') {
                    out.push('/');
                    rest = sep;
                } else {
                    break;
                }
            }
        }
    }
    out.push_str(rest);
    out
}
