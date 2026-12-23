//! WebDriver key codes: the Unicode private-use characters `\u{E000}`..`\u{E05D}` that
//! Selenium's `Keys` send for special keys, as DevTools key names.

/// What one character of a Send Keys string or a key action means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// `\u{E000}`: release every held modifier
    Null,
    /// Shift, Control, Alt or Meta, as a DevTools modifier bit (Alt 1, Control 2, Meta 4,
    /// Shift 8)
    Modifier(i64),
    /// A named key (`Enter`, `ArrowLeft`, `F5`) or a character of text
    Named(&'static str),
    Char(char),
}

pub const ALT: i64 = 1;
pub const CONTROL: i64 = 2;
pub const META: i64 = 4;
pub const SHIFT: i64 = 8;

pub fn key_for(c: char) -> Key {
    let k = match c {
        '\u{E000}' => return Key::Null,
        '\u{E008}' | '\u{E050}' => return Key::Modifier(SHIFT),
        '\u{E009}' | '\u{E051}' => return Key::Modifier(CONTROL),
        '\u{E00A}' | '\u{E052}' => return Key::Modifier(ALT),
        '\u{E03D}' | '\u{E053}' => return Key::Modifier(META),
        '\u{E001}' => "Cancel",
        '\u{E002}' => "Help",
        '\u{E003}' => "Backspace",
        '\u{E004}' => "Tab",
        '\u{E005}' => "Clear",
        '\u{E006}' | '\u{E007}' => "Enter",
        '\u{E00B}' => "Pause",
        '\u{E00C}' => "Escape",
        '\u{E00D}' => " ",
        '\u{E00E}' | '\u{E054}' => "PageUp",
        '\u{E00F}' | '\u{E055}' => "PageDown",
        '\u{E010}' | '\u{E056}' => "End",
        '\u{E011}' | '\u{E057}' => "Home",
        '\u{E012}' | '\u{E058}' => "ArrowLeft",
        '\u{E013}' | '\u{E059}' => "ArrowUp",
        '\u{E014}' | '\u{E05A}' => "ArrowRight",
        '\u{E015}' | '\u{E05B}' => "ArrowDown",
        '\u{E016}' | '\u{E05C}' => "Insert",
        '\u{E017}' | '\u{E05D}' => "Delete",
        '\u{E018}' => ";",
        '\u{E019}' => "=",
        '\u{E01A}' => "0",
        '\u{E01B}' => "1",
        '\u{E01C}' => "2",
        '\u{E01D}' => "3",
        '\u{E01E}' => "4",
        '\u{E01F}' => "5",
        '\u{E020}' => "6",
        '\u{E021}' => "7",
        '\u{E022}' => "8",
        '\u{E023}' => "9",
        '\u{E024}' => "*",
        '\u{E025}' => "+",
        '\u{E026}' => ",",
        '\u{E027}' => "-",
        '\u{E028}' => ".",
        '\u{E029}' => "/",
        '\u{E031}' => "F1",
        '\u{E032}' => "F2",
        '\u{E033}' => "F3",
        '\u{E034}' => "F4",
        '\u{E035}' => "F5",
        '\u{E036}' => "F6",
        '\u{E037}' => "F7",
        '\u{E038}' => "F8",
        '\u{E039}' => "F9",
        '\u{E03A}' => "F10",
        '\u{E03B}' => "F11",
        '\u{E03C}' => "F12",
        '\u{E040}' => "ZenkakuHankaku",
        // newlines type Enter, as in chromedriver
        '\n' | '\r' => "Enter",
        '\t' => "Tab",
        c => return Key::Char(c),
    };
    Key::Named(k)
}

/// The key name for a typed character with Shift held (Selenium sends `Keys.SHIFT + "a"` for
/// `A`).
pub fn shifted(c: char, mods: i64) -> String {
    if mods & SHIFT != 0 && c.is_ascii_lowercase() {
        c.to_ascii_uppercase().to_string()
    } else {
        c.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_selenium_keys() {
        assert_eq!(key_for('\u{E007}'), Key::Named("Enter"));
        assert_eq!(key_for('\u{E006}'), Key::Named("Enter"));
        assert_eq!(key_for('\u{E004}'), Key::Named("Tab"));
        assert_eq!(key_for('\u{E003}'), Key::Named("Backspace"));
        assert_eq!(key_for('\u{E015}'), Key::Named("ArrowDown"));
        assert_eq!(key_for('\u{E035}'), Key::Named("F5"));
        assert_eq!(key_for('\u{E009}'), Key::Modifier(CONTROL));
        assert_eq!(key_for('\u{E008}'), Key::Modifier(SHIFT));
        assert_eq!(key_for('\u{E000}'), Key::Null);
        assert_eq!(key_for('a'), Key::Char('a'));
        assert_eq!(key_for('\n'), Key::Named("Enter"));
        assert_eq!(shifted('a', SHIFT), "A");
        assert_eq!(shifted('a', CONTROL), "a");
    }
}
