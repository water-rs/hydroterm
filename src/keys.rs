//! Keyboard input → bytes to the PTY. Covers the xterm/VT encoding matrix:
//! application-cursor modes, modifier parameters, function keys, Alt
//! meta-prefixed text, and the kitty keyboard-protocol disambiguation flag.

use alacritty_terminal::term::TermMode;
use keyboard_types::{Code, Key, Modifiers, NamedKey};
use waterui::component::{Shortcut, ShortcutKey, ShortcutNamedKey};

/// Build the byte sequence for a key press. `text` is the already-composed
/// text for the key when the platform produced it (text input comes via
/// `TextInput` separately; here we only care about control/alt paths and
/// named keys).
///
/// `option_as_alt` controls whether `Modifiers::ALT` prefixes printable
/// `Key::Character` presses with `ESC`. On macOS this reflects
/// `macos-option-as-alt` for the held Option key; named keys (such as
/// `Option+Backspace`) still encode regardless.
pub fn key_to_bytes(
    key: &Key,
    code: Code,
    mods: Modifiers,
    mode: TermMode,
    option_as_alt: bool,
) -> Option<Vec<u8>> {
    let shift = mods.contains(Modifiers::SHIFT);
    let ctrl = mods.contains(Modifiers::CONTROL);
    let alt = mods.contains(Modifiers::ALT) || mods.contains(Modifiers::META);
    let kitty = mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL);

    if let Key::Named(named) = key {
        if let Some(bytes) = named_key_bytes(*named, code, mods, mode) {
            return Some(prefix_alt(bytes, alt));
        }
        if kitty && let Some(bytes) = kitty_named(*named, mods, mode) {
            return Some(bytes);
        }
        return None;
    }

    let Key::Character(text) = key else {
        return None;
    };
    let ch = text.chars().next()?;

    // Ctrl+letter → C0 control codes; this is also the terminal-action lane
    // (Ctrl+Shift+C/V are intercepted before this function).
    if ctrl {
        let base = ch.to_ascii_lowercase();
        let n = match base {
            'a'..='z' => Some(base as u8 - b'a' + 1),
            ' ' => Some(0),
            '2' | '@' => Some(0),
            '3' | '[' => Some(0x1b),
            '4' | '\\' => Some(0x1c),
            '5' | ']' => Some(0x1d),
            '6' | '^' => Some(0x1e),
            '7' | '_' => Some(0x1f),
            '8' | '?' => Some(0x7f),
            _ => None,
        };
        if let Some(n) = n {
            if kitty && mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
                return Some(kitty_csi_u(ch as u32, mods, false));
            }
            return Some(prefix_alt(vec![n], alt));
        }
        // Unmapped Ctrl+key: kitty disambiguate reports it as CSI u.
        if kitty && mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
            return Some(kitty_csi_u(ch as u32, mods, false));
        }
        return None;
    }

    // Alt+char → ESC prefix. On macOS, Option only prefixes printable text
    // when `macos-option-as-alt` enables the held Option key; otherwise
    // Option-composed Unicode characters arrive once via `TextInput`.
    let meta_text =
        mods.contains(Modifiers::META) || (mods.contains(Modifiers::ALT) && option_as_alt);
    if meta_text {
        let mut out = vec![0x1b];
        if shift {
            out.extend(text.to_uppercase().as_bytes());
        } else {
            out.extend(text.as_bytes());
        }
        return Some(out);
    }

    // Plain printable characters arrive via TextInput — nothing to do here.
    None
}

/// Bytes for the release half of a key event (kitty report-event-types).
pub fn key_release_bytes(key: &Key, mods: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.contains(TermMode::REPORT_EVENT_TYPES) {
        return None;
    }
    if let Key::Character(text) = key
        && let Some(ch) = text.chars().next()
    {
        let m = kitty_mod(mods);
        return Some(format!("\x1b[{};{m}:3u", ch as u32).into_bytes());
    }
    if let Key::Named(named) = key
        && let Some(num) = kitty_named_number(*named)
    {
        let m = kitty_mod(mods);
        return Some(format!("\x1b[{num};{m}:3u").into_bytes());
    }
    None
}

/// ESC-prefix helper: legacy meta = prepend ESC.
fn prefix_alt(mut bytes: Vec<u8>, alt: bool) -> Vec<u8> {
    if alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

/// xterm modifier parameter: 1 + shift|alt|ctrl|super.
fn xterm_mod(mods: Modifiers) -> u8 {
    1 + mods.contains(Modifiers::SHIFT) as u8
        + (mods.contains(Modifiers::ALT) || mods.contains(Modifiers::META)) as u8 * 2
        + mods.contains(Modifiers::CONTROL) as u8 * 4
        + mods.contains(Modifiers::META) as u8 * 8
}

fn kitty_mod(mods: Modifiers) -> u8 {
    xterm_mod(mods)
}

/// CSI with a modifier parameter: `\x1b[<n>;<m><final>`.
fn csi_mod(n: u8, mods: Modifiers, fin: char) -> Vec<u8> {
    let m = xterm_mod(mods);
    if m == 1 {
        // Both params at their default → omit them entirely: `\e[D`,
        // not `\e[1D` (readline binds only the param-less form).
        if n == 1 {
            format!("\x1b[{fin}").into_bytes()
        } else {
            format!("\x1b[{n}{fin}").into_bytes()
        }
    } else {
        format!("\x1b[{n};{m}{fin}").into_bytes()
    }
}

/// SS3 with optional modifier → `\x1bO<m><final>` or plain `\x1bO<f>`.
fn ss3(mods: Modifiers, fin: char) -> Vec<u8> {
    let m = xterm_mod(mods);
    if m == 1 {
        format!("\x1bO{fin}").into_bytes()
    } else {
        format!("\x1b[1;{m}{fin}").into_bytes()
    }
}

/// Named keys → xterm sequences (respecting application-cursor mode).
fn named_key_bytes(
    named: NamedKey,
    code: Code,
    mods: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    use NamedKey::*;
    let app = mode.contains(TermMode::APP_CURSOR);
    let num = |n: u8| -> Vec<u8> { csi_mod(n, mods, '~') };
    Some(match named {
        ArrowUp => {
            if app {
                ss3(mods, 'A')
            } else {
                csi_mod(1, mods, 'A')
            }
        }
        ArrowDown => {
            if app {
                ss3(mods, 'B')
            } else {
                csi_mod(1, mods, 'B')
            }
        }
        ArrowRight => {
            if app {
                ss3(mods, 'C')
            } else {
                csi_mod(1, mods, 'C')
            }
        }
        ArrowLeft => {
            if app {
                ss3(mods, 'D')
            } else {
                csi_mod(1, mods, 'D')
            }
        }
        Home => {
            if app {
                ss3(mods, 'H')
            } else {
                csi_mod(1, mods, 'H')
            }
        }
        End => {
            if app {
                ss3(mods, 'F')
            } else {
                csi_mod(1, mods, 'F')
            }
        }
        PageUp => num(5),
        PageDown => num(6),
        Insert => num(2),
        Delete => num(3),
        Enter => {
            if mode.contains(TermMode::APP_KEYPAD) && code == Code::NumpadEnter {
                vec![0x1b, b'O', b'M']
            } else if mods.contains(Modifiers::SHIFT) {
                // Shift+Enter (kitty-aware apps read this; harmless otherwise).
                b"\x1b[13;2u".to_vec()
            } else {
                vec![b'\r']
            }
        }
        Tab => {
            if mods.contains(Modifiers::SHIFT) {
                b"\x1b[Z".to_vec()
            } else {
                vec![b'\t']
            }
        }
        Backspace => vec![0x7f],
        Escape => vec![0x1b],
        F1 => ss3(mods, 'P'),
        F2 => ss3(mods, 'Q'),
        F3 => ss3(mods, 'R'),
        F4 => ss3(mods, 'S'),
        F5 => num(15),
        F6 => num(17),
        F7 => num(18),
        F8 => num(19),
        F9 => num(20),
        F10 => num(21),
        F11 => num(23),
        F12 => num(24),
        _ => {
            // Numpad digits/operators under application keypad mode.
            if mode.contains(TermMode::APP_KEYPAD)
                && let Some(fin) = numpad_application_key(code)
            {
                return Some(vec![0x1b, b'O', fin]);
            }
            return None;
        }
    })
}

/// Application-keypad mappings (DECPAM): numpad keys → SS3 letter.
fn numpad_application_key(code: Code) -> Option<u8> {
    Some(match code {
        Code::NumpadEnter => b'M',
        Code::NumpadMultiply => b'j',
        Code::NumpadAdd => b'k',
        Code::NumpadComma => b'l',
        Code::NumpadSubtract => b'm',
        Code::NumpadDecimal => b'n',
        Code::NumpadDivide => b'o',
        Code::Numpad0 => b'p',
        Code::Numpad1 => b'q',
        Code::Numpad2 => b'r',
        Code::Numpad3 => b's',
        Code::Numpad4 => b't',
        Code::Numpad5 => b'u',
        Code::Numpad6 => b'v',
        Code::Numpad7 => b'w',
        Code::Numpad8 => b'x',
        Code::Numpad9 => b'y',
        _ => return None,
    })
}

/// Kitty CSI-u key numbers for named keys.
fn kitty_named_number(named: NamedKey) -> Option<u32> {
    use NamedKey::*;
    Some(match named {
        Escape => 27,
        Enter => 13,
        Tab => 9,
        Backspace => 127,
        Insert => 57399,
        Delete => 57398,
        ArrowLeft => 1,
        ArrowRight => 2,
        ArrowUp => 3,
        ArrowDown => 4,
        PageUp => 5,
        PageDown => 6,
        Home => 7,
        End => 8,
        F1 => 11,
        F2 => 12,
        F3 => 13,
        F4 => 14,
        F5 => 15,
        F6 => 17,
        F7 => 18,
        F8 => 19,
        F9 => 20,
        F10 => 21,
        F11 => 23,
        F12 => 24,
        _ => return None,
    })
}

/// Kitty-protocol encoding for named keys when DISAMBIGUATE is on.
fn kitty_named(named: NamedKey, mods: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let num = kitty_named_number(named)?;
    let m = kitty_mod(mods);
    // Keys that already have unambiguous sequences stay legacy unless the
    // program asked for event types / alternates — mirrors what kitty itself
    // sends for these keys.
    let _ = mode;
    if m == 1 && !mode.contains(TermMode::REPORT_EVENT_TYPES | TermMode::REPORT_ALTERNATE_KEYS) {
        return None;
    }
    Some(format!("\x1b[{num};{m}u").into_bytes())
}

/// `\x1b[<codepoint>;<mods>u` or `<codepoint>;<mods>:3u` for releases.
fn kitty_csi_u(codepoint: u32, mods: Modifiers, release: bool) -> Vec<u8> {
    let m = kitty_mod(mods);
    if release {
        format!("\x1b[{codepoint};{m}:3u").into_bytes()
    } else {
        format!("\x1b[{codepoint};{m}u").into_bytes()
    }
}

#[derive(Clone)]
struct ActionBinding {
    key: ShortcutKey,
    modifiers: Modifiers,
    action: TermAction,
}

impl ActionBinding {
    fn shortcut(&self) -> Shortcut {
        let mut shortcut = Shortcut::new(self.key.clone());
        if self.modifiers.contains(Modifiers::CONTROL) {
            shortcut = shortcut.control();
        }
        if self.modifiers.contains(Modifiers::ALT) {
            shortcut = shortcut.option();
        }
        if self.modifiers.contains(Modifiers::SHIFT) {
            shortcut = shortcut.shift();
        }
        if self.modifiers.contains(Modifiers::META) {
            shortcut = shortcut.command();
        }
        shortcut
    }
}

const fn binding(key: ShortcutKey, modifiers: Modifiers, action: TermAction) -> ActionBinding {
    ActionBinding {
        key,
        modifiers,
        action,
    }
}

fn shortcut_key_matches(
    binding: &ActionBinding,
    key: &Key,
    mods: Modifiers,
    case_sensitive: bool,
) -> bool {
    match (&binding.key, key) {
        (ShortcutKey::Character(expected), Key::Character(pressed)) => {
            // AppKit reports `Cmd+Shift+<letter>` with an uppercase logical
            // key (e.g. `Key::Character("D")` + `META | SHIFT`). Fold ASCII
            // alphabetic keys under `META`/`CONTROL` while keeping shifted
            // punctuation (e.g. `{`/`}` vs `[`/`]`) exact.
            let fold_ascii_letter = !case_sensitive
                || (expected.is_ascii_alphabetic()
                    && mods.intersects(Modifiers::META | Modifiers::CONTROL));
            if fold_ascii_letter {
                let mut chars = pressed.chars();
                matches!(
                    (chars.next(), chars.next()),
                    (Some(actual), None) if actual.eq_ignore_ascii_case(expected)
                )
            } else {
                let mut buf = [0u8; 4];
                pressed.as_str() == expected.encode_utf8(&mut buf)
            }
        }
        (ShortcutKey::Named(expected), Key::Named(pressed)) => {
            NamedKey::from(*expected) == *pressed
        }
        _ => false,
    }
}

fn binding_matches(
    binding: &ActionBinding,
    key: &Key,
    mods: Modifiers,
    case_sensitive: bool,
) -> bool {
    binding.modifiers == mods && shortcut_key_matches(binding, key, mods, case_sensitive)
}

fn lookup_action(
    bindings: &[ActionBinding],
    key: &Key,
    mods: Modifiers,
    case_sensitive: bool,
) -> Option<TermAction> {
    bindings
        .iter()
        .find(|binding| binding_matches(binding, key, mods, case_sensitive))
        .map(|binding| binding.action.clone())
}

fn shared_action_bindings() -> &'static [ActionBinding] {
    const BINDINGS: &[ActionBinding] = &[binding(
        ShortcutKey::Named(ShortcutNamedKey::F11),
        Modifiers::empty(),
        TermAction::Fullscreen,
    )];
    BINDINGS
}

#[cfg(not(target_os = "macos"))]
fn platform_action_bindings() -> impl AsRef<[ActionBinding]> {
    const BINDINGS: &[ActionBinding] = {
        let c = Modifiers::CONTROL;
        let h = Modifiers::SHIFT;
        let a = Modifiers::ALT;
        &[
            binding(ShortcutKey::Character('c'), c.union(h), TermAction::Copy),
            binding(ShortcutKey::Character('v'), c.union(h), TermAction::Paste),
            binding(ShortcutKey::Character('t'), c.union(h), TermAction::NewTab),
            binding(
                ShortcutKey::Character('w'),
                c.union(h),
                TermAction::CloseTab,
            ),
            binding(
                ShortcutKey::Character('n'),
                c.union(h),
                TermAction::NewWindow,
            ),
            binding(
                ShortcutKey::Character('a'),
                c.union(h),
                TermAction::SelectAll,
            ),
            binding(
                ShortcutKey::Character('e'),
                c.union(h),
                TermAction::SplitRight,
            ),
            binding(
                ShortcutKey::Character('d'),
                c.union(h),
                TermAction::SplitDown,
            ),
            binding(
                ShortcutKey::Character('z'),
                c.union(h),
                TermAction::PaneZoom,
            ),
            binding(
                ShortcutKey::Character(']'),
                c.union(h),
                TermAction::FocusNextPane,
            ),
            binding(
                ShortcutKey::Character('}'),
                c.union(h),
                TermAction::FocusNextPane,
            ),
            binding(
                ShortcutKey::Character('['),
                c.union(h),
                TermAction::FocusPrevPane,
            ),
            binding(
                ShortcutKey::Character('{'),
                c.union(h),
                TermAction::FocusPrevPane,
            ),
            binding(
                ShortcutKey::Character('='),
                c.union(h),
                TermAction::IncreaseFontSize(1),
            ),
            binding(
                ShortcutKey::Character('+'),
                c.union(h),
                TermAction::IncreaseFontSize(1),
            ),
            binding(
                ShortcutKey::Character('-'),
                c.union(h),
                TermAction::DecreaseFontSize(1),
            ),
            binding(
                ShortcutKey::Character('_'),
                c.union(h),
                TermAction::DecreaseFontSize(1),
            ),
            binding(
                ShortcutKey::Character('0'),
                c.union(h),
                TermAction::FontReset,
            ),
            binding(
                ShortcutKey::Character(')'),
                c.union(h),
                TermAction::FontReset,
            ),
            binding(
                ShortcutKey::Character('k'),
                c.union(h),
                TermAction::ClearScrollback,
            ),
            binding(
                ShortcutKey::Character('o'),
                c.union(h),
                TermAction::CopyLastOutput,
            ),
            binding(
                ShortcutKey::Character('u'),
                c.union(h),
                TermAction::UrlHints,
            ),
            binding(
                ShortcutKey::Character('g'),
                c.union(h),
                TermAction::OpenScrollbackEditor,
            ),
            binding(ShortcutKey::Character('f'), c.union(h), TermAction::Search),
            binding(ShortcutKey::Character('p'), c.union(h), TermAction::Palette),
            binding(
                ShortcutKey::Character(','),
                c.union(h),
                TermAction::ReloadConfig,
            ),
            binding(
                ShortcutKey::Character('<'),
                c.union(h),
                TermAction::ReloadConfig,
            ),
            binding(
                ShortcutKey::Character('l'),
                c.union(h),
                TermAction::ClearScreen,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
                c.union(h),
                TermAction::JumpToPrompt(-1),
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
                c.union(h),
                TermAction::JumpToPrompt(1),
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageUp),
                c.union(h),
                TermAction::MoveTab(-1),
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageDown),
                c.union(h),
                TermAction::MoveTab(1),
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::Home),
                c.union(h),
                TermAction::ScrollToTop,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::End),
                c.union(h),
                TermAction::ScrollToBottom,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::Enter),
                c.union(h),
                TermAction::PaneZoom,
            ),
            binding(
                ShortcutKey::Character('1'),
                c.union(a),
                TermAction::GotoSplit(0),
            ),
            binding(
                ShortcutKey::Character('2'),
                c.union(a),
                TermAction::GotoSplit(1),
            ),
            binding(
                ShortcutKey::Character('3'),
                c.union(a),
                TermAction::GotoSplit(2),
            ),
            binding(
                ShortcutKey::Character('4'),
                c.union(a),
                TermAction::GotoSplit(3),
            ),
            binding(
                ShortcutKey::Character('5'),
                c.union(a),
                TermAction::GotoSplit(4),
            ),
            binding(
                ShortcutKey::Character('6'),
                c.union(a),
                TermAction::GotoSplit(5),
            ),
            binding(
                ShortcutKey::Character('7'),
                c.union(a),
                TermAction::GotoSplit(6),
            ),
            binding(
                ShortcutKey::Character('8'),
                c.union(a),
                TermAction::GotoSplit(7),
            ),
            binding(
                ShortcutKey::Character('9'),
                c.union(a),
                TermAction::GotoSplit(8),
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowLeft),
                c.union(h).union(a),
                TermAction::FocusPaneDir {
                    horizontal: true,
                    forward: false,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowRight),
                c.union(h).union(a),
                TermAction::FocusPaneDir {
                    horizontal: true,
                    forward: true,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
                c.union(h).union(a),
                TermAction::FocusPaneDir {
                    horizontal: false,
                    forward: false,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
                c.union(h).union(a),
                TermAction::FocusPaneDir {
                    horizontal: false,
                    forward: true,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageUp),
                c.union(h).union(a),
                TermAction::FocusPrevPane,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageDown),
                c.union(h).union(a),
                TermAction::FocusNextPane,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowLeft),
                a.union(h),
                TermAction::ResizePane {
                    horizontal: true,
                    forward: false,
                    px: 48,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowRight),
                a.union(h),
                TermAction::ResizePane {
                    horizontal: true,
                    forward: true,
                    px: 48,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
                a.union(h),
                TermAction::ResizePane {
                    horizontal: false,
                    forward: false,
                    px: 48,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
                a.union(h),
                TermAction::ResizePane {
                    horizontal: false,
                    forward: true,
                    px: 48,
                },
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageUp),
                h,
                TermAction::ScrollPageUp,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageDown),
                h,
                TermAction::ScrollPageDown,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
                h,
                TermAction::ScrollPageLines(-1),
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
                h,
                TermAction::ScrollPageLines(1),
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::Insert),
                h,
                TermAction::Paste,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::Tab),
                c,
                TermAction::NextTab,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::Tab),
                c.union(h),
                TermAction::PrevTab,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageDown),
                c,
                TermAction::NextTab,
            ),
            binding(
                ShortcutKey::Named(ShortcutNamedKey::PageUp),
                c,
                TermAction::PrevTab,
            ),
        ]
    };
    BINDINGS
}

#[cfg(target_os = "macos")]
fn platform_action_bindings() -> impl AsRef<[ActionBinding]> {
    // Natural-editing actions own strings, so build this table per lookup.
    let s = Modifiers::META;
    let c = Modifiers::CONTROL;
    let a = Modifiers::ALT;
    let h = Modifiers::SHIFT;
    [
        binding(ShortcutKey::Character('t'), s, TermAction::NewTab),
        binding(ShortcutKey::Character('n'), s, TermAction::NewWindow),
        binding(
            ShortcutKey::Character(','),
            s.union(h),
            TermAction::ReloadConfig,
        ),
        binding(ShortcutKey::Character(','), s, TermAction::OpenConfig),
        binding(ShortcutKey::Character('c'), s, TermAction::Copy),
        binding(ShortcutKey::Character('v'), s, TermAction::Paste),
        binding(
            ShortcutKey::Character('='),
            s,
            TermAction::IncreaseFontSize(1),
        ),
        binding(
            ShortcutKey::Character('+'),
            s,
            TermAction::IncreaseFontSize(1),
        ),
        binding(
            ShortcutKey::Character('-'),
            s,
            TermAction::DecreaseFontSize(1),
        ),
        binding(ShortcutKey::Character('0'), s, TermAction::FontReset),
        binding(ShortcutKey::Character('q'), s, TermAction::Quit),
        binding(ShortcutKey::Character('k'), s, TermAction::ClearScreen),
        binding(ShortcutKey::Character('a'), s, TermAction::SelectAll),
        binding(
            ShortcutKey::Character('j'),
            s.union(c).union(h),
            TermAction::WriteScreenFile(FileSink::Copy),
        ),
        binding(
            ShortcutKey::Character('j'),
            s.union(h),
            TermAction::WriteScreenFile(FileSink::Paste),
        ),
        binding(
            ShortcutKey::Character('j'),
            s.union(h).union(a),
            TermAction::WriteScreenFile(FileSink::Open),
        ),
        binding(
            ShortcutKey::Character('j'),
            s,
            TermAction::ScrollToSelection,
        ),
        binding(ShortcutKey::Character('t'), s.union(h), TermAction::Undo),
        binding(ShortcutKey::Character('z'), s, TermAction::Undo),
        binding(ShortcutKey::Character('z'), s.union(h), TermAction::Redo),
        binding(
            ShortcutKey::Character('w'),
            s.union(h).union(a),
            TermAction::CloseAllWindows,
        ),
        binding(
            ShortcutKey::Character('w'),
            s.union(h),
            TermAction::CloseWindow,
        ),
        binding(
            ShortcutKey::Character('w'),
            s.union(a),
            TermAction::CloseTab,
        ),
        binding(ShortcutKey::Character('w'), s, TermAction::CloseSurface),
        binding(ShortcutKey::Character('{'), s.union(h), TermAction::PrevTab),
        binding(ShortcutKey::Character('}'), s.union(h), TermAction::NextTab),
        binding(ShortcutKey::Character('d'), s, TermAction::SplitRight),
        binding(
            ShortcutKey::Character('d'),
            s.union(h),
            TermAction::SplitDown,
        ),
        binding(ShortcutKey::Character('['), s, TermAction::FocusPrevPane),
        binding(ShortcutKey::Character(']'), s, TermAction::FocusNextPane),
        binding(
            ShortcutKey::Character('='),
            s.union(c),
            TermAction::EqualizeSplits,
        ),
        binding(ShortcutKey::Character('f'), s, TermAction::StartSearch),
        binding(ShortcutKey::Character('e'), s, TermAction::SearchSelection),
        binding(
            ShortcutKey::Character('f'),
            s.union(h),
            TermAction::EndSearch,
        ),
        binding(
            ShortcutKey::Character('g'),
            s,
            TermAction::NavigateSearch(1),
        ),
        binding(
            ShortcutKey::Character('g'),
            s.union(h),
            TermAction::NavigateSearch(-1),
        ),
        binding(
            ShortcutKey::Character('i'),
            s.union(a),
            TermAction::Inspector,
        ),
        binding(
            ShortcutKey::Character('f'),
            s.union(c),
            TermAction::Fullscreen,
        ),
        binding(
            ShortcutKey::Character('v'),
            s.union(h),
            TermAction::PasteFromSelection,
        ),
        binding(ShortcutKey::Character('p'), s.union(h), TermAction::Palette),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::Escape),
            Modifiers::empty(),
            TermAction::EndSearch,
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::Tab),
            c,
            TermAction::NextTab,
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::Tab),
            c.union(h),
            TermAction::PrevTab,
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowLeft),
            h,
            TermAction::AdjustSelection(AdjustSel::Left),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowRight),
            h,
            TermAction::AdjustSelection(AdjustSel::Right),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
            h,
            TermAction::AdjustSelection(AdjustSel::Up),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
            h,
            TermAction::AdjustSelection(AdjustSel::Down),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::PageUp),
            h,
            TermAction::AdjustSelection(AdjustSel::PageUp),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::PageDown),
            h,
            TermAction::AdjustSelection(AdjustSel::PageDown),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::Home),
            h,
            TermAction::AdjustSelection(AdjustSel::Home),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::End),
            h,
            TermAction::AdjustSelection(AdjustSel::End),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::Home),
            s,
            TermAction::ScrollToTop,
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::End),
            s,
            TermAction::ScrollToBottom,
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::PageUp),
            s,
            TermAction::ScrollPageUp,
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::PageDown),
            s,
            TermAction::ScrollPageDown,
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
            s,
            TermAction::JumpToPrompt(-1),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
            s,
            TermAction::JumpToPrompt(1),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
            s.union(h),
            TermAction::JumpToPrompt(-1),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
            s.union(h),
            TermAction::JumpToPrompt(1),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowLeft),
            s.union(a),
            TermAction::FocusPaneDir {
                horizontal: true,
                forward: false,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowRight),
            s.union(a),
            TermAction::FocusPaneDir {
                horizontal: true,
                forward: true,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
            s.union(a),
            TermAction::FocusPaneDir {
                horizontal: false,
                forward: false,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
            s.union(a),
            TermAction::FocusPaneDir {
                horizontal: false,
                forward: true,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowLeft),
            s.union(c),
            TermAction::ResizePane {
                horizontal: true,
                forward: false,
                px: 48,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowRight),
            s.union(c),
            TermAction::ResizePane {
                horizontal: true,
                forward: true,
                px: 48,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowUp),
            s.union(c),
            TermAction::ResizePane {
                horizontal: false,
                forward: false,
                px: 48,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowDown),
            s.union(c),
            TermAction::ResizePane {
                horizontal: false,
                forward: true,
                px: 48,
            },
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowRight),
            s,
            TermAction::TypeText("\x05".into()),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowLeft),
            s,
            TermAction::TypeText("\x01".into()),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::Backspace),
            s,
            TermAction::TypeText("\x15".into()),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowLeft),
            a,
            TermAction::EscSeq("b".into()),
        ),
        binding(
            ShortcutKey::Named(ShortcutNamedKey::ArrowRight),
            a,
            TermAction::EscSeq("f".into()),
        ),
        binding(ShortcutKey::Character('1'), s, TermAction::SelectTab(1)),
        binding(ShortcutKey::Character('2'), s, TermAction::SelectTab(2)),
        binding(ShortcutKey::Character('3'), s, TermAction::SelectTab(3)),
        binding(ShortcutKey::Character('4'), s, TermAction::SelectTab(4)),
        binding(ShortcutKey::Character('5'), s, TermAction::SelectTab(5)),
        binding(ShortcutKey::Character('6'), s, TermAction::SelectTab(6)),
        binding(ShortcutKey::Character('7'), s, TermAction::SelectTab(7)),
        binding(ShortcutKey::Character('8'), s, TermAction::SelectTab(8)),
        binding(ShortcutKey::Character('9'), s, TermAction::LastTab),
    ]
}

pub fn default_action_shortcut(action: &TermAction) -> Option<Shortcut> {
    let bindings = platform_action_bindings();
    bindings
        .as_ref()
        .iter()
        .chain(shared_action_bindings())
        .find(|binding| binding.action == *action)
        .map(ActionBinding::shortcut)
}

/// The terminal-action chord test: Ctrl+Shift (Linux/Windows convention).
/// Returns the action name so the caller can run it instead of writing to
/// the PTY.
pub fn action_chord(key: &Key, mods: Modifiers) -> Option<TermAction> {
    if let Some(action) = lookup_action(
        shared_action_bindings(),
        key,
        mods,
        cfg!(target_os = "macos"),
    ) {
        return Some(action);
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(action) = macos_action_chord(key, mods) {
            return Some(action);
        }
        // An unbound Cmd+key is consumed silently — a terminal never
        // sends super-modified chords to the pty (bound or not, they
        // must never reach `key_to_bytes`).
        if mods.contains(Modifiers::META) {
            return Some(TermAction::Ignore);
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Shift-only PageUp/PageDown scroll one page — the xterm/alacritty
        // convention (Ctrl+Shift+PageUp/Down stays bound to tab cycling).
        if mods.contains(Modifiers::SHIFT)
            && !mods.contains(Modifiers::CONTROL)
            && !mods.contains(Modifiers::ALT)
            && !mods.contains(Modifiers::META)
        {
            return lookup_action(
                platform_action_bindings().as_ref(),
                key,
                Modifiers::SHIFT,
                false,
            );
        }
        // Ctrl+Shift+Alt+Arrow: directional pane focus — Ghostty's own
        // Linux goto_split default (`ctrl+shift+alt+left/right/up/down`).
        // PageUp/PageDown in the same chord are Ghostty's goto_split
        // previous/next.
        if mods.contains(Modifiers::CONTROL)
            && mods.contains(Modifiers::ALT)
            && mods.contains(Modifiers::SHIFT)
            && !mods.contains(Modifiers::META)
        {
            return lookup_action(
                platform_action_bindings().as_ref(),
                key,
                Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT,
                false,
            );
        }
        // Ctrl+Alt+1..9: jump straight to the nth split. (Plain
        // Ctrl+Alt+Arrow was the directional-focus chord until r23 — KDE and
        // GNOME both grab it globally for workspace switching, so the app
        // never sees it; directional focus now sits on Ghostty's own Linux
        // default, Ctrl+Shift+Alt+Arrow.)
        if mods.contains(Modifiers::CONTROL)
            && mods.contains(Modifiers::ALT)
            && !mods.contains(Modifiers::SHIFT)
            && !mods.contains(Modifiers::META)
        {
            return lookup_action(
                platform_action_bindings().as_ref(),
                key,
                Modifiers::CONTROL | Modifiers::ALT,
                false,
            );
        }
        // Alt+Shift+Arrow: move the divider beside the focused pane — the
        // keyboard half of split resizing (pointer half is the divider drag
        // handle). Ctrl+Alt+Shift+Arrow was the chord until r23 but GNOME
        // grabs it globally (move window to workspace); no common desktop
        // binds Alt+Shift+Arrow.
        if mods.contains(Modifiers::ALT)
            && mods.contains(Modifiers::SHIFT)
            && !mods.contains(Modifiers::CONTROL)
            && !mods.contains(Modifiers::META)
        {
            return lookup_action(
                platform_action_bindings().as_ref(),
                key,
                Modifiers::ALT | Modifiers::SHIFT,
                false,
            );
        }
        if !(mods.contains(Modifiers::CONTROL) && mods.contains(Modifiers::SHIFT)) {
            return None;
        }
        lookup_action(
            platform_action_bindings().as_ref(),
            key,
            Modifiers::CONTROL | Modifiers::SHIFT,
            false,
        )
    }
}

/// macOS terminal-action chords — the reference terminal's Darwin default
/// keybind table (ghostty `src/config/Config.zig` `Keybinds.init`, the
/// `isDarwin()` block at :7074 plus the shared binds whose modifier is
/// `ctrlOrSuper` → super: :6603 `,`, :6647 c/v, :6674 =/+/-/0, :6690 j,
/// :6983 digits, :6710 expand-selection, :6751 ctrl+tab cycling, and the
/// natural-editing text/esc binds at :7330). Cmd+key never produces pty
/// bytes: a matched chord runs its action and an unmatched super chord is
/// consumed upstream via [`TermAction::Ignore`].
#[cfg(target_os = "macos")]
fn macos_action_chord(key: &Key, mods: Modifiers) -> Option<TermAction> {
    lookup_action(platform_action_bindings().as_ref(), key, mods, true)
}

/// Ctrl (no shift) digits select tabs 1-8; Alt+digits select tabs 1-9;
/// Ctrl+Tab / Ctrl+Shift+Tab cycle.
pub fn tab_chord(key: &Key, code: Code, mods: Modifiers) -> Option<TermAction> {
    // macOS covers tab cycling in its own table (`macos_action_chord`);
    // binding ctrl/alt+digit here would shadow the shell's word-jump
    // input, which the Darwin defaults deliberately leave unbound.
    #[cfg(target_os = "macos")]
    {
        let _ = (key, code, mods);
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        if mods.contains(Modifiers::CONTROL) && !mods.contains(Modifiers::SHIFT)
            || mods.contains(Modifiers::ALT) && !mods.contains(Modifiers::CONTROL)
        {
            let digit = match code {
                Code::Digit1 => Some(1),
                Code::Digit2 => Some(2),
                Code::Digit3 => Some(3),
                Code::Digit4 => Some(4),
                Code::Digit5 => Some(5),
                Code::Digit6 => Some(6),
                Code::Digit7 => Some(7),
                Code::Digit8 => Some(8),
                Code::Digit9 if mods.contains(Modifiers::ALT) => Some(9),
                _ => None,
            };
            if let Some(n) = digit {
                return Some(TermAction::SelectTab(n));
            }
        }
        let cycling_mods = if mods.contains(Modifiers::CONTROL | Modifiers::SHIFT) {
            Modifiers::CONTROL | Modifiers::SHIFT
        } else if mods.contains(Modifiers::CONTROL) {
            Modifiers::CONTROL
        } else {
            mods
        };
        if let Some(action) = lookup_action(
            platform_action_bindings().as_ref(),
            key,
            cycling_mods,
            false,
        ) && matches!(action, TermAction::NextTab | TermAction::PrevTab)
        {
            return Some(action);
        }
        None
    }
}

/// Actions the app performs rather than forwarding as bytes.
#[derive(Debug, Clone, PartialEq)]
pub enum TermAction {
    Copy,
    Paste,
    NewTab,
    /// Ghostty `close_tab` — close the whole tab (every split in it).
    CloseTab,
    /// Ghostty `close_surface` — close only the focused pane; a sole
    /// pane takes its tab with it.
    CloseSurface,
    /// Open a whole new OS window (its own tabs and sessions).
    NewWindow,
    /// Flip the drop-down quick terminal open/closed (Ghostty
    /// `toggle_quick_terminal`; works as a window-local keybind and as
    /// the `global:` hotkey target).
    ToggleQuickTerminal,
    /// Jump back to the previously-selected tab (kitty `goto_tab -1`,
    /// tmux `last-window`).
    LastTab,
    /// Close every tab in this window (Ghostty `close_window`), with
    /// `confirm-close` prompts where configured.
    CloseWindow,
    /// Close every tab in this window (Ghostty `close_all_tabs`) —
    /// same effect as `close_window`, kept as the reference's name.
    CloseAllTabs,
    /// Close every tab except the selected one (Ghostty
    /// `close_other_tabs`), `confirm-close` prompts where configured.
    CloseOtherTabs,
    /// Ghostty `close_all_windows` — deprecated upstream ("no effect";
    /// the supported path is `all:close_window`). Bound by name and
    /// implemented as the same every-window sweep `all:close_window`
    /// performs.
    CloseAllWindows,
    /// Show/hide the tab strip on demand, overriding `tab-bar-min-tabs`
    /// until the next config reload (kitty `toggle_tab_bar`).
    ToggleTabBar,
    NextTab,
    PrevTab,
    SelectTab(usize),
    /// Ghostty `reset_font_size` — restore the configured `font-size`.
    FontReset,
    /// Ghostty `increase_font_size:pt` / `decrease_font_size:pt` —
    /// parameterized zoom steps (whole points).
    IncreaseFontSize(i32),
    DecreaseFontSize(i32),
    /// Ghostty `set_font_size:pt` — absolute font size (fractional).
    SetFontSize(f32),
    ClearScrollback,
    /// Ghostty `clear_screen` — erase the display AND the scrollback,
    /// cursor home (no mode reset).
    ClearScreen,
    /// Ghostty `reset` — RIS: reset modes + erase everything.
    Reset,
    Search,
    /// Ghostty `jump_to_prompt:N` — scroll the viewport N prompt marks
    /// (negative = previous).
    JumpToPrompt(i32),
    /// Select the whole viewport.
    SelectAll,
    /// Keyboard selection mode (Ghostty `start_selection`): anchor a
    /// selection at the cursor, arrows/Home/End/PageUp/PageDown move its
    /// end, Enter copies, Escape cancels; any other key exits.
    StartSelection,
    /// Scroll the viewport to the top of scrollback / the bottom.
    ScrollToTop,
    ScrollToBottom,
    /// Scroll one page up/down through scrollback (Shift+PageUp/Down).
    ScrollPageUp,
    ScrollPageDown,
    /// Ghostty `scroll_page_lines:N` — scroll N lines through
    /// scrollback (negative = up; Shift+Up/Down defaults use ±1).
    ScrollPageLines(i32),
    /// Ghostty `move_tab:N` — move the current tab N slots
    /// (negative = left; Ctrl+Shift+PageUp/Down defaults use ±1).
    MoveTab(i32),
    /// Focus the neighboring pane in a direction (Ctrl+Alt+Arrow).
    FocusPaneDir {
        /// Left/right (Row splits) when true, up/down (Column) when false.
        horizontal: bool,
        /// Right/down when true, left/up when false.
        forward: bool,
    },
    /// Move the divider beside the focused pane in a direction
    /// (Ctrl+Alt+Shift+Arrow / `keybind = resize_split:dir[,px]`) —
    /// keyboard split resize; `px` is the step in points.
    ResizePane {
        /// Left/right (Row splits) when true, up/down (Column) when false.
        horizontal: bool,
        /// Right/down when true, left/up when false.
        forward: bool,
        /// Main-axis points to move the divider by.
        px: i32,
    },
    /// URL hint mode: number the visible links, type digits + Enter to
    /// open one without the mouse.
    UrlHints,
    /// Paste-protection confirm: write the stashed clipboard text.
    /// Cancel is Escape on the surface, not an action — the snackbar
    /// has a single action slot.
    PasteConfirm,
    PasteCancel,
    /// Drag-and-drop: paste the dropped item's path (shell-quoted).
    DropText(String),
    /// Typed file drops keep path boundaries even when filenames contain spaces.
    DropFiles(Vec<String>),
    /// Copy the output of the last finished (or running) command — the
    /// rows between its OSC 133 `C` and `D` marks.
    CopyLastOutput,
    /// Context-menu \"Open Link\" — the URL the secondary press landed on
    /// travels with the action so the opener need not re-resolve the
    /// pointer cell.
    OpenUrl(String),
    /// Dump the scrollback + screen to a temp file and open it in
    /// `$VISUAL`/`$EDITOR` inside a new tab (kitty/WezTerm style).
    OpenScrollbackEditor,
    /// `write_screen_file` / `write_scrollback_file` /
    /// `write_selection_file` / `write_last_output_file` (Ghostty
    /// actions, `:action` parameter): dump the visible viewport / full
    /// scrollback+screen / current selection / last command output to a
    /// temp file, then `open` it in `$VISUAL`/`$EDITOR` in a new tab,
    /// `copy` the path to the clipboard, or `paste` the path to the pty.
    WriteScreenFile(FileSink),
    WriteScrollbackFile(FileSink),
    WriteSelectionFile(FileSink),
    WriteLastOutputFile(FileSink),
    /// Ghostty `open_config` — open the live config file in
    /// `$VISUAL`/`$EDITOR` in a new tab.
    OpenConfig,
    /// Ghostty `scroll_to_selection` — scroll the viewport so the
    /// selection's start is the top row.
    ScrollToSelection,
    /// Ghostty `clear_selection` — drop the current selection.
    ClearSelection,
    /// Ghostty `navigate_search:next|previous` — step the search match
    /// cursor forward / back.
    NavigateSearch(i32),
    /// Shut down all sessions and exit.
    Quit,
    /// Split the focused pane (new pane takes half its slot); Left/Up
    /// insert the new pane ahead of the target like Ghostty's
    /// `new_split:left`/`up`.
    SplitRight,
    /// Ghostty `new_split:auto` — pick Row/Column by the pane's
    /// aspect ratio (wider than tall → right, else down).
    SplitAuto,
    SplitDown,
    SplitLeft,
    SplitUp,
    /// Toggle: the focused pane fills the whole tab (tmux zoom).
    PaneZoom,
    /// Focus the nth pane in the tab (Ghostty `goto_split`,
    /// Ctrl+Alt+1..9 — Ctrl+Alt+Arrows already do directional focus).
    GotoSplit(usize),
    /// Re-read the config file and live-apply it (Ctrl+Shift+,).
    ReloadConfig,
    /// `clipboard-read = ask`: the program's OSC 52 read was approved
    /// by the Allow action or Enter.
    ClipboardReadConfirm,
    /// The OSC 52 read was refused — replies with an empty payload and
    /// drops the request (Ghostty's Deny button / Escape).
    ClipboardReadDeny,
    /// Cycle pane focus within the tab.
    FocusNextPane,
    FocusPrevPane,
    /// Toggle borderless fullscreen.
    Fullscreen,
    /// Ghostty `toggle_maximize` — maximize/restore the window.
    ToggleMaximize,
    /// Ghostty `toggle_window_float_on_top` — always-on-top
    /// stacking level.
    ToggleWindowFloatOnTop,
    /// Show or hide decorations on the current window.
    ToggleWindowDecorations,
    /// Toggle this window between opaque and its configured background opacity.
    ToggleBackgroundOpacity,
    /// Reset every split in the tab to equal shares
    /// (Ghostty `equalize_splits`, tmux `select-layout -E`).
    EqualizeSplits,
    /// Open the command palette.
    Palette,
    /// Open the settings page.
    Settings,
    /// Ghostty `keybind = chord=text:"…"` — write literal bytes to the
    /// focused pane as if typed.
    TypeText(String),
    /// Ghostty `keybind = chord=esc:"…"` — write `\e` + payload.
    EscSeq(String),
    /// Ghostty `keybind = chord=csi:"…"` — write `\e[` + payload.
    CsiSeq(String),
    /// Ghostty `paste_from_selection` — paste the PRIMARY selection
    /// (the clipboard `paste` covers `paste_from_clipboard`).
    PasteFromSelection,
    /// Ghostty `scroll_to_fraction` — jump the viewport to a fraction
    /// of the scrollback (0.0 = bottom / latest, 1.0 = top / oldest).
    ScrollToFraction(f64),
    /// Ghostty `scroll_to_row` — jump the viewport N rows back into
    /// scrollback (0 = bottom / latest screen row).
    ScrollToRow(usize),
    /// Ghostty `prompt_surface_title` — interactive rename of the
    /// focused session's title (until the next OSC 0/1/2 override).
    PromptTitle,
    /// Ghostty `prompt_tab_title` — interactive rename of the owning
    /// tab; a tab title persists across pane-focus changes.
    PromptTabTitle,
    /// Ghostty `set_surface_title:text` — set the session title
    /// directly (empty resets to the running program's title).
    SetSurfaceTitle(String),
    /// Ghostty `set_tab_title:text` — set a title on the owning tab
    /// that survives pane-focus changes; empty removes it.
    SetTabTitle(String),
    /// Ghostty `inspector` / `inspector:toggle` — overlay chip reporting
    /// the attributes of the cell under the terminal cursor.
    Inspector,
    /// `inspector:show` / `inspector:hide`.
    InspectorSet(bool),
    /// Ghostty `ignore` — consume the chord and do nothing (bytes do
    /// NOT reach the pty; `unbind` lets them through).
    Ignore,
    /// Ghostty `copy_url_to_clipboard` — copy the URL under the mouse
    /// cursor (OSC 8 hyperlink or detected) to the clipboard.
    CopyUrlToClipboard,
    /// Ghostty `copy_title_to_clipboard` — copy the focused session's
    /// title to the clipboard.
    CopyTitleToClipboard,
    /// Ghostty `toggle_mouse_visibility` — hide/show the pointer
    /// cursor; unlike `mouse-hide-while-typing` the hidden state
    /// survives pointer motion until toggled back.
    ToggleMouseVisibility,
    /// Ghostty `adjust_selection:dir` — move the active end of the
    /// keyboard selection; with no selection active it starts one at
    /// the cursor cell; `escape` clears the selection.
    AdjustSelection(AdjustSel),
    /// Ghostty `start_search` — open the search bar.
    StartSearch,
    /// Ghostty `end_search` — close the search bar and drop the query.
    EndSearch,
    /// Ghostty `search_selection` — open search seeded with the
    /// current selection text.
    SearchSelection,
    /// Ghostty `search:text` — set the search query (empty cancels).
    SearchFor(String),
    /// Ghostty `scroll_page_fractional:f` — scroll a fraction of the
    /// page (negative = up).
    ScrollPageFractional(f64),
    /// Ghostty `keybind = chord=sequence:a,b` — run every action in
    /// order on one chord press.
    Sequence(Vec<TermAction>),
    /// Ghostty `undo` — reopen the most recently closed tab with its
    /// scrollback restored (cell-faithful: the grid is serialized with
    /// its SGR attributes and replayed into the new surface before the
    /// shell's first prompt).
    Undo,
    /// Ghostty `redo` — re-close the surface `undo` just restored,
    /// pushing it back onto the undo stack so undo can restore again.
    /// Only fires while the restored tab still exists.
    Redo,
    /// Ghostty `toggle_mark` — mark/unmark the line the cursor sits on;
    /// `jump_to_mark` scrolls back to it. Invisible like the reference.
    ToggleMark,
    /// Ghostty `jump_to_mark:previous|next` — scroll the viewport to
    /// the nearest toggled mark (-1 / +1).
    JumpToMark(i32),
    /// Ghostty `cursor_key:<key>` — emit the escape sequence a physical
    /// cursor keypress would produce, honoring the terminal's DECCKM
    /// application-cursor mode.
    CursorKey(CursorKeyDir),
    /// Ghostty `hide_all_windows` — minimize every window of this
    /// instance (main, spawned, torn-off).
    HideAllWindows,
    /// Ghostty `move_tab_to_new_window` — detach the focused tab (with
    /// its live sessions) into a new OS window.
    MoveTabToNewWindow,
    /// Ghostty `prompt_window_title` — interactive rename of the window
    /// title (until the next title change).
    PromptWindowTitle,
    /// Ghostty `set_window_title:text` — set the window title directly.
    SetWindowTitle(String),
    /// Ghostty `toggle_mouse_reporting` — stop forwarding pointer events
    /// to the program; the app recaptures them (selection, scroll,
    /// context menu) until toggled again. Per-surface.
    ToggleMouseReporting,
    /// Ghostty `toggle_readonly` — the surface stops accepting input
    /// (key bytes, committed text, pastes, `text:`/`csi:`/`esc:`
    /// payloads) until toggled again; protocol replies and keybinds
    /// still work. Per-surface.
    ToggleReadonly,
    /// Ghostty `cancel` — dismiss the open transient (hints, keyboard
    /// selection, prompts, paste-confirm, search, palette).
    Cancel,
    /// Ghostty `open_url` — open the link under the pointer.
    OpenUrlUnderCursor,
    /// Ghostty `activate_key_table:name` — push a modal keybind layer;
    /// stays until `deactivate_key_table` (or all-clear).
    ActivateKeyTable(String),
    /// Ghostty `activate_key_table_once:name` — like
    /// `activate_key_table` but auto-pops when any binding fires.
    ActivateKeyTableOnce(String),
    /// Ghostty `deactivate_key_table` — pop the innermost key table.
    DeactivateKeyTable,
    /// Ghostty `deactivate_all_key_tables` — clear the whole stack.
    DeactivateAllKeyTables,
    /// Ghostty `end_key_sequence` — inside a `>` sequence, flush only
    /// the already-typed prefix keys to the program and exit the
    /// sequence (the completing key itself is consumed by the bind).
    EndKeySequence,
    /// Ghostty `crash` / `crash:<cause>` — crash the process on purpose
    /// (the reference uses it to exercise crash reporting).
    Crash,
}

/// Ghostty `cursor_key:<key>` key set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorKeyDir {
    /// Arrow keys — `\e[A`…`\e[D`, or SS3 `\eOA`…`\eOD` under DECCKM.
    Up,
    Down,
    Right,
    Left,
    /// `\e[H` / `\eOH` under DECCKM.
    Home,
    /// `\e[F` / `\eOF` under DECCKM.
    End,
    /// `\e[5~` (same sequence in both modes).
    PageUp,
    /// `\e[6~` (same sequence in both modes).
    PageDown,
}

/// Ghostty `adjust_selection:dir` direction set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdjustSel {
    /// One cell left / right.
    Left,
    Right,
    /// One row up / down.
    Up,
    Down,
    /// Line start / end.
    Home,
    End,
    /// One viewport up / down.
    PageUp,
    PageDown,
    /// Clear the selection and leave keyboard selection.
    Escape,
}

/// Ghostty's `:action` suffix for `write_*_file` — what to do with the
/// written temp file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSink {
    /// Open it in `$VISUAL`/`$EDITOR` inside a new tab (default).
    Open,
    /// Copy the file path to the clipboard.
    Copy,
    /// Paste the file path into the terminal.
    Paste,
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn cmd_shift_p_is_palette() {
        assert_eq!(
            action_chord(
                &Key::Character("p".into()),
                Modifiers::META | Modifiers::SHIFT
            ),
            Some(TermAction::Palette)
        );
        assert_eq!(
            default_action_shortcut(&TermAction::NewTab)
                .expect("New Tab has a macOS default")
                .to_string(),
            "⌘T"
        );
        assert_eq!(
            default_action_shortcut(&TermAction::Palette)
                .expect("Palette has a macOS default")
                .to_string(),
            "⇧⌘P"
        );
        assert_eq!(
            action_chord(&Key::Named(NamedKey::F11), Modifiers::empty()),
            Some(TermAction::Fullscreen)
        );
    }

    #[test]
    fn macos_chords_fold_ascii_letters_and_keep_punctuation_exact() {
        let cmd_shift = Modifiers::META | Modifiers::SHIFT;
        for (upper, expected) in [
            ("D", TermAction::SplitDown),
            ("W", TermAction::CloseWindow),
            ("T", TermAction::Undo),
            ("F", TermAction::EndSearch),
            ("G", TermAction::NavigateSearch(-1)),
            ("P", TermAction::Palette),
            ("Z", TermAction::Redo),
        ] {
            assert_eq!(
                action_chord(&Key::Character(upper.into()), cmd_shift),
                Some(expected),
                "Cmd+Shift+{upper} should match"
            );
        }
        assert_eq!(
            macos_action_chord(&Key::Character("T".into()), Modifiers::META),
            Some(TermAction::NewTab)
        );
        assert_eq!(
            macos_action_chord(
                &Key::Character("t".into()),
                Modifiers::META | Modifiers::SHIFT
            ),
            Some(TermAction::Undo)
        );
        assert_eq!(
            macos_action_chord(
                &Key::Character("t".into()),
                Modifiers::META | Modifiers::CAPS_LOCK
            ),
            None
        );
        // Punctuation stays exact so shifted `{`/`}` stay distinct from `[`/`]`.
        assert_eq!(
            action_chord(&Key::Character("{".into()), cmd_shift),
            Some(TermAction::PrevTab)
        );
        assert_eq!(
            action_chord(&Key::Character("[".into()), cmd_shift),
            Some(TermAction::Ignore)
        );
        assert_eq!(
            action_chord(&Key::Character("[".into()), Modifiers::META),
            Some(TermAction::FocusPrevPane)
        );
        assert_eq!(
            action_chord(&Key::Character("}".into()), cmd_shift),
            Some(TermAction::NextTab)
        );
        assert_eq!(
            action_chord(&Key::Character("]".into()), cmd_shift),
            Some(TermAction::Ignore)
        );
        assert_eq!(
            action_chord(&Key::Character("]".into()), Modifiers::META),
            Some(TermAction::FocusNextPane)
        );
        assert_eq!(
            action_chord(&Key::Named(NamedKey::ArrowLeft), Modifiers::META),
            Some(TermAction::TypeText("\x01".into()))
        );
        assert_eq!(
            action_chord(&Key::Named(NamedKey::ArrowLeft), Modifiers::ALT),
            Some(TermAction::EscSeq("b".into()))
        );
    }

    #[test]
    fn dispatch_table_chord_bindings_round_trip() {
        let bindings = platform_action_bindings();
        for binding in bindings.as_ref().iter().chain(shared_action_bindings()) {
            let shortcut = binding.shortcut();
            let key = shortcut.key().to_key();
            let mods_raw = shortcut.modifiers();
            let mut mods = Modifiers::empty();
            if mods_raw.control() {
                mods |= Modifiers::CONTROL;
            }
            if mods_raw.option() {
                mods |= Modifiers::ALT;
            }
            if mods_raw.shift() {
                mods |= Modifiers::SHIFT;
            }
            if mods_raw.command() {
                mods |= Modifiers::META;
            }
            let action =
                action_chord(&key, mods).or_else(|| tab_chord(&key, Code::Unidentified, mods));
            assert_eq!(action, Some(binding.action.clone()));
        }
    }

    #[test]
    fn ctrl_shift_p_falls_through() {
        assert_eq!(
            action_chord(
                &Key::Character("p".into()),
                Modifiers::CONTROL | Modifiers::SHIFT
            ),
            None
        );
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn dispatch_table_chord_bindings_round_trip() {
        let bindings = platform_action_bindings();
        for binding in bindings.as_ref().iter().chain(shared_action_bindings()) {
            let shortcut = binding.shortcut();
            let key = shortcut.key().to_key();
            let mut mods = Modifiers::empty();
            if shortcut.modifiers().control() {
                mods |= Modifiers::CONTROL;
            }
            if shortcut.modifiers().option() {
                mods |= Modifiers::ALT;
            }
            if shortcut.modifiers().shift() {
                mods |= Modifiers::SHIFT;
            }
            let action =
                action_chord(&key, mods).or_else(|| tab_chord(&key, Code::Unidentified, mods));
            assert_eq!(action, Some(binding.action.clone()));
        }
    }

    #[test]
    fn canonical_chord_aliases_and_physical_digits_remain_stable() {
        assert_eq!(
            action_chord(
                &Key::Character("t".into()),
                Modifiers::CONTROL | Modifiers::SHIFT
            ),
            Some(TermAction::NewTab)
        );
        assert_eq!(
            action_chord(
                &Key::Character("t".into()),
                Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::META
            ),
            Some(TermAction::NewTab)
        );
        assert_eq!(
            action_chord(
                &Key::Character("p".into()),
                Modifiers::CONTROL | Modifiers::SHIFT
            ),
            Some(TermAction::Palette)
        );
        assert_eq!(
            default_action_shortcut(&TermAction::NewTab)
                .expect("New Tab has a Linux default")
                .to_string(),
            "Ctrl+Shift+T"
        );
        assert_eq!(
            default_action_shortcut(&TermAction::Palette)
                .expect("Palette has a Linux default")
                .to_string(),
            "Ctrl+Shift+P"
        );
        assert_eq!(
            default_action_shortcut(&TermAction::Paste)
                .expect("Paste has a Linux default")
                .to_string(),
            "Ctrl+Shift+V"
        );
        assert_eq!(
            default_action_shortcut(&TermAction::PaneZoom)
                .expect("Pane zoom has a Linux default")
                .to_string(),
            "Ctrl+Shift+Z"
        );
        assert_eq!(
            default_action_shortcut(&TermAction::NextTab)
                .expect("Next Tab has a Linux default")
                .to_string(),
            "Ctrl+Tab"
        );
        assert_eq!(
            default_action_shortcut(&TermAction::PrevTab)
                .expect("Previous Tab has a Linux default")
                .to_string(),
            "Ctrl+Shift+Tab"
        );
        assert_eq!(
            action_chord(&Key::Named(NamedKey::F11), Modifiers::empty()),
            Some(TermAction::Fullscreen)
        );
        assert_eq!(
            action_chord(
                &Key::Character("=".into()),
                Modifiers::CONTROL | Modifiers::SHIFT
            ),
            Some(TermAction::IncreaseFontSize(1))
        );
        assert_eq!(
            action_chord(
                &Key::Character("K".into()),
                Modifiers::CONTROL | Modifiers::SHIFT
            ),
            Some(TermAction::ClearScrollback)
        );
        assert_eq!(
            action_chord(
                &Key::Character("K".into()),
                Modifiers::CONTROL | Modifiers::SHIFT
            ),
            None
        );
        assert_eq!(
            tab_chord(
                &Key::Character("1".into()),
                Code::Digit1,
                Modifiers::CONTROL
            ),
            Some(TermAction::SelectTab(1))
        );
        assert_eq!(
            tab_chord(&Key::Character("9".into()), Code::Digit9, Modifiers::ALT),
            Some(TermAction::SelectTab(9))
        );
    }
}

#[cfg(test)]
mod encoding_tests {
    use super::*;

    #[test]
    fn option_as_alt_gates_printable_alt_bytes_only() {
        let mode = TermMode::empty();
        assert_eq!(
            key_to_bytes(
                &Key::Character("b".into()),
                Code::KeyB,
                Modifiers::ALT,
                mode,
                true,
            ),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            key_to_bytes(
                &Key::Character("b".into()),
                Code::KeyB,
                Modifiers::ALT,
                mode,
                false,
            ),
            None
        );
        assert_eq!(
            key_to_bytes(
                &Key::Character("B".into()),
                Code::KeyB,
                Modifiers::ALT | Modifiers::SHIFT,
                mode,
                true,
            ),
            Some(b"\x1bB".to_vec())
        );
        assert_eq!(
            key_to_bytes(
                &Key::Character("B".into()),
                Code::KeyB,
                Modifiers::ALT | Modifiers::SHIFT,
                mode,
                false,
            ),
            None
        );
        // Named keys (such as Option+Backspace) keep ESC prefixing even when
        // Option composes printable characters.
        assert_eq!(
            key_to_bytes(
                &Key::Named(NamedKey::Backspace),
                Code::Backspace,
                Modifiers::ALT,
                mode,
                false,
            ),
            Some(b"\x1b\x7f".to_vec())
        );
        assert_eq!(
            key_to_bytes(
                &Key::Named(NamedKey::Backspace),
                Code::Backspace,
                Modifiers::ALT,
                mode,
                true,
            ),
            Some(b"\x1b\x7f".to_vec())
        );
    }
}
