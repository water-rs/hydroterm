use super::*;

/// One parsed `keybind` trigger: the normalized `ctrl+alt+shift+super+key`
/// chord plus Ghostty's prefix flags (combinable in any order, e.g.
/// `keybind = global:unconsumed:ctrl+a=reload_config`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindTrigger {
    pub chord: String,
    /// `global:` — grabbed on the X11 root so it fires while unfocused.
    /// Also matches the local keybind table (the grab eats the key when
    /// live, so no double-fire). Always consumes the press.
    pub global: bool,
    /// `all:` — apply the action to every surface. Always consumes.
    pub all: bool,
    /// `unconsumed:` — fire the action AND still send the encoded key to
    /// the program. A no-op under `global:`/`all:` (they always
    /// consume — Ghostty `Binding.zig` Flags.consumed).
    pub unconsumed: bool,
    /// `performable:` — only fire while the action is performable.
    pub performable: bool,
    /// `physical:` — match the physical key position (winit `Code`),
    /// not the layout-translated character. `chord` then stores only
    /// the modifier prefix (`ctrl+shift+`) for compare.
    pub physical_code: Option<Code>,
    /// Ghostty key table (`<table>/<trigger>`): the bind lives in the
    /// named table and only matches while that table is active.
    /// `None` is the default table.
    pub table: Option<String>,
    /// Ghostty trigger sequence (`a>b>c=action`): empty for a plain
    /// trigger; ≥2 steps for a sequence. Steps carry their own
    /// modifier mask and may be `physical:` or `catch_all`.
    pub seq: Vec<SeqStep>,
}

/// One step of a `>` trigger sequence (Ghostty `Trigger`):
/// `shift+a`, `ctrl+physical:b`, `catch_all`, `ctrl+catch_all`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeqStep {
    /// Canonical modifier part — the `mods_prefix` form (`"ctrl+alt"`,
    /// `""` when none).
    pub mods: String,
    /// Canonical key name (`"a"`, `"escape"`, `"catch_all"`).
    pub key: String,
    /// `physical:` step — `key` is the normalized name, `code` the
    /// winit position to compare.
    pub code: Option<Code>,
    /// `catch_all` step — matches any key not otherwise bound (with
    /// the step's modifiers when `mods` is non-empty).
    pub catch_all: bool,
}

/// A resolved key press for sequence matching / replay (the surface's
/// `key`/`code`/`modifiers` triple).
#[derive(Debug, Clone)]
pub struct SeqPress {
    /// The layout-translated key.
    pub key: Key,
    /// The physical key position.
    pub code: Code,
    /// The modifiers held with the press.
    pub mods: Modifiers,
}

/// Result of probing a pending trigger sequence (Ghostty `a>b`
/// semantics: a bind whose trigger is a prefix of a longer bound
/// sequence is shadowed — it stays pending, never fires).
#[derive(Debug)]
pub enum SeqProbe {
    /// `presses` exactly equals a bound sequence (and no longer bound
    /// sequence extends it). Carries the trigger, action and the
    /// matched table's name like `lookup_keybind_tabled`.
    Fire(KeybindTrigger, Option<TermAction>, Option<String>),
    /// `presses` is a proper prefix of at least one bound sequence —
    /// keep collecting.
    Continue,
    /// No bound sequence starts with `presses`.
    Miss,
}

impl AppConfig {
    /// action))` where the trigger carries the Ghostty prefix flags
    /// (`global:`/`all:`/`unconsumed:`/`performable:`); the `None`
    /// action is an explicit `unbind`, `None` overall = no entry.
    /// `global:` binds match here too — while the root grab is live the
    /// grabbed key never reaches the window, so there is no double-fire.
    /// `physical:` triggers compare `code` (the key POSITION), not the
    /// layout-translated character — their `chord` field carries only
    /// the modifier prefix for compare (`<mods>physical:<name>`).
    pub fn lookup_keybind(
        &self,
        key: &Key,
        code: Code,
        mods: Modifiers,
    ) -> Option<(KeybindTrigger, Option<TermAction>)> {
        let chord = chord_of(key, mods);
        let mods_part = mods_prefix(mods);
        self.keybinds
            .iter()
            .rev() // last wins
            .find(|(t, _)| {
                t.table.is_none()
                    && match t.physical_code {
                        // Physical binds fire on key position regardless of the
                        // layout-translated character (unnamed keys included).
                        Some(pc) => pc == code && chord_mods(&t.chord) == mods_part,
                        None => chord.as_deref() == Some(t.chord.as_str()),
                    }
            })
            .map(|(t, a)| (t.clone(), a.clone()))
    }

    /// Ghostty `catch_all` fallback — a bind whose key is `catch_all`
    /// fires only when the exact press is otherwise unbound. Lookup
    /// order (Ghostty `Binding.zig` doc on `keybind`): the exact
    /// press first (the caller's plain lookup), then `catch_all` with
    /// the press's modifiers, then bare `catch_all`. Searched
    /// innermost table → outermost → default.
    pub fn lookup_catch_all(
        &self,
        mods: Modifiers,
        tables: &[String],
    ) -> Option<(KeybindTrigger, Option<TermAction>, Option<String>)> {
        let mods_part = mods_prefix(mods);
        let scopes = tables
            .iter()
            .rev()
            .map(|t| Some(t.as_str()))
            .chain(std::iter::once(None));
        let hit = |scope: Option<&str>, want: &str| {
            self.keybinds
                .iter()
                .rev()
                .find(|(t, _)| {
                    t.table.as_deref() == scope
                        && t.seq.is_empty()
                        && match t.physical_code {
                            // `physical:` never pairs with catch_all.
                            Some(_) => false,
                            None => t.chord == want,
                        }
                })
                .map(|(t, a)| (t.clone(), a.clone(), scope.map(str::to_string)))
        };
        if !mods_part.is_empty() {
            let modded = format!("{mods_part}+catch_all");
            for scope in scopes.clone() {
                if let Some(found) = hit(scope, &modded) {
                    return Some(found);
                }
            }
        }
        for scope in scopes {
            if let Some(found) = hit(scope, "catch_all") {
                return Some(found);
            }
        }
        None
    }

    /// Probe a pending `>` trigger sequence against the bind table.
    /// `presses` is the already-collected prefix plus the current
    /// press. Active key tables are searched innermost-first, then the
    /// default map — matching `lookup_keybind_tabled` scope order.
    /// Within a scope a longer bound sequence shadows an exact match:
    /// the prefix waits (Ghostty "the sequence will override the
    /// previous binding").
    pub fn seq_probe(&self, presses: &[SeqPress], tables: &[String]) -> SeqProbe {
        let scopes = tables
            .iter()
            .rev()
            .map(|t| Some(t.as_str()))
            .chain(std::iter::once(None));
        for scope in scopes {
            let mut extended = false;
            let mut exact = None;
            for (t, a) in self.keybinds.iter().rev() {
                if t.table.as_deref() != scope || t.seq.is_empty() {
                    continue;
                }
                if t.seq.len() > presses.len() && seq_steps_match(&t.seq[..presses.len()], presses)
                {
                    extended = true;
                } else if t.seq.len() == presses.len() && seq_steps_match(&t.seq, presses) {
                    exact = Some((t.clone(), a.clone()));
                }
            }
            if extended {
                return SeqProbe::Continue;
            }
            if let Some((t, a)) = exact {
                return SeqProbe::Fire(t, a, scope.map(str::to_string));
            }
        }
        SeqProbe::Miss
    }

    /// Lookup with active key tables (Ghostty `key_table`). The stack is
    /// searched innermost-last → outermost; the first table with an
    /// entry for the key wins (an `unbind` there also shadows the outer
    /// tables and the default map — the key then falls through to
    /// literal bytes). Returns the matched table's name alongside the
    /// entry so the caller can retire one-shot tables.
    pub fn lookup_keybind_tabled(
        &self,
        key: &Key,
        code: Code,
        mods: Modifiers,
        tables: &[String],
    ) -> Option<(KeybindTrigger, Option<TermAction>, Option<String>)> {
        let chord = chord_of(key, mods);
        let mods_part = mods_prefix(mods);
        let hit = |table: Option<&str>| {
            self.keybinds
                .iter()
                .rev()
                .find(|(t, _)| {
                    t.table.as_deref() == table
                        && t.seq.is_empty()
                        && match t.physical_code {
                            Some(pc) => pc == code && chord_mods(&t.chord) == mods_part,
                            None => chord.as_deref() == Some(t.chord.as_str()),
                        }
                })
                .map(|(t, a)| (t.clone(), a.clone()))
        };
        for name in tables.iter().rev() {
            if let Some(found) = hit(Some(name.as_str())) {
                return Some((found.0, found.1, Some(name.clone())));
            }
        }
        if let Some((t, a)) = self.lookup_keybind(key, code, mods) {
            return Some((t, a, None));
        }
        // `catch_all` (Ghostty): the key matched nothing — consult
        // `<mods>+catch_all`, then bare `catch_all`.
        self.lookup_catch_all(mods, tables)
    }
}

/// One modifier name → the physical `Code`s it covers and the
/// `Modifiers` bit it stands for. Generic names cover both sides
/// (Ghostty: `ctrl` remaps `left_ctrl` and `right_ctrl`).
pub(super) fn mod_name_codes(name: &str) -> Option<(Vec<Code>, Modifiers)> {
    let (codes, bit) = match name {
        "shift" => (vec![Code::ShiftLeft, Code::ShiftRight], Modifiers::SHIFT),
        "ctrl" | "control" => (
            vec![Code::ControlLeft, Code::ControlRight],
            Modifiers::CONTROL,
        ),
        "alt" | "opt" | "option" => (vec![Code::AltLeft, Code::AltRight], Modifiers::ALT),
        "super" | "cmd" | "command" => (vec![Code::MetaLeft, Code::MetaRight], Modifiers::META),
        "left_shift" => (vec![Code::ShiftLeft], Modifiers::SHIFT),
        "right_shift" => (vec![Code::ShiftRight], Modifiers::SHIFT),
        "left_ctrl" | "left_control" => (vec![Code::ControlLeft], Modifiers::CONTROL),
        "right_ctrl" | "right_control" => (vec![Code::ControlRight], Modifiers::CONTROL),
        "left_alt" | "left_opt" | "left_option" => (vec![Code::AltLeft], Modifiers::ALT),
        "right_alt" | "right_opt" | "right_option" => (vec![Code::AltRight], Modifiers::ALT),
        "left_super" | "left_cmd" | "left_command" => (vec![Code::MetaLeft], Modifiers::META),
        "right_super" | "right_cmd" | "right_command" => (vec![Code::MetaRight], Modifiers::META),
        _ => return None,
    };
    Some((codes, bit))
}

/// `key-remap` value — `from=to`. Ghostty semantics: remaps are not
/// transitive, generic `from` expands to both sides, `to` sidedness is
/// irrelevant to a bitfield of semantic modifiers.
pub(super) fn parse_key_remap(value: &str) -> Result<Vec<(Code, Modifiers)>, String> {
    let (from, to) = value
        .split_once('=')
        .ok_or_else(|| format!("bad key-remap {value:?} (want from=to)"))?;
    let (from_codes, _) =
        mod_name_codes(from.trim()).ok_or_else(|| format!("bad key-remap source {from:?}"))?;
    let (_, to_bit) =
        mod_name_codes(to.trim()).ok_or_else(|| format!("bad key-remap target {to:?}"))?;
    Ok(from_codes.iter().map(|c| (*c, to_bit)).collect())
}

/// A key-table name is non-empty and excludes `/`, `=`, `+`, `>`
/// (Ghostty: `+`/`>` are keybind syntax).
pub(super) fn is_key_table_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '=', '+', '>'])
}

/// `ctrl+shift+c=copy` → (trigger, Some(Copy)); an empty action or
/// `none`/`unbind` disables the chord.
pub(super) fn parse_keybind(value: &str) -> Result<(KeybindTrigger, Option<TermAction>), String> {
    let (chord, action) = value
        .split_once('=')
        .ok_or_else(|| format!("keybind needs `<chord>=<action>`: {value:?}"))?;
    let raw = chord.trim();
    // Ghostty key tables: `<table>/<trigger>` — the table name comes
    // first and may contain anything except `/`, `=`, `+`, `>`
    // (`+`/`>` are binding syntax). A leading segment with a `+` is a
    // modifier, not a table (`ctrl+/` is a chord, not a table prefix).
    let (table, raw) = match raw.split_once('/') {
        Some((name, rest)) if is_key_table_name(name) => (Some(name.to_ascii_lowercase()), rest),
        _ => (None, raw),
    };
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    // Ghostty trigger prefixes — any order, each at most once:
    // `global:` (X11 root grab), `all:` (every surface), `unconsumed:`
    // (fire the action and still send the encoded key), `performable:`
    // (fire only while performable). e.g. `global:unconsumed:ctrl+a`.
    let (mut global, mut all, mut unconsumed, mut performable, mut physical) =
        (false, false, false, false, false);
    let mut rest = lower.as_str();
    while let Some((prefix, tail)) = rest.split_once(':') {
        let flag = match prefix {
            "global" => &mut global,
            "all" => &mut all,
            "unconsumed" => &mut unconsumed,
            "performable" => &mut performable,
            "physical" => &mut physical,
            _ => break,
        };
        if *flag {
            return Err(format!("keybind {raw:?}: duplicate `{prefix}:` prefix"));
        }
        *flag = true;
        rest = tail;
    }
    // Ghostty trigger sequences: `a>b>c` — each `>`-separated step is
    // its own trigger (modifiers, `physical:`, `catch_all` allowed per
    // step). The press of the first step enters a pending state; the
    // action fires once the whole sequence is typed.
    let steps: Vec<&str> = rest.split('>').collect();
    let (chord, physical_code, seq) = if steps.len() > 1 {
        if physical {
            return Err(format!(
                "keybind {raw:?}: `physical:` is per-step inside a `>` sequence"
            ));
        }
        if global {
            return Err(format!(
                "keybind {raw:?}: `global:` cannot grab a `>` sequence \
                 (the grab covers one key only)"
            ));
        }
        let seq: Result<Vec<SeqStep>, String> = steps.iter().map(|s| parse_seq_step(s)).collect();
        let seq = seq?;
        let display = seq.iter().map(seq_step_chord).collect::<Vec<_>>().join(">");
        (display, None, seq)
    } else {
        // `physical:` keeps the modifier prefix for compare and resolves the
        // key name to its physical `Code` (US-layout position) — `physical:e`
        // fires on the E-position key whatever the layout maps there.
        let (chord, physical_code) = if physical {
            let (mods, name, code) = parse_physical_chord(rest)?;
            (format!("{mods}physical:{name}"), Some(code))
        } else {
            (normalize_chord(rest)?, None)
        };
        (chord, physical_code, Vec::new())
    };
    let chord = KeybindTrigger {
        chord,
        global,
        all,
        unconsumed,
        performable,
        physical_code,
        table,
        seq,
    };
    let action_raw = action.trim();
    let lower = action_raw.to_ascii_lowercase();
    let action = match lower.as_str() {
        "" | "none" | "unbind" => None,
        _ => Some(
            action_from_str(&lower, action_raw)
                .ok_or_else(|| format!("unknown action {action_raw:?}"))?,
        ),
    };
    Ok((chord, action))
}

/// Ghostty payload escapes inside `"…"`: `\n \r \t \e \\ \" \xNN`.
/// An unquoted payload is taken verbatim.
pub(super) fn parse_payload(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        // Unquoted payloads return the value verbatim — a `\n` an escape
        // decoded to is meaningful and must not be trimmed away.
        return Ok(raw.to_string());
    };
    c_escapes(inner)
}

/// Decode C escapes (`\n \r \t \e \\ \" \xNN`) in `inner`.
pub(super) fn c_escapes(inner: &str) -> Result<String, String> {
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('e') => out.push('\x1b'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('x') => {
                let hi = it.next().and_then(|c| c.to_digit(16));
                let lo = it.next().and_then(|c| c.to_digit(16));
                match (hi, lo) {
                    (Some(hi), Some(lo)) => {
                        out.push(char::from_u32(hi * 16 + lo).unwrap_or('\u{fffd}'))
                    }
                    _ => return Err("bad \\xNN escape".into()),
                }
            }
            other => {
                out.push('\\');
                if let Some(o) = other {
                    out.push(o);
                }
            }
        }
    }
    Ok(out)
}

/// Split a `sequence:` action list on top-level commas — a comma inside
/// a `"…"` payload (e.g. `text:"a,b"`) does not split, `\` escapes a
/// literal quote.
pub(super) fn split_sequence(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

/// Parse `ctrl+shift+arrowup` / `alt+f4` / `super+v` into the canonical
/// `ctrl+alt+shift+super+key` string.
/// A `>` sequence step: `physical:mods+key` or `mods+key`, where the
/// key may be `catch_all`. Flags (`global:`/`all:`/…) are trigger
/// prefixes, not step syntax — they are parsed before the split.
pub(super) fn parse_seq_step(raw: &str) -> Result<SeqStep, String> {
    let step = raw.trim().to_ascii_lowercase();
    if step.is_empty() {
        return Err("empty step in `>` keybind sequence".to_string());
    }
    let (physical, rest) = match step.strip_prefix("physical:") {
        Some(tail) => (true, tail),
        None => (false, step.as_str()),
    };
    if physical {
        let (mods, name, code) = parse_physical_chord(rest)?;
        return Ok(SeqStep {
            mods: mods.trim_end_matches('+').to_string(),
            key: name,
            code: Some(code),
            catch_all: false,
        });
    }
    let chord = normalize_chord(rest)?;
    let (mods, key) = match chord.rsplit_once('+') {
        Some((m, k)) => (m.to_string(), k.to_string()),
        None => (String::new(), chord),
    };
    Ok(SeqStep {
        mods,
        catch_all: key == "catch_all",
        key,
        code: None,
    })
}

/// `press` matches `step`: modifiers must equal the step's mask
/// (`ctrl+catch_all` needs ctrl held; bare `catch_all` takes any
/// mods); `physical:` compares the key position; otherwise the
/// layout-translated key name.
pub(super) fn seq_step_matches(step: &SeqStep, press: &SeqPress) -> bool {
    if step.catch_all {
        return step.mods.is_empty() || mods_prefix(press.mods) == step.mods;
    }
    if mods_prefix(press.mods) != step.mods {
        return false;
    }
    match step.code {
        Some(code) => press.code == code,
        None => key_name_of(&press.key) == Some(step.key.clone()),
    }
}

/// All `steps` match `presses` pairwise (same length required by the
/// caller for an exact hit; callers may pass a step slice prefix).
pub(super) fn seq_steps_match(steps: &[SeqStep], presses: &[SeqPress]) -> bool {
    steps
        .iter()
        .zip(presses)
        .all(|(s, p)| seq_step_matches(s, p))
}

/// The canonical `mods+key` form of a sequence step — used for the
/// trigger's display string and the prefix-shadowing compare at parse.
pub(super) fn seq_step_chord(step: &SeqStep) -> String {
    match step.mods.is_empty() {
        true => step.key.clone(),
        false => format!("{}+{}", step.mods, step.key),
    }
}

pub(super) fn normalize_chord(chord: &str) -> Result<String, String> {
    let mut mods = [false; 4]; // ctrl, alt, shift, super
    let mut key = None;
    for (i, part) in chord.split('+').enumerate() {
        let p = part.trim().to_ascii_lowercase();
        let is_last = i == chord.split('+').count() - 1;
        match p.as_str() {
            "ctrl" => mods[0] = true,
            "alt" => mods[1] = true,
            "shift" => mods[2] = true,
            "super" => mods[3] = true,
            _ => {
                if !is_last || key.is_some() {
                    return Err(format!("bad keybind chord {chord:?}"));
                }
                key = Some(canonical_key_name(&p)?);
            }
        }
    }
    let Some(key) = key else {
        return Err(format!("keybind chord has no key: {chord:?}"));
    };
    let mut out = String::with_capacity(24);
    if mods[0] {
        out.push_str("ctrl+");
    }
    if mods[1] {
        out.push_str("alt+");
    }
    if mods[2] {
        out.push_str("shift+");
    }
    if mods[3] {
        out.push_str("super+");
    }
    out.push_str(&key);
    Ok(out)
}

/// The modifier part of a normalized chord — everything before the
/// last `+` (`"ctrl+shift+e"` → `"ctrl+shift"`, `"physical:e"` → `""`).
pub(super) fn chord_mods(chord: &str) -> &str {
    chord.rsplit_once('+').map(|(m, _)| m).unwrap_or("")
}

/// Canonical `ctrl+alt+shift+super` prefix for a live modifier state —
/// same segment order `chord_of` emits (no trailing `+`, empty when
/// none are held).
pub(super) fn mods_prefix(mods: Modifiers) -> &'static str {
    match (
        mods.contains(Modifiers::CONTROL),
        mods.contains(Modifiers::ALT),
        mods.contains(Modifiers::SHIFT),
        mods.contains(Modifiers::META),
    ) {
        (false, false, false, false) => "",
        (true, false, false, false) => "ctrl",
        (false, true, false, false) => "alt",
        (false, false, true, false) => "shift",
        (false, false, false, true) => "super",
        (true, true, false, false) => "ctrl+alt",
        (true, false, true, false) => "ctrl+shift",
        (true, false, false, true) => "ctrl+super",
        (false, true, true, false) => "alt+shift",
        (false, true, false, true) => "alt+super",
        (false, false, true, true) => "shift+super",
        (true, true, true, false) => "ctrl+alt+shift",
        (true, true, false, true) => "ctrl+alt+super",
        (true, false, true, true) => "ctrl+shift+super",
        (false, true, true, true) => "alt+shift+super",
        (true, true, true, true) => "ctrl+alt+shift+super",
    }
}

/// Parse a `physical:` chord tail — `<mods>+<keyname>` →
/// (mods prefix, key name, winit `Code` for its US-layout position).
pub(super) fn parse_physical_chord(chord: &str) -> Result<(String, String, Code), String> {
    let mut mods = [false; 4]; // ctrl, alt, shift, super
    let mut out = (String::new(), None, None);
    let mut parts = chord.split('+').peekable();
    while let Some(part) = parts.next() {
        let p = part.trim().to_ascii_lowercase();
        match p.as_str() {
            "ctrl" => mods[0] = true,
            "alt" => mods[1] = true,
            "shift" => mods[2] = true,
            "super" => mods[3] = true,
            _ => {
                if parts.peek().is_some() || out.1.is_some() {
                    return Err(format!("bad keybind chord {chord:?}"));
                }
                let name = canonical_key_name(&p)?;
                let code = physical_code_of(&name)
                    .ok_or_else(|| format!("no physical code for key {p:?}"))?;
                out.1 = Some(name);
                out.2 = Some(code);
            }
        }
    }
    if mods[0] {
        out.0.push_str("ctrl+");
    }
    if mods[1] {
        out.0.push_str("alt+");
    }
    if mods[2] {
        out.0.push_str("shift+");
    }
    if mods[3] {
        out.0.push_str("super+");
    }
    match (out.1, out.2) {
        (Some(name), Some(code)) => Ok((out.0, name, code)),
        _ => Err(format!("keybind chord has no key: {chord:?}")),
    }
}

/// Ghostty `physical:` key name → winit/keyboard-types `Code` (the
/// US-QWERTY position the name refers to).
pub(super) fn physical_code_of(name: &str) -> Option<Code> {
    let n = name.to_ascii_lowercase();
    if n.len() == 1 {
        let c = n.chars().next()?;
        return match c {
            'a'..='z' => format!("Key{}", c.to_ascii_uppercase()).parse().ok(),
            '0'..='9' => format!("Digit{c}").parse().ok(),
            ',' => Some(Code::Comma),
            '.' => Some(Code::Period),
            '/' => Some(Code::Slash),
            '-' => Some(Code::Minus),
            '=' => Some(Code::Equal),
            '[' => Some(Code::BracketLeft),
            ']' => Some(Code::BracketRight),
            ';' => Some(Code::Semicolon),
            '\'' => Some(Code::Quote),
            '`' => Some(Code::Backquote),
            '\\' => Some(Code::Backslash),
            _ => None,
        };
    }
    if let Some(digits) = n.strip_prefix('f')
        && digits.parse::<u8>().is_ok_and(|d| (1..=24).contains(&d))
    {
        return format!("F{digits}").parse().ok();
    }
    let code = match n.as_str() {
        "arrowup" => "ArrowUp",
        "arrowdown" => "ArrowDown",
        "arrowleft" => "ArrowLeft",
        "arrowright" => "ArrowRight",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "home" => "Home",
        "end" => "End",
        "insert" => "Insert",
        "delete" => "Delete",
        "backspace" => "Backspace",
        "tab" => "Tab",
        "enter" => "Enter",
        "escape" => "Escape",
        "space" => "Space",
        _ => return None,
    };
    code.parse().ok()
}

/// Canonical key names used in chords: single chars stay single,
/// named keys use lowercase `arrowup`, `f4`, `pageup`, …
pub(super) fn canonical_key_name(name: &str) -> Result<String, String> {
    const NAMES: &[&str] = &[
        "arrowup",
        "arrowdown",
        "arrowleft",
        "arrowright",
        "pageup",
        "pagedown",
        "home",
        "end",
        "insert",
        "delete",
        "backspace",
        "tab",
        "enter",
        "escape",
        "space",
    ];
    let n = name.to_ascii_lowercase();
    // Ghostty `catch_all` — a pseudo-key matching any otherwise
    // unbound press.
    if n == "catch_all" || n.len() == 1 || NAMES.contains(&n.as_str()) {
        return Ok(n);
    }
    if let Some(digits) = n.strip_prefix('f')
        && !digits.is_empty()
        && digits.parse::<u8>().is_ok_and(|d| (1..=24).contains(&d))
    {
        return Ok(n);
    }
    Err(format!("unknown key name {name:?}"))
}

/// Action names for `keybind =` right-hand sides — also resolves
/// `command-palette-entry` `action:` payloads (same table).
pub fn action_from_str(name: &str, raw: &str) -> Option<TermAction> {
    Some(match name {
        // Ghostty payload actions — `keybind = chord=text:"hi\n"` types
        // the literal text; `esc:`/`csi:` prepend `\e`/`\e[`. Payload
        // keeps the config line's case, so these read `raw` not `name`.
        _ if name.starts_with("text:") => TermAction::TypeText(parse_payload(&raw[5..]).ok()?),
        _ if name.starts_with("csi:") => TermAction::CsiSeq(parse_payload(&raw[4..]).ok()?),
        _ if name.starts_with("esc:") => TermAction::EscSeq(parse_payload(&raw[4..]).ok()?),
        // Ghostty `sequence:a,b` — every action runs in order on one
        // chord. Commas inside a `text:"…,…"` payload don't split.
        _ if name.starts_with("sequence:") => {
            let inner = &raw["sequence:".len()..];
            let parts = split_sequence(inner);
            if parts.is_empty() {
                return None;
            }
            let actions: Option<Vec<TermAction>> = parts
                .iter()
                .map(|p| action_from_str(&p.to_lowercase(), p))
                .collect();
            TermAction::Sequence(actions?)
        }
        _ if name.starts_with("scroll_to_fraction:") => {
            let f: f64 = name["scroll_to_fraction:".len()..].parse().ok()?;
            TermAction::ScrollToFraction(f.clamp(0.0, 1.0))
        }
        _ if name.starts_with("scroll_to_row:") => {
            let n: usize = name["scroll_to_row:".len()..].parse().ok()?;
            TermAction::ScrollToRow(n)
        }
        "ignore" => TermAction::Ignore,
        "copy_to_clipboard" => TermAction::Copy,
        "copy_url_to_clipboard" => TermAction::CopyUrlToClipboard,
        "copy_title_to_clipboard" => TermAction::CopyTitleToClipboard,
        "paste_from_clipboard" => TermAction::Paste,
        "paste_from_selection" => TermAction::PasteFromSelection,
        "prompt_surface_title" => TermAction::PromptTitle,
        "prompt_tab_title" => TermAction::PromptTabTitle,
        "prompt_window_title" => TermAction::PromptWindowTitle,
        // Ghostty `set_surface_title:text` / `set_tab_title:text` /
        // `set_window_title:text` — the raw payload keeps its case and
        // spaces.
        _ if name.starts_with("set_surface_title:") => {
            TermAction::SetSurfaceTitle(raw["set_surface_title:".len()..].to_string())
        }
        _ if name.starts_with("set_tab_title:") => {
            TermAction::SetTabTitle(raw["set_tab_title:".len()..].to_string())
        }
        _ if name.starts_with("set_window_title:") => {
            TermAction::SetWindowTitle(raw["set_window_title:".len()..].to_string())
        }
        // Ghostty `move_tab_to_new_window` — detach the focused tab into
        // a new OS window (drag tear-off's keybind spelling).
        "move_tab_to_new_window" => TermAction::MoveTabToNewWindow,
        // Ghostty `toggle_mouse_reporting` — stop forwarding pointer
        // events to the program; the app recaptures them (selection,
        // scroll, context menu) until toggled again.
        "toggle_mouse_reporting" => TermAction::ToggleMouseReporting,
        // Ghostty `toggle_readonly` — the surface takes no input until
        // toggled off (key bytes, committed text, pastes, payloads).
        "toggle_readonly" => TermAction::ToggleReadonly,
        // Ghostty `cancel` — dismiss the open transient (search, hints,
        // keyboard selection, prompts, palette).
        "cancel" => TermAction::Cancel,
        // Ghostty split focus shorthand for `goto_split:next|previous`.
        "next_split" => TermAction::FocusNextPane,
        "previous_split" => TermAction::FocusPrevPane,
        // Ghostty `open_url` — open the link under the pointer.
        "open_url" => TermAction::OpenUrlUnderCursor,
        // Ghostty key tables (1.3): `activate_key_table:name` pushes a
        // modal layer; `deactivate_key_table` pops the innermost;
        // `deactivate_all_key_tables` clears the stack.
        _ if name.starts_with("activate_key_table_once:") => {
            TermAction::ActivateKeyTableOnce(raw["activate_key_table_once:".len()..].to_string())
        }
        _ if name.starts_with("activate_key_table:") => {
            TermAction::ActivateKeyTable(raw["activate_key_table:".len()..].to_string())
        }
        "deactivate_key_table" => TermAction::DeactivateKeyTable,
        "deactivate_all_key_tables" => TermAction::DeactivateAllKeyTables,
        "end_key_sequence" => TermAction::EndKeySequence,
        "undo" => TermAction::Undo,
        "redo" => TermAction::Redo,
        "toggle_mark" => TermAction::ToggleMark,
        // Ghostty `jump_to_mark:previous|next`.
        _ if name.starts_with("jump_to_mark:") => match &name["jump_to_mark:".len()..] {
            "previous" | "prev" => TermAction::JumpToMark(-1),
            "next" => TermAction::JumpToMark(1),
            _ => return None,
        },
        // Ghostty `cursor_key:<up|down|left|right|home|end|page_up|
        // page_down>` — emits the escape sequence a physical cursor
        // keypress would send, honoring DECCKM application mode.
        _ if name.starts_with("cursor_key:") => {
            use crate::keys::CursorKeyDir as D;
            TermAction::CursorKey(match &name["cursor_key:".len()..] {
                "up" => D::Up,
                "down" => D::Down,
                "right" => D::Right,
                "left" => D::Left,
                "home" => D::Home,
                "end" => D::End,
                "page_up" => D::PageUp,
                "page_down" => D::PageDown,
                _ => return None,
            })
        }
        // Ghostty `hide_all_windows` — minimize every window.
        "hide_all_windows" => TermAction::HideAllWindows,
        "inspector" => TermAction::Inspector,
        "inspector:toggle" => TermAction::Inspector,
        "inspector:show" => TermAction::InspectorSet(true),
        "inspector:hide" => TermAction::InspectorSet(false),
        "new_tab" => TermAction::NewTab,
        "close_tab" => TermAction::CloseTab,
        "close_surface" => TermAction::CloseSurface,
        "new_window" => TermAction::NewWindow,
        "toggle_quick_terminal" => TermAction::ToggleQuickTerminal,
        "last_tab" => TermAction::LastTab,
        "close_window" => TermAction::CloseWindow,
        "close_all_windows" => TermAction::CloseAllWindows,
        "close_all_tabs" => TermAction::CloseAllTabs,
        "close_other_tabs" => TermAction::CloseOtherTabs,
        "toggle_tab_bar" => TermAction::ToggleTabBar,
        "next_tab" => TermAction::NextTab,
        "previous_tab" => TermAction::PrevTab,
        "reset_font_size" => TermAction::FontReset,
        // Ghostty `increase_font_size:pt` / `decrease_font_size:pt`;
        // a bare action name steps 1pt.
        _ if name.strip_prefix("increase_font_size").is_some() => {
            let pts = name["increase_font_size".len()..]
                .strip_prefix(':')
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(1)
                .clamp(1, 48);
            TermAction::IncreaseFontSize(pts)
        }
        _ if name.strip_prefix("decrease_font_size").is_some() => {
            let pts = name["decrease_font_size".len()..]
                .strip_prefix(':')
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(1)
                .clamp(1, 48);
            TermAction::DecreaseFontSize(pts)
        }
        // Ghostty `set_font_size:pt` — absolute point size.
        _ if name.starts_with("set_font_size:") => {
            let pt: f32 = name["set_font_size:".len()..].parse().ok()?;
            TermAction::SetFontSize(pt.clamp(6.0, 96.0))
        }
        "clear_scrollback" => TermAction::ClearScrollback,
        "clear_screen" => TermAction::ClearScreen,
        "reset" => TermAction::Reset,
        // Ghostty `crash:<thread>` — a deliberate fatal crash for
        // exercising crash reporting. The reference parameter picks
        // the thread (main|io|render); SIGABRT on any thread aborts the
        // process identically, so we validate the name and crash here.
        "crash" => TermAction::Crash,
        _ if name
            .strip_prefix("crash:")
            .is_some_and(|t| matches!(t, "main" | "io" | "render")) =>
        {
            TermAction::Crash
        }
        "search" => TermAction::Search,
        "start_search" => TermAction::StartSearch,
        "end_search" => TermAction::EndSearch,
        "search_selection" => TermAction::SearchSelection,
        // Ghostty `search:text` — sets the search bar's query.
        _ if name.starts_with("search:") => {
            TermAction::SearchFor(raw["search:".len()..].to_string())
        }
        "navigate_search:next" => TermAction::NavigateSearch(1),
        "navigate_search:previous" => TermAction::NavigateSearch(-1),
        "toggle_mouse_visibility" => TermAction::ToggleMouseVisibility,
        // Ghostty `adjust_selection:left|right|up|down|home|end|
        // page_up|page_down|escape` — keyboard selection moves.
        _ if name.starts_with("adjust_selection:") => {
            let d = &name["adjust_selection:".len()..];
            TermAction::AdjustSelection(match d {
                "left" => AdjustSel::Left,
                "right" => AdjustSel::Right,
                "up" => AdjustSel::Up,
                "down" => AdjustSel::Down,
                "home" => AdjustSel::Home,
                "end" => AdjustSel::End,
                "page_up" => AdjustSel::PageUp,
                "page_down" => AdjustSel::PageDown,
                "escape" => AdjustSel::Escape,
                _ => return None,
            })
        }
        // Ghostty `jump_to_prompt:N` — scroll N prompt marks (signed).
        _ if name.starts_with("jump_to_prompt:") => {
            let n: i32 = name["jump_to_prompt:".len()..].parse().ok()?;
            TermAction::JumpToPrompt(n)
        }
        "select_all" => TermAction::SelectAll,
        "start_selection" => TermAction::StartSelection,
        "scroll_to_top" => TermAction::ScrollToTop,
        "scroll_to_bottom" => TermAction::ScrollToBottom,
        "scroll_page_up" => TermAction::ScrollPageUp,
        "scroll_page_down" => TermAction::ScrollPageDown,
        // Ghostty `scroll_page_lines:N` — signed line count.
        _ if name.starts_with("scroll_page_lines:") => {
            let n: i32 = name["scroll_page_lines:".len()..].parse().ok()?;
            TermAction::ScrollPageLines(n)
        }
        // Ghostty `scroll_page_fractional:f` — a fraction of the page,
        // -1.0..=1.0.
        _ if name.starts_with("scroll_page_fractional:") => {
            let f: f64 = name["scroll_page_fractional:".len()..].parse().ok()?;
            TermAction::ScrollPageFractional(f.clamp(-1.0, 1.0))
        }
        // Ghostty `move_tab:N` — signed slot move.
        _ if name.starts_with("move_tab:") => {
            let n: i32 = name["move_tab:".len()..].parse().ok()?;
            TermAction::MoveTab(n)
        }
        "url_hints" => TermAction::UrlHints,
        "copy_last_output" => TermAction::CopyLastOutput,
        "open_scrollback_editor" => TermAction::OpenScrollbackEditor,
        "reload_config" => TermAction::ReloadConfig,
        "toggle_split_zoom" => TermAction::PaneZoom,
        "quit" => TermAction::Quit,
        "equalize_splits" => TermAction::EqualizeSplits,
        "toggle_fullscreen" => TermAction::Fullscreen,
        "toggle_maximize" => TermAction::ToggleMaximize,
        "toggle_window_float_on_top" => TermAction::ToggleWindowFloatOnTop,
        "toggle_window_decorations" => TermAction::ToggleWindowDecorations,
        "toggle_background_opacity" => TermAction::ToggleBackgroundOpacity,
        "toggle_command_palette" => TermAction::Palette,
        "settings" => TermAction::Settings,
        // Ghostty `write_*_file[:open|copy|paste]` — the suffix names
        // what to do with the written temp file.
        _ if name.starts_with("write_screen_file") => {
            TermAction::WriteScreenFile(file_sink(&name["write_screen_file".len()..])?)
        }
        _ if name.starts_with("write_scrollback_file") => {
            TermAction::WriteScrollbackFile(file_sink(&name["write_scrollback_file".len()..])?)
        }
        _ if name.starts_with("write_selection_file") => {
            TermAction::WriteSelectionFile(file_sink(&name["write_selection_file".len()..])?)
        }
        _ if name.starts_with("write_last_output_file") => {
            TermAction::WriteLastOutputFile(file_sink(&name["write_last_output_file".len()..])?)
        }
        "open_config" => TermAction::OpenConfig,
        "scroll_to_selection" => TermAction::ScrollToSelection,
        "clear_selection" => TermAction::ClearSelection,
        // Ghostty `goto_tab:N` — select the Nth tab (1-based).
        _ if name.starts_with("goto_tab:") => {
            let n: usize = name["goto_tab:".len()..].parse().ok()?;
            TermAction::SelectTab(n)
        }
        // Ghostty `keybind = ...=new_split:right` — direction arg selects
        // which side the new pane lands on (`auto` picks by pane aspect).
        _ if name.strip_prefix("new_split:").is_some() => match &name["new_split:".len()..] {
            "right" => TermAction::SplitRight,
            "auto" => TermAction::SplitAuto,
            "down" => TermAction::SplitDown,
            "left" => TermAction::SplitLeft,
            "up" => TermAction::SplitUp,
            _ => return None,
        },
        // Ghostty `keybind = ...=goto_split:left` — directional focus,
        // previous/next cycle, top/bottom = first/last pane.
        _ if name.strip_prefix("goto_split:").is_some() => match &name["goto_split:".len()..] {
            "left" => TermAction::FocusPaneDir {
                horizontal: true,
                forward: false,
            },
            "right" => TermAction::FocusPaneDir {
                horizontal: true,
                forward: true,
            },
            "up" => TermAction::FocusPaneDir {
                horizontal: false,
                forward: false,
            },
            "down" => TermAction::FocusPaneDir {
                horizontal: false,
                forward: true,
            },
            "previous" => TermAction::FocusPrevPane,
            "next" => TermAction::FocusNextPane,
            "top" => TermAction::GotoSplit(0),
            "bottom" => TermAction::GotoSplit(usize::MAX),
            _ => return None,
        },
        // Ghostty `keybind = ...=resize_split:up[,10]` — optional `,px`
        // amount; without one it uses the 48pt arrow-key step.
        _ if name.strip_prefix("resize_split:").is_some() => {
            let arg = &name["resize_split:".len()..];
            let (dir, amount) = arg.split_once(',').map_or((arg, 48), |(d, a)| {
                (d, a.trim().parse::<i32>().unwrap_or(48))
            });
            let (horizontal, forward) = match dir {
                "left" => (true, false),
                "right" => (true, true),
                "up" => (false, false),
                "down" => (false, true),
                _ => return None,
            };
            TermAction::ResizePane {
                horizontal,
                forward,
                px: amount,
            }
        }
        _ => return None,
    })
}

/// Ghostty's `:action` suffix on `write_*_file` — `open` is the bare
/// default; `copy`/`paste` route the file path instead.
pub(super) fn file_sink(suffix: &str) -> Option<FileSink> {
    match suffix {
        "" | ":open" => Some(FileSink::Open),
        ":copy" => Some(FileSink::Copy),
        ":paste" => Some(FileSink::Paste),
        _ => None,
    }
}

/// Canonical `ctrl+alt+shift+super+key` string for a live key press.
pub(super) fn chord_of(key: &Key, mods: Modifiers) -> Option<String> {
    let mut out = String::with_capacity(24);
    if mods.contains(Modifiers::CONTROL) {
        out.push_str("ctrl+");
    }
    if mods.contains(Modifiers::ALT) {
        out.push_str("alt+");
    }
    if mods.contains(Modifiers::SHIFT) {
        out.push_str("shift+");
    }
    if mods.contains(Modifiers::META) {
        out.push_str("super+");
    }
    let key_name = key_name_of(key)?;
    out.push_str(&key_name);
    Some(out)
}

/// The canonical key name part of `chord_of` (no modifier prefix).
pub(super) fn key_name_of(key: &Key) -> Option<String> {
    Some(match key {
        Key::Character(c) if c.as_str() == " " => "space".to_string(),
        Key::Character(c) => c.to_ascii_lowercase(),
        Key::Named(named) => named_key_name(*named)?,
    })
}

pub(super) fn named_key_name(key: NamedKey) -> Option<String> {
    let s = match key {
        NamedKey::ArrowUp => "arrowup".to_string(),
        NamedKey::ArrowDown => "arrowdown".to_string(),
        NamedKey::ArrowLeft => "arrowleft".to_string(),
        NamedKey::ArrowRight => "arrowright".to_string(),
        NamedKey::PageUp => "pageup".to_string(),
        NamedKey::PageDown => "pagedown".to_string(),
        NamedKey::Home => "home".to_string(),
        NamedKey::End => "end".to_string(),
        NamedKey::Insert => "insert".to_string(),
        NamedKey::Delete => "delete".to_string(),
        NamedKey::Backspace => "backspace".to_string(),
        NamedKey::Tab => "tab".to_string(),
        NamedKey::Enter => "enter".to_string(),
        NamedKey::Escape => "escape".to_string(),
        NamedKey::F1 => "f1".to_string(),
        NamedKey::F2 => "f2".to_string(),
        NamedKey::F3 => "f3".to_string(),
        NamedKey::F4 => "f4".to_string(),
        NamedKey::F5 => "f5".to_string(),
        NamedKey::F6 => "f6".to_string(),
        NamedKey::F7 => "f7".to_string(),
        NamedKey::F8 => "f8".to_string(),
        NamedKey::F9 => "f9".to_string(),
        NamedKey::F10 => "f10".to_string(),
        NamedKey::F11 => "f11".to_string(),
        NamedKey::F12 => "f12".to_string(),
        _ => return None,
    };
    Some(s)
}
