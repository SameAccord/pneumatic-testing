//! Options for mouse actions on a [`crate::Tab`]: which button, how many clicks, held
//! modifier keys and where on the element, like Playwright's `click`, `dblclick`, `hover` and
//! `drag_to`. Every event goes through the browser's input pipeline (`Input.dispatchMouseEvent`),
//! so pages see real `mousedown`/`mouseup`/`click`/`dblclick`/`contextmenu` events with
//! `isTrusted` set, not events made up in JavaScript.

use anyhow::{Result, bail};
use chromiumoxide::cdp::browser_protocol::input::MouseButton as CdpButton;

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            _ => bail!("unknown mouse button `{s}` (left, right, middle)"),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
        }
    }

    /// The bit for this button in a `buttons` mask (left 1, right 2, middle 4).
    pub(crate) fn bit(self) -> i64 {
        match self {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        }
    }

    pub(crate) fn cdp(self) -> CdpButton {
        match self {
            MouseButton::Left => CdpButton::Left,
            MouseButton::Right => CdpButton::Right,
            MouseButton::Middle => CdpButton::Middle,
        }
    }
}

/// A point inside an element, in CSS pixels from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

impl Position {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// How to click. `ClickOptions::default()` is one left click in the element's center.
#[derive(Debug, Clone, PartialEq)]
pub struct ClickOptions {
    pub button: MouseButton,
    /// 2 is a double click: two press/release pairs, the second with a click count of 2, so
    /// the page gets `click`, `click`, `dblclick`
    pub click_count: u32,
    /// keys held during the click: `Alt`, `Control`, `Meta`, `Shift`
    pub modifiers: Vec<String>,
    /// where to click instead of the center
    pub position: Option<Position>,
    /// time between press and release
    pub delay: std::time::Duration,
}

impl Default for ClickOptions {
    fn default() -> Self {
        Self {
            button: MouseButton::Left,
            click_count: 1,
            modifiers: Vec::new(),
            position: None,
            delay: std::time::Duration::ZERO,
        }
    }
}

impl ClickOptions {
    pub fn double() -> Self {
        Self {
            click_count: 2,
            ..Self::default()
        }
    }
    pub fn right() -> Self {
        Self {
            button: MouseButton::Right,
            ..Self::default()
        }
    }
    pub fn button(mut self, b: MouseButton) -> Self {
        self.button = b;
        self
    }
    pub fn modifiers<S: Into<String>>(mut self, m: impl IntoIterator<Item = S>) -> Self {
        self.modifiers = m.into_iter().map(Into::into).collect();
        self
    }
    pub fn position(mut self, x: f64, y: f64) -> Self {
        self.position = Some(Position::new(x, y));
        self
    }
    pub fn delay(mut self, d: std::time::Duration) -> Self {
        self.delay = d;
        self
    }
}

/// How to drag. Moves are split into `steps` mouse moves (default 5), so pages that only start
/// a drag after the pointer travels a few pixels (sortable lists, sliders) see it start.
#[derive(Debug, Clone, PartialEq)]
pub struct DragOptions {
    /// where to grab the source instead of its center
    pub source_position: Option<Position>,
    /// where to drop on the target instead of its center
    pub target_position: Option<Position>,
    pub steps: u32,
}

impl Default for DragOptions {
    fn default() -> Self {
        Self {
            source_position: None,
            target_position: None,
            steps: 5,
        }
    }
}

/// The CDP modifier mask for `Alt`, `Control`/`Ctrl`, `Meta`/`Cmd`/`Command` and `Shift`.
pub fn modifier_mask<S: AsRef<str>>(names: &[S]) -> Result<i64> {
    let mut m = 0i64;
    for n in names {
        m |= match n.as_ref().to_ascii_lowercase().as_str() {
            "alt" => 1,
            "control" | "ctrl" | "controlormeta" => 2,
            "meta" | "cmd" | "command" => 4,
            "shift" => 8,
            other => bail!("unknown modifier `{other}` (Alt, Control, Meta, Shift)"),
        };
    }
    Ok(m)
}

/// The points a move from `from` to `to` passes through in `steps` moves, ending on `to`.
pub fn path(from: (f64, f64), to: (f64, f64), steps: u32) -> Vec<(f64, f64)> {
    let n = steps.max(1);
    (1..=n)
        .map(|i| {
            let t = f64::from(i) / f64::from(n);
            (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_parse_and_map_to_bits() {
        assert_eq!(MouseButton::parse("Right").unwrap(), MouseButton::Right);
        assert_eq!(MouseButton::parse("middle").unwrap().bit(), 4);
        assert_eq!(MouseButton::Left.bit() | MouseButton::Right.bit(), 3);
        assert!(MouseButton::parse("back").is_err());
    }

    #[test]
    fn modifiers_build_the_cdp_mask() {
        assert_eq!(modifier_mask(&["Shift", "ctrl"]).unwrap(), 10);
        assert_eq!(modifier_mask::<&str>(&[]).unwrap(), 0);
        assert!(modifier_mask(&["Hyper"]).is_err());
    }

    #[test]
    fn a_path_ends_on_the_target_in_even_steps() {
        let p = path((0.0, 0.0), (100.0, 50.0), 4);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0], (25.0, 12.5));
        assert_eq!(p[3], (100.0, 50.0));
        // zero steps still moves once
        assert_eq!(path((1.0, 1.0), (2.0, 2.0), 0), vec![(2.0, 2.0)]);
    }

    #[test]
    fn click_options_shortcuts() {
        assert_eq!(ClickOptions::double().click_count, 2);
        assert_eq!(ClickOptions::right().button, MouseButton::Right);
        let o = ClickOptions::default()
            .modifiers(["Shift"])
            .position(3.0, 4.0);
        assert_eq!(o.modifiers, vec!["Shift".to_string()]);
        assert_eq!(o.position, Some(Position::new(3.0, 4.0)));
    }
}
