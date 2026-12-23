//! The screen a page runs on, as one setting: its size, the screen's pixel ratio (Windows
//! display scaling) and the browser's zoom, or `native` for the window as it is.
//!
//! | Written | Means |
//! |---|---|
//! | `native` (or `off`) | no emulation: the browser window's own size, pixel ratio and zoom |
//! | `1280x720` | a 1280 by 720 window, pixel ratio 1, zoom 100% (the default) |
//! | `1280x720@1.5` | the same window on a screen scaled to 150% (a 1920 by 1080 screen at 150%) |
//! | `1366x768@1.25,zoom=110%` | display scaling 125% and the browser zoomed to 110% |
//!
//! Size is the window in CSS pixels at 100% zoom, the way Windows reports it with display
//! scaling on. Zoom works like Ctrl and +: the page sees a smaller viewport (`1280x720` at
//! `zoom=125%` is 1024 by 576 CSS pixels) drawn with more pixels each (pixel ratio times
//! 1.25), exactly what a user zooming in gets. Scale and zoom take `1.5`, `1.5x` or `150%`.
//!
//! Everything that takes a point works in CSS pixels of the viewport, so a test's clicks, the
//! boxes [`crate::ocr`] reads and `ocr=` anchors land on the same thing at every setting.
//! Nothing here clicks screen pixels.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Environment variable that sets the viewport when no option does.
pub const VIEWPORT_ENV: &str = "PNEUMATIC_VIEWPORT";

/// A fixed screen: window size in CSS pixels at 100% zoom, pixel ratio and browser zoom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    /// device pixels per CSS pixel before zoom: Windows display scaling (1.25 = 125%)
    pub scale: f64,
    /// browser zoom (1.25 = 125%)
    pub zoom: f64,
}

impl Screen {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            scale: 1.0,
            zoom: 1.0,
        }
    }
    pub fn scale(mut self, scale: f64) -> Self {
        self.scale = scale;
        self
    }
    pub fn zoom(mut self, zoom: f64) -> Self {
        self.zoom = zoom;
        self
    }
    /// The viewport the page sees, in CSS pixels: the window shrunk by the zoom.
    pub fn css_size(&self) -> (u32, u32) {
        let z = self.zoom;
        (
            ((self.width as f64 / z).round() as u32).max(1),
            ((self.height as f64 / z).round() as u32).max(1),
        )
    }
    /// Device pixels per CSS pixel the page sees (`devicePixelRatio`): scale times zoom.
    pub fn device_scale(&self) -> f64 {
        self.scale * self.zoom
    }
    fn check(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            bail!("a viewport needs a width and height above zero");
        }
        if self.width > 10_000 || self.height > 10_000 {
            bail!(
                "a viewport of {}x{} is larger than any screen",
                self.width,
                self.height
            );
        }
        for (what, v) in [("scale", self.scale), ("zoom", self.zoom)] {
            if !v.is_finite() || !(0.25..=5.0).contains(&v) {
                bail!("viewport {what} {v} is outside 25% to 500%");
            }
        }
        Ok(())
    }
}

/// The viewport setting: a fixed [`Screen`] or the window as it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ViewportSetting {
    /// no emulation: the browser window's own size, pixel ratio and zoom
    Native,
    Fixed(Screen),
}

impl Default for ViewportSetting {
    /// `1280x720`, pixel ratio 1, zoom 100%: the same on every machine.
    fn default() -> Self {
        ViewportSetting::Fixed(Screen::new(1280, 720))
    }
}

impl ViewportSetting {
    /// `PNEUMATIC_VIEWPORT`, when it is set and not empty.
    pub fn from_env() -> Option<Result<Self>> {
        let v = std::env::var(VIEWPORT_ENV).ok()?;
        let v = v.trim();
        if v.is_empty() {
            return None;
        }
        Some(v.parse().map_err(|e| anyhow!("{VIEWPORT_ENV}={v}: {e}")))
    }

    pub fn screen(&self) -> Option<&Screen> {
        match self {
            ViewportSetting::Native => None,
            ViewportSetting::Fixed(s) => Some(s),
        }
    }
}

fn factor(s: &str, what: &str) -> Result<f64> {
    let t = s.trim().to_ascii_lowercase();
    let v = if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f64>().map(|v| v / 100.0)
    } else {
        t.trim_end_matches('x').trim().parse::<f64>()
    };
    v.map_err(|_| anyhow!("{what} `{s}` is not a number like 1.25, 1.25x or 125%"))
}

impl FromStr for ViewportSetting {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let t = s.trim();
        let lower = t.to_ascii_lowercase();
        if matches!(lower.as_str(), "native" | "off" | "none" | "window") {
            return Ok(ViewportSetting::Native);
        }
        let mut parts = t.split(',');
        let head = parts.next().unwrap_or("").trim();
        let (size, scale) = match head.split_once('@') {
            Some((a, b)) => (a, Some(b)),
            None => (head, None),
        };
        let (w, h) = size.split_once(['x', 'X', '×']).ok_or_else(|| {
            anyhow!("viewport `{s}`: write WIDTHxHEIGHT, like 1280x720, or native")
        })?;
        let parse = |n: &str| {
            n.trim()
                .parse::<u32>()
                .map_err(|_| anyhow!("viewport `{s}`: `{n}` is not a whole number of pixels"))
        };
        let mut screen = Screen::new(parse(w)?, parse(h)?);
        if let Some(sc) = scale {
            screen.scale = factor(sc, "scale")?;
        }
        for p in parts {
            let (k, v) = p
                .split_once('=')
                .ok_or_else(|| anyhow!("viewport `{s}`: `{p}` should be zoom=125% or scale=1.5"))?;
            match k.trim().to_ascii_lowercase().as_str() {
                "zoom" => screen.zoom = factor(v, "zoom")?,
                "scale" | "dpr" => screen.scale = factor(v, "scale")?,
                other => bail!("viewport `{s}`: unknown part `{other}` (zoom or scale)"),
            }
        }
        screen.check()?;
        Ok(ViewportSetting::Fixed(screen))
    }
}

fn trim_num(v: f64) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl fmt::Display for ViewportSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ViewportSetting::Native => f.write_str("native"),
            ViewportSetting::Fixed(s) => {
                write!(f, "{}x{}", s.width, s.height)?;
                if s.scale != 1.0 {
                    write!(f, "@{}", trim_num(s.scale))?;
                }
                if s.zoom != 1.0 {
                    write!(f, ",zoom={}%", trim_num(s.zoom * 100.0))?;
                }
                Ok(())
            }
        }
    }
}

impl Serialize for ViewportSetting {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ViewportSetting {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl crate::Tab {
    /// Put the page on this screen (see [`crate::viewport`]). `Native` removes any size, pixel
    /// ratio or zoom set before, so the window's own apply.
    pub async fn apply_viewport(&self, v: &ViewportSetting) -> Result<()> {
        match v {
            ViewportSetting::Native => self.clear_viewport().await,
            ViewportSetting::Fixed(s) => {
                s.check()?;
                let (w, h) = s.css_size();
                self.set_viewport(w, h, s.device_scale(), false).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(s: &str) -> Screen {
        *s.parse::<ViewportSetting>().unwrap().screen().unwrap()
    }

    #[test]
    fn reads_every_way_of_writing_it() {
        assert_eq!(
            "native".parse::<ViewportSetting>().unwrap(),
            ViewportSetting::Native
        );
        assert_eq!(
            " Off ".parse::<ViewportSetting>().unwrap(),
            ViewportSetting::Native
        );
        assert_eq!(fixed("1280x720"), Screen::new(1280, 720));
        assert_eq!(fixed("1280x720@1.5").scale, 1.5);
        assert_eq!(fixed("1280X720@150%").scale, 1.5);
        assert_eq!(fixed("1280x720@2x").scale, 2.0);
        let s = fixed("1366x768@1.25,zoom=110%");
        assert_eq!((s.width, s.height, s.scale), (1366, 768, 1.25));
        assert!((s.zoom - 1.1).abs() < 1e-9);
        assert_eq!(fixed("1920x1080, zoom=1.25").zoom, 1.25);
        assert_eq!(fixed("1920x1080,dpr=2").scale, 2.0);
    }

    #[test]
    fn refuses_what_no_screen_is() {
        for bad in [
            "",
            "1280",
            "0x720",
            "1280x720@0",
            "1280x720@abc",
            "1280x720,zoom=900%",
            "1280x720,tilt=3",
            "1280x720,zoom",
            "99999x720",
        ] {
            assert!(bad.parse::<ViewportSetting>().is_err(), "{bad}");
        }
    }

    #[test]
    fn zoom_shrinks_the_page_and_sharpens_it() {
        let s = fixed("1280x720@1.5,zoom=125%");
        assert_eq!(s.css_size(), (1024, 576));
        assert!((s.device_scale() - 1.875).abs() < 1e-9);
        // without zoom the page is the window
        assert_eq!(fixed("1366x768@2").css_size(), (1366, 768));
    }

    #[test]
    fn writes_back_what_it_read() {
        for s in [
            "native",
            "1280x720",
            "1280x720@1.5",
            "1366x768@1.25,zoom=110%",
        ] {
            let v: ViewportSetting = s.parse().unwrap();
            assert_eq!(v.to_string(), s);
            assert_eq!(v.to_string().parse::<ViewportSetting>().unwrap(), v);
        }
        assert_eq!(ViewportSetting::default().to_string(), "1280x720");
        let j = serde_json::to_string(&ViewportSetting::default()).unwrap();
        assert_eq!(j, "\"1280x720\"");
        let back: ViewportSetting = serde_json::from_str("\"1920x1080@1.25\"").unwrap();
        assert_eq!(back.screen().unwrap().scale, 1.25);
    }
}
