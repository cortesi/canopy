//! This module contains the core primitives to represent keyboard input.
use std::{fmt, ops::Add};

use crate::error::ParseError;

/// Modifier key state.
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub struct Mods {
    /// Shift is active.
    pub shift: bool,
    /// Control is active.
    pub ctrl: bool,
    /// Alt is active.
    pub alt: bool,
}

impl Add<KeyCode> for Mods {
    type Output = Key;

    fn add(self, key: KeyCode) -> Self::Output {
        Key { mods: self, key }
    }
}

impl Add<char> for Mods {
    type Output = Key;

    fn add(self, other: char) -> Self::Output {
        Key {
            mods: self,
            key: other.into(),
        }
    }
}

impl Add<Self> for Mods {
    type Output = Self;

    fn add(self, other: Self) -> Self::Output {
        Self {
            shift: self.shift || other.shift,
            ctrl: self.ctrl || other.ctrl,
            alt: self.alt || other.alt,
        }
    }
}

/// No modifiers pressed.
#[expect(
    non_upper_case_globals,
    reason = "modifier constants read as values, as in `mods::Ctrl`"
)]
pub const Empty: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
};

/// Shift-only modifier state.
#[expect(
    non_upper_case_globals,
    reason = "modifier constants read as values, as in `mods::Ctrl`"
)]
pub const Shift: Mods = Mods {
    shift: true,
    ctrl: false,
    alt: false,
};

/// Control-only modifier state.
#[expect(
    non_upper_case_globals,
    reason = "modifier constants read as values, as in `mods::Ctrl`"
)]
pub const Ctrl: Mods = Mods {
    shift: false,
    ctrl: true,
    alt: false,
};

/// Alt-only modifier state.
#[expect(
    non_upper_case_globals,
    reason = "modifier constants read as values, as in `mods::Ctrl`"
)]
pub const Alt: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: true,
};

/// Logical key codes.
#[derive(Debug, PartialOrd, PartialEq, Hash, Eq, Clone, Copy)]
pub enum KeyCode {
    /// Backspace key.
    Backspace,
    /// Enter/return key.
    Enter,
    /// Left arrow key.
    Left,
    /// Right arrow key.
    Right,
    /// Up arrow key.
    Up,
    /// Down arrow key.
    Down,
    /// Home key.
    Home,
    /// End key.
    End,
    /// Page up key.
    PageUp,
    /// Page down key.
    PageDown,
    /// Tab key.
    Tab,
    /// Shift + Tab key.
    BackTab,
    /// Delete key.
    Delete,
    /// Insert key.
    Insert,
    /// Null key code.
    Null,
    /// Escape key.
    Esc,
    /// Caps lock key.
    CapsLock,
    /// Scroll lock key.
    ScrollLock,
    /// Num lock key.
    NumLock,
    /// Print screen key.
    PrintScreen,
    /// Pause key.
    Pause,
    /// Menu key.
    Menu,
    /// Keypad "begin" key.
    KeypadBegin,
    /// F key.
    ///
    /// `KeyCode::F(1)` represents the F1 key, and so on.
    F(u8),
    /// A character.
    ///
    /// `KeyCode::Char('c')` represents the `c` character, and so on.
    Char(char),
}

impl From<char> for KeyCode {
    fn from(c: char) -> Self {
        Self::Char(c)
    }
}

/// A keystroke along with modifiers.
#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub struct Key {
    /// Modifier state.
    pub mods: Mods,
    /// Key code.
    pub key: KeyCode,
}

impl Key {
    /// Normalize key inputs for binding and matching.
    ///
    /// Normalization handles two common sources of divergence across terminals:
    ///
    /// - **Ctrl-modified ASCII control codes** (0x00–0x1F and 0x7F) are mapped
    ///   to canonical printable equivalents (e.g. 0x01 → `A`, 0x1B → `[`, 0x7F
    ///   → `?`). Some terminals emit control codes without setting the Ctrl
    ///   modifier, so these codes are treated as Ctrl-combinations even if Ctrl
    ///   isn't reported. Ctrl+`_`, Ctrl+`?`, and Ctrl+`7` then alias to `/` to
    ///   align with common `Ctrl+/` help bindings, and Ctrl+`4`, Ctrl+`5`,
    ///   Ctrl+`6` alias to `\`, `]`, and `^`.
    /// - **Shift handling** is applied after Ctrl canonicalization.
    ///
    /// Handling of the shift key is the most intricate part of this module.
    /// When we receive an event, it includes the shift modifier and also the
    /// modified character - e.g. "shift + A" or "shift + (". However, when
    /// users bind keys, it's more intuitive to bind just "A" or "(". We don't
    /// know what the keyboard mapping or input method is for the user - so it's
    /// not possible in a general way for us to map between, say, an input like
    /// "shift + 0" to the shifted key "(". Conversely, if we see an input of
    /// "shift + (", we don't know if the user pressed "shift + 0" or if they
    /// have a weird keyboard layout that actually permits "shift + (" without a
    /// shift conversion.
    ///
    /// To handle this, we have to make a lossy compromise. We define a
    /// normalisation applied to input for the purpose of key binding matching
    /// as follows:
    ///
    /// - If shift is present:
    ///     - If the key is ascii lowercase, convert it to uppercase and remove
    ///       shift
    ///     - If the key is space, or types no character, leave shift intact
    ///     - in all other cases, just remove shift
    ///
    /// | input             | normalization    |
    /// |-------------------|------------------|
    /// | shift + A         | A                |
    /// | shift + a         | A                |
    /// | shift + )         | )                |
    /// | shift + enter     | shift + enter    |
    /// | shift + space     | shift + space    |
    /// | shift + ctrl + A  | ctrl + A         |
    ///
    /// `normalize` must be called explicitly when needed. Comparison is literal
    /// and straightforward and does not normalize. `parse_spec` normalizes
    /// its result.
    #[must_use]
    pub fn normalize(&self) -> Self {
        let mut normalized = *self;
        if let KeyCode::Char(c) = normalized.key {
            if let Some(mapped) = ctrl_control_code(c) {
                normalized.key = KeyCode::Char(mapped);
                normalized.mods.ctrl = true;
            }
            if normalized.mods.ctrl
                && let KeyCode::Char(c) = normalized.key
                && let Some(mapped) = ctrl_alias_char(c)
            {
                normalized.key = KeyCode::Char(mapped);
            }
        }

        // A terminal reports Shift+Tab as BackTab, so both name one key.
        if normalized.key == KeyCode::BackTab {
            normalized.key = KeyCode::Tab;
            normalized.mods.shift = true;
        }

        // Shift is folded into the character it produced, except for space,
        // which keeps it.
        if normalized.mods.shift
            && let KeyCode::Char(c) = normalized.key
            && c != ' '
        {
            normalized.key = KeyCode::Char(c.to_ascii_uppercase());
            normalized.mods.shift = false;
        }
        normalized
    }

    /// Return the character this key produces as plain text, if any.
    ///
    /// A `Char` produces text unless Ctrl or Alt turns it into a command.
    /// Shift does not disqualify a character, because a terminal can report
    /// the produced character and the Shift modifier together.
    pub fn text_char(&self) -> Option<char> {
        if self.mods.ctrl || self.mods.alt {
            return None;
        }
        match self.key {
            KeyCode::Char(character) => Some(character),
            _ => None,
        }
    }

    /// Parse a key specification such as `ctrl-s`, `PageDown`, or `A`.
    pub fn parse_spec(spec: &str) -> Result<Self, ParseError> {
        let spec = spec.trim();
        if spec.chars().count() == 1 {
            return Ok(Self::from(parse_key_code(spec).map_err(ParseError::new)?).normalize());
        }
        let (mods, key_part) = parse_spec_parts(spec).map_err(ParseError::new)?;
        Ok((mods + parse_key_code(key_part).map_err(ParseError::new)?).normalize())
    }

    /// Return the label hints and help show for this key: named keys
    /// lowercased, arrows drawn as arrows, and the page keys shortened.
    ///
    /// Arrows are ambiguous-width characters, and many terminal fonts draw them
    /// wider than their one cell. Each arrow keeps a blank cell after it for
    /// the glyph to spill into, so it never covers the next key.
    pub fn label(&self) -> String {
        let code = match self.key {
            KeyCode::Left => "← ".to_string(),
            KeyCode::Right => "→ ".to_string(),
            KeyCode::Up => "↑ ".to_string(),
            KeyCode::Down => "↓ ".to_string(),
            KeyCode::PageDown => "pgdown".to_string(),
            KeyCode::PageUp => "pgup".to_string(),
            KeyCode::Char(' ') => "space".to_string(),
            // Literal keys keep their case, which distinguishes them.
            KeyCode::Char(character) => character.to_string(),
            code => code.to_string().to_ascii_lowercase(),
        };
        if self.mods == Empty {
            code
        } else {
            format!("{}+{code}", self.mods.to_string().to_ascii_lowercase())
        }
    }
}

/// Return the keys that type `text`, one for each character. A line break,
/// `\r\n` too, is one Enter, and a tab is Tab.
pub(crate) fn typed_keys(text: &str) -> impl Iterator<Item = Key> + '_ {
    let mut previous = None;
    text.chars().filter_map(move |character| {
        let after_return = previous.replace(character) == Some('\r');
        match character {
            '\n' if after_return => None,
            '\n' | '\r' => Some(KeyCode::Enter.into()),
            '\t' => Some(KeyCode::Tab.into()),
            character => Some(Key::from(character).normalize()),
        }
    })
}

/// Split an input specification into its modifier set and its trailing body.
/// Modifiers separate with `-` or `+`. A `-` or `+` after such a separator is
/// the body, as in `ctrl+-`.
pub(crate) fn parse_spec_parts(spec: &str) -> Result<(Mods, &str), String> {
    const SEPARATORS: [char; 2] = ['-', '+'];
    let spec = spec.trim();
    let separator_body = spec.strip_suffix(SEPARATORS).filter(|modifiers| {
        modifiers.ends_with(SEPARATORS) && !modifiers.trim_matches(SEPARATORS).is_empty()
    });
    let mut parts = separator_body
        .unwrap_or(spec)
        .split(SEPARATORS)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let body = match separator_body {
        Some(modifiers) => &spec[modifiers.len()..],
        None => parts.pop().ok_or("input specification cannot be empty")?,
    };

    let mut mods = Empty;
    for part in parts {
        if part.eq_ignore_ascii_case("ctrl") || part.eq_ignore_ascii_case("control") {
            mods.ctrl = true;
        } else if part.eq_ignore_ascii_case("alt") {
            mods.alt = true;
        } else if part.eq_ignore_ascii_case("shift") {
            mods.shift = true;
        } else {
            return Err(format!("unknown modifier: {part}"));
        }
    }
    Ok((mods, body))
}

/// Parse a single key name into a key code.
fn parse_key_code(spec: &str) -> Result<KeyCode, String> {
    if spec.chars().count() == 1 {
        return Ok(KeyCode::Char(
            spec.chars().next().expect("single-character key spec"),
        ));
    }

    let lower = spec.to_ascii_lowercase();
    let code = match lower.as_str() {
        "backspace" => KeyCode::Backspace,
        "enter" | "return" => KeyCode::Enter,
        "left" | "arrowleft" => KeyCode::Left,
        "right" | "arrowright" => KeyCode::Right,
        "up" | "arrowup" => KeyCode::Up,
        "down" | "arrowdown" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "delete" | "del" => KeyCode::Delete,
        "insert" | "ins" => KeyCode::Insert,
        "null" => KeyCode::Null,
        "esc" | "escape" => KeyCode::Esc,
        "capslock" => KeyCode::CapsLock,
        "scrolllock" => KeyCode::ScrollLock,
        "numlock" => KeyCode::NumLock,
        "printscreen" => KeyCode::PrintScreen,
        "pause" => KeyCode::Pause,
        "menu" => KeyCode::Menu,
        "keypadbegin" => KeyCode::KeypadBegin,
        "space" => KeyCode::Char(' '),
        _ => {
            if let Some(number) = lower.strip_prefix('f') {
                let number = number
                    .parse::<u8>()
                    .map_err(|_| format!("invalid function key: {spec}"))?;
                return Ok(KeyCode::F(number));
            }
            return Err(format!("unknown key: {spec}"));
        }
    };
    Ok(code)
}

/// Map ASCII control codes to canonical printable characters.
fn ctrl_control_code(c: char) -> Option<char> {
    match c {
        '\u{0}' => Some('@'),
        '\u{1}'..='\u{1A}' => Some((c as u8 + b'@') as char),
        '\u{1B}' => Some('['),
        '\u{1C}' => Some('\\'),
        '\u{1D}' => Some(']'),
        '\u{1E}' => Some('^'),
        '\u{1F}' => Some('/'),
        '\u{7F}' => Some('?'),
        _ => None,
    }
}

/// Map Ctrl-modified printable aliases to canonical equivalents.
fn ctrl_alias_char(c: char) -> Option<char> {
    match c {
        '_' => Some('/'),
        '?' => Some('/'),
        '4' => Some('\\'),
        '5' => Some(']'),
        '6' => Some('^'),
        '7' => Some('/'),
        _ => None,
    }
}

impl PartialEq<char> for Key {
    /// An unmodified key matches the character it produces.
    fn eq(&self, c: &char) -> bool {
        self.mods == Empty && self.key == KeyCode::Char(*c)
    }
}

impl From<char> for Key {
    fn from(c: char) -> Self {
        Self {
            mods: Empty,
            key: KeyCode::Char(c),
        }
    }
}

impl From<KeyCode> for Key {
    fn from(c: KeyCode) -> Self {
        Self {
            mods: Empty,
            key: c,
        }
    }
}

impl fmt::Display for KeyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backspace => write!(f, "Backspace"),
            Self::Enter => write!(f, "Enter"),
            Self::Left => write!(f, "Left"),
            Self::Right => write!(f, "Right"),
            Self::Up => write!(f, "Up"),
            Self::Down => write!(f, "Down"),
            Self::Home => write!(f, "Home"),
            Self::End => write!(f, "End"),
            Self::PageUp => write!(f, "PageUp"),
            Self::PageDown => write!(f, "PageDown"),
            Self::Tab => write!(f, "Tab"),
            Self::BackTab => write!(f, "BackTab"),
            Self::Delete => write!(f, "Delete"),
            Self::Insert => write!(f, "Insert"),
            Self::Null => write!(f, "Null"),
            Self::Esc => write!(f, "Esc"),
            Self::CapsLock => write!(f, "CapsLock"),
            Self::ScrollLock => write!(f, "ScrollLock"),
            Self::NumLock => write!(f, "NumLock"),
            Self::PrintScreen => write!(f, "PrintScreen"),
            Self::Pause => write!(f, "Pause"),
            Self::Menu => write!(f, "Menu"),
            Self::KeypadBegin => write!(f, "KeypadBegin"),
            Self::F(n) => write!(f, "F{n}"),
            Self::Char(' ') => write!(f, "Space"),
            Self::Char(c) => write!(f, "{c}"),
        }
    }
}

impl fmt::Display for Mods {
    /// Write the active modifiers as `Ctrl+Alt+Shift`, or nothing when none are
    /// set.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = "";
        for (active, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
        ] {
            if active {
                write!(f, "{separator}{name}")?;
                separator = "+";
            }
        }
        Ok(())
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mods == Empty {
            write!(f, "{}", self.key)
        } else {
            write!(f, "{}+{}", self.mods, self.key)
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::{prelude::*, test_runner::TestCaseResult};

    use crate::{error::Result, input::key::*};

    #[test]
    fn typed_text_is_the_keys_of_its_characters() {
        let keys = |text| typed_keys(text).collect::<Vec<_>>();
        let enter = Key::from(KeyCode::Enter);
        assert_eq!(keys("aB é"), ['a', 'B', ' ', 'é'].map(Key::from));
        assert_eq!(keys("\t\n"), [KeyCode::Tab.into(), enter]);
        assert_eq!(keys("\r\n\n\r\r"), [enter; 4], "a pair is one break");
        assert_eq!(keys("\x01"), [Ctrl + 'A'], "a control code is its chord");
        assert!(keys("").is_empty());
    }

    #[test]
    fn a_back_tab_normalizes_to_shift_tab() {
        assert_eq!(
            Key::from(KeyCode::BackTab).normalize(),
            Shift + KeyCode::Tab
        );
        assert_eq!((Shift + KeyCode::BackTab).normalize(), Shift + KeyCode::Tab);
    }

    #[test]
    fn normalize() -> Result<()> {
        assert_eq!((Shift + 'A').normalize(), 'A',);
        assert_eq!((Shift + 'a').normalize(), 'A',);
        assert_eq!((Shift + ')').normalize(), ')',);
        assert_eq!((Shift + ' ').normalize(), Shift + ' ');
        assert_eq!((Shift + KeyCode::Enter).normalize(), Shift + KeyCode::Enter);

        assert_eq!((Shift + Alt + 'A').normalize(), Alt + 'A',);
        assert_eq!((Ctrl + '\u{1}').normalize(), Ctrl + 'A');
        assert_eq!((Ctrl + '\u{1A}').normalize(), Ctrl + 'Z');
        assert_eq!((Ctrl + '\u{1B}').normalize(), Ctrl + '[');
        assert_eq!((Ctrl + '\u{1C}').normalize(), Ctrl + '\\');
        assert_eq!((Ctrl + '\u{1D}').normalize(), Ctrl + ']');
        assert_eq!((Ctrl + '\u{1E}').normalize(), Ctrl + '^');
        assert_eq!((Ctrl + '\u{1F}').normalize(), Ctrl + '/');
        assert_eq!((Ctrl + '_').normalize(), Ctrl + '/');
        assert_eq!((Ctrl + '?').normalize(), Ctrl + '/');
        assert_eq!((Ctrl + '\u{7F}').normalize(), Ctrl + '/');
        assert_eq!((Ctrl + '4').normalize(), Ctrl + '\\');
        assert_eq!((Ctrl + '5').normalize(), Ctrl + ']');
        assert_eq!((Ctrl + '6').normalize(), Ctrl + '^');
        assert_eq!((Ctrl + '7').normalize(), Ctrl + '/');
        assert_eq!(Key::from('\u{1}').normalize(), Ctrl + 'A');
        assert_eq!(Key::from('\u{1F}').normalize(), Ctrl + '/');
        assert_eq!(Key::from('\u{7F}').normalize(), Ctrl + '/');
        Ok(())
    }

    #[test]
    fn text_char_reads_plain_characters_only() {
        assert_eq!(Key::from('a').text_char(), Some('a'));
        assert_eq!((Shift + 'a').text_char(), Some('a'));
        assert_eq!((Shift + 'A').text_char(), Some('A'));
        assert_eq!(Key::from(' ').text_char(), Some(' '));
        assert_eq!(Key::from('\u{1}').text_char(), Some('\u{1}'));
        assert_eq!((Ctrl + 'a').text_char(), None);
        assert_eq!((Alt + 'a').text_char(), None);
        assert_eq!((Ctrl + Alt + 'a').text_char(), None);
        assert_eq!(Key::from(KeyCode::Enter).text_char(), None);
        assert_eq!(Key::from(KeyCode::F(5)).text_char(), None);
    }

    #[test]
    fn parse_specs() -> Result<()> {
        assert_eq!(Key::parse_spec("ctrl-s"), Ok(Ctrl + 's'));
        assert_eq!(Key::parse_spec("PageDown"), Ok(KeyCode::PageDown.into()));
        assert_eq!(Key::parse_spec("ArrowUp"), Ok(KeyCode::Up.into()));
        assert_eq!(Key::parse_spec("A"), Ok('A'.into()));
        assert_eq!(Key::parse_spec("Space"), Ok(' '.into()));
        assert_eq!(Key::parse_spec("+"), Ok('+'.into()));
        assert_eq!(Key::parse_spec("-"), Ok('-'.into()));
        assert!(Key::parse_spec("ctrl-what").is_err());
        Ok(())
    }

    /// A separator is also a key, so it can end a spec after the separator of
    /// the modifiers.
    #[test]
    fn a_separator_is_a_key_after_its_modifiers() {
        assert_eq!(Key::parse_spec("ctrl+-"), Ok(Ctrl + '-'));
        assert_eq!(Key::parse_spec("ctrl--"), Ok(Ctrl + '-'));
        assert_eq!(Key::parse_spec("ctrl-+"), Ok(Ctrl + '+'));
        assert_eq!(Key::parse_spec("Ctrl+Alt++"), Ok(Ctrl + Alt + '+'));
        for incomplete in ["ctrl-", "ctrl+", "--", "+-", "what+-"] {
            assert!(Key::parse_spec(incomplete).is_err(), "{incomplete}");
        }
    }

    #[test]
    fn every_ascii_key_prints_a_spec_that_parses_back() {
        for character in ' '..='~' {
            for mods in [Empty, Shift, Ctrl, Alt, Ctrl + Alt] {
                let key = (mods + character).normalize();
                assert_eq!(Key::parse_spec(&key.to_string()), Ok(key), "{key}");
            }
        }
    }

    /// A key spec in the shape a keymap writes: modifiers, separators, and a
    /// key name, a function key, or any one character.
    fn key_spec() -> impl Strategy<Value = String> {
        let modifier = prop::sample::select(vec!["ctrl", "Control", "alt", "Shift", "meta", ""]);
        let separator = prop::sample::select(vec!["-", "+", "--", " "]);
        let body = prop_oneof![
            prop::sample::select(vec![
                "Enter",
                "esc",
                "PageDown",
                "BackTab",
                "space",
                "F12",
                "f0",
                "f300",
                "Left",
                "ArrowUp",
                "KeypadBegin",
                "nope",
            ])
            .prop_map(str::to_owned),
            any::<char>().prop_map(String::from),
            "[a-z]{0,3}",
        ];
        (prop::collection::vec((modifier, separator), 0..3), body).prop_map(|(mods, body)| {
            let mut spec = String::new();
            for (modifier, separator) in mods {
                spec.push_str(modifier);
                spec.push_str(separator);
            }
            spec + &body
        })
    }

    /// `spec` parses without a panic, and a key it parses to prints a spec
    /// that parses back to the same key.
    fn round_trips(spec: &str) -> TestCaseResult {
        if let Ok(key) = Key::parse_spec(spec) {
            let printed = key.to_string();
            prop_assert_eq!(
                Key::parse_spec(&printed).ok(),
                Some(key),
                "{:?} printed {:?}",
                spec,
                printed
            );
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn an_arbitrary_key_spec_parses_or_fails_and_prints_back(spec in any::<String>()) {
            round_trips(&spec)?;
        }

        #[test]
        fn a_keymap_shaped_key_spec_parses_or_fails_and_prints_back(spec in key_spec()) {
            round_trips(&spec)?;
        }
    }
}
