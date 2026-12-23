//! Key names (`Enter`, `Control+A`, `ArrowDown`) as WebDriver key actions: named keys are the
//! private-use characters of the WebDriver spec (`Enter` is `\u{E007}`), the same table the
//! WebDriver server reads in the other direction ([`crate::webdriver::keys`]).

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::webdriver::keys::{Key, key_for};

/// The `value` of a WebDriver key action for one key name.
pub(crate) fn key_value(name: &str) -> Result<String> {
    if name.chars().count() == 1 {
        return Ok(name.to_string());
    }
    let alias = match name {
        "Space" => return Ok(" ".into()),
        "Esc" => "Escape",
        "Return" => "Enter",
        "Up" => "ArrowUp",
        "Down" => "ArrowDown",
        "Left" => "ArrowLeft",
        "Right" => "ArrowRight",
        "Del" => "Delete",
        n => n,
    };
    if let Some(m) = modifier_value(alias) {
        return Ok(m.to_string());
    }
    if alias == "Enter" {
        // E006 is Return, the numeric keypad's Enter; E007 is the main key
        return Ok('\u{E007}'.to_string());
    }
    // the first code point with this name: the main keys come before their keypad twins
    ('\u{E001}'..='\u{E05D}')
        .find(|&c| matches!(key_for(c), Key::Named(n) if n == alias))
        .map(|c| c.to_string())
        .ok_or_else(|| anyhow::anyhow!("unknown key `{name}`"))
}

fn modifier_value(name: &str) -> Option<char> {
    Some(match name {
        "Shift" => '\u{E008}',
        "Control" | "Ctrl" => '\u{E009}',
        "Alt" => '\u{E00A}',
        "Meta" | "Command" | "Cmd" => '\u{E03D}',
        "ControlOrMeta" => {
            if cfg!(target_os = "macos") {
                '\u{E03D}'
            } else {
                '\u{E009}'
            }
        }
        _ => return None,
    })
}

/// The key actions for a combo such as `Control+Shift+K`: modifiers down in order, the key
/// down and up, modifiers up in reverse.
pub(crate) fn combo_actions(combo: &str) -> Result<Vec<Value>> {
    // `+` alone, or a combo ending in `++`, means the plus key
    let (mods, key) = match combo.strip_suffix("++") {
        Some(rest) => (rest, "+"),
        None if combo == "+" => ("", "+"),
        None => match combo.rsplit_once('+') {
            Some((m, k)) => (m, k),
            None => ("", combo),
        },
    };
    if key.is_empty() {
        bail!("empty key in `{combo}`");
    }
    let mut mod_values = Vec::new();
    for m in mods.split('+').filter(|m| !m.is_empty()) {
        match modifier_value(m) {
            Some(c) => mod_values.push(c.to_string()),
            None => bail!("`{m}` in `{combo}` is not a modifier (Shift, Control, Alt, Meta)"),
        }
    }
    let k = key_value(key)?;
    let mut a: Vec<Value> = Vec::new();
    for m in &mod_values {
        a.push(json!({"type": "keyDown", "value": m}));
    }
    a.push(json!({"type": "keyDown", "value": k}));
    a.push(json!({"type": "keyUp", "value": k}));
    for m in mod_values.iter().rev() {
        a.push(json!({"type": "keyUp", "value": m}));
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_to_webdriver_keys() {
        assert_eq!(key_value("Enter").unwrap(), "\u{E007}");
        assert_eq!(key_value("Tab").unwrap(), "\u{E004}");
        assert_eq!(key_value("Escape").unwrap(), "\u{E00C}");
        assert_eq!(key_value("Esc").unwrap(), "\u{E00C}");
        assert_eq!(key_value("ArrowDown").unwrap(), "\u{E015}");
        assert_eq!(key_value("Delete").unwrap(), "\u{E017}");
        assert_eq!(key_value("F5").unwrap(), "\u{E035}");
        assert_eq!(key_value("a").unwrap(), "a");
        assert_eq!(key_value("7").unwrap(), "7");
        assert_eq!(key_value("Space").unwrap(), " ");
        assert!(key_value("NoSuchKey").is_err());
    }

    #[test]
    fn combos_press_modifiers_around_the_key() {
        let a = combo_actions("Control+Shift+K").unwrap();
        let v: Vec<(&str, &str)> = a
            .iter()
            .map(|x| (x["type"].as_str().unwrap(), x["value"].as_str().unwrap()))
            .collect();
        assert_eq!(
            v,
            [
                ("keyDown", "\u{E009}"),
                ("keyDown", "\u{E008}"),
                ("keyDown", "K"),
                ("keyUp", "K"),
                ("keyUp", "\u{E008}"),
                ("keyUp", "\u{E009}"),
            ]
        );
        assert_eq!(combo_actions("Control++").unwrap().len(), 4);
        assert_eq!(combo_actions("+").unwrap()[0]["value"], "+");
        assert!(combo_actions("Banana+K").is_err());
    }
}
