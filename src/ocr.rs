//! Reading text off the screen (OCR), for pages that draw their text instead of putting it in
//! the DOM: a `<canvas>` app, a chart, an image of a form, an embedded viewer or a remote
//! session streamed into the page.
//!
//! The text comes from Windows' own OCR engine (`Windows.Media.Ocr`, in every Windows 10 and
//! 11): nothing to install, and it gives a box for every word. Elsewhere, and in builds without
//! the `ocr` feature, every OCR call fails with [`OcrUnavailable`].
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! // click the words "Discharge patient" wherever they are drawn
//! tab.click("ocr=Discharge patient").await?;
//! // only look inside the canvas, and take the second match
//! tab.click("#ward-board >> ocr=Bed 12 >> nth=1").await?;
//! // wait for a drawn word, or for it to go
//! pneumatic::expect(tab, "#chart >> ocr=Saved").to_be_visible().await?;
//! pneumatic::expect(tab, "ocr=Loading").not().to_be_visible().await?;
//! // everything it read, with boxes in viewport coordinates
//! let read = tab.ocr(Some("#chart")).await?;
//! println!("{}", read.text());
//! # Ok(()) }
//! ```
//!
//! **`ocr=` selectors.** `ocr=Save` matches words on screen containing "Save", ignoring case;
//! `ocr="Save"` matches whole words exactly; `ocr=/Bed \d+/i` is a regular expression. A match
//! stays within one line of text. Put a DOM selector in front (`#canvas >> ocr=Save`) to read
//! only that element's area. They work with `click`, `dblclick`, `right_click`, `hover`,
//! `drag_to`, `drag_by`, `wait_for` and `expect` (`to_be_visible`, `to_be_hidden`,
//! `to_have_count`, and the text checks, which see the whole line the first match is on).
//! There is no element behind a match, so `fill`, `type_text`, `press_on` and the like do not
//! take them: click the field by its drawn label, then use [`Tab::press`](crate::Tab::press).
//!
//! **One match or an error, never a guess.** When the words are on screen more than once, an
//! action does not take the first: it fails with [`OcrAmbiguous`], which lists every copy with
//! its box and suggests how to tell them apart. Say which one with anchors after the `ocr=`
//! part, each `>> key=value`, all of which must hold:
//!
//! | Anchor | Keeps the copies that are |
//! |---|---|
//! | `near=<text>` | closest to the anchor (edge to edge); ties within 4 px and 10% stay ambiguous |
//! | `inside=<text>`, `inside=css=<selector>`, `inside=x,y,w,h` | inside the anchor's box (measured by their centre) |
//! | `left-of=`, `right-of=`, `above=`, `below=` `<text>` or `css=<selector>` | on that side of the anchor, overlapping it across the other axis, nearest first |
//! | `within=<px>` | at most that far from their anchors (with another anchor) |
//! | `nth=N` | the Nth of what is left, nearest first (or in reading order without anchors; `-1` is the last) |
//!
//! A text anchor is written like the target (`Billing`, `"Billing"`, `/Bill(ing)?/i`) and must
//! itself be read on screen (in the same scope); a word never anchors itself. `css=` anchors
//! are elements of the top page or a same-origin frame (one selector, no `>>` chain), and
//! `x,y,w,h` is a box in CSS pixels of the viewport.
//!
//! ```text
//! #form >> ocr="Save" >> near="Billing"           the Save next to the Billing caption
//! ocr=Delete >> right-of="Row 12"                 the Delete on row 12's line
//! ocr=Open >> inside=css=#orders-panel >> nth=0   the first Open in the orders panel
//! ```
//!
//! **Coordinates.** Every box ([`OcrWord`], [`OcrMatch`]) is in CSS pixels of the top page's
//! viewport, the units `getBoundingClientRect` and [`Tab::mouse_click`](crate::Tab::mouse_click)
//! use, never screen pixels. The capture is mapped back by its own size, so the boxes hold at
//! any device pixel ratio, browser zoom or window size (see [`crate::viewport`]).
//!
//! **What OCR gets wrong.** It reads pixels, so it can confuse look-alike characters (`O` and
//! `0`, `l`, `I` and `1`, `rn` and `m`). Good for finding something to click on a drawn
//! screen; not good enough on its own to prove a record number or a patient's name is right.
//! Read those from the DOM, the database or a document where there is one. Small or
//! low-contrast text reads worse: the screen is captured at twice its size by default
//! ([`OcrOptions::scale`]). Only what is on screen is read: an `ocr=` action scrolls its scope
//! element into view first, but text scrolled away inside a canvas is not there to find.
//!
//! **Language.** The engine uses the first language of the Windows user profile that has OCR
//! installed (Settings > Time & language > Language, the language's "Optical character
//! recognition" feature). Set `PNEUMATIC_OCR_LANG` (`en-US`, `de-DE`...) or
//! [`OcrOptions::language`] to choose one.
//!
//! **Speed on pages that keep changing.** The engine is loaded once and reused, an unchanged
//! capture is answered from the last reading, and only the areas that changed are read again
//! (see [`incremental`]), so a spinner or a clock elsewhere on screen costs a small read, not a
//! full one. An `ocr=` action acts on a word as soon as nothing has redrawn over it, or once it
//! has stayed put for 1.2 s while other things keep moving, so a page that never settles
//! cannot stall it. `PNEUMATIC_OCR_FAST=0` (or [`set_fast`]) goes back to a full read with a
//! fresh engine every time, for comparison.
//!
//! **Words the engine skips.** In a busy picture Windows' engine skips or garbles some words
//! it reads fine alone, heavy tight fonts such as Impact above all. When an `ocr=` selector or
//! [`Tab::ocr_find`](crate::Tab::ocr_find) does not find its text, each word-shaped blob of ink
//! is cut out, straightened, and read again (see [`rescue`]); a word counts only when that
//! reading matches the query. `PNEUMATIC_OCR_RESCUE=0` turns this off.
//!
//! **Tilted pictures.** When the engine finds the whole picture tilted it straightens it
//! before reading, and gives word boxes in the straightened picture; they are turned back
//! (see `unstraighten`), so a click lands on the word.

use std::fmt;

use anyhow::{Result, bail};

pub mod incremental;
pub use incremental::{OcrStats, fast, reset_stats, set_fast, stats};
#[doc(hidden)]
pub mod rescue;
use regex::Regex;
use serde::Serialize;

/// The OCR engine cannot run here: not Windows, no `ocr` feature, or no OCR language
/// installed. Retrying does not help, so waits stop at once.
#[derive(Debug, Clone)]
pub struct OcrUnavailable(pub String);

impl fmt::Display for OcrUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OcrUnavailable {}

/// How to read the screen.
#[derive(Debug, Clone)]
pub struct OcrOptions {
    /// Capture the screen this many times larger than CSS pixels before reading (on top of
    /// the display's own pixel ratio). 2 reads small text much better than 1; it is lowered
    /// when the picture would pass the engine's size limit.
    pub scale: f64,
    /// A language tag such as `en-US`; `None` takes `PNEUMATIC_OCR_LANG`, then the user
    /// profile's languages.
    pub language: Option<String>,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            scale: 2.0,
            language: None,
        }
    }
}

impl OcrOptions {
    pub(crate) fn language_tag(&self) -> Option<String> {
        self.language
            .clone()
            .or_else(|| std::env::var("PNEUMATIC_OCR_LANG").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

/// One word, with its box in CSS pixels of the top page's viewport (what
/// [`Tab::mouse_click`](crate::Tab::mouse_click) takes).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OcrWord {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// One line of text as the engine grouped it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub words: Vec<OcrWord>,
}

/// Everything read from one capture.
#[derive(Debug, Clone, Serialize, Default)]
pub struct OcrResult {
    pub lines: Vec<OcrLine>,
    /// the language the engine read with (`en-US`)
    pub language: String,
}

/// One read and a search in it ([`Tab::ocr_find_with`](crate::Tab::ocr_find_with)): what was
/// read, the words a second look added when the read missed the query (see [`rescue`]), and
/// the matches in both.
#[derive(Debug, Clone, Serialize, Default)]
pub struct OcrFound {
    pub read: OcrResult,
    pub rescued: Vec<OcrWord>,
    pub matches: Vec<OcrMatch>,
}

/// Where a query matched: the words it covers, joined, and their box.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OcrMatch {
    pub text: String,
    /// the whole line the match is on
    pub line: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl OcrMatch {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

/// What to look for, written the way the other locators write text: plain text is a
/// case-insensitive "contains", `"text"` is exact (whole words), `/re/flags` a regular
/// expression.
#[derive(Debug, Clone)]
pub enum OcrQuery {
    Contains(String),
    Exact(String),
    Regex(Regex),
}

impl OcrQuery {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        if s.is_empty() {
            bail!("`ocr=` needs the text to look for, as in `ocr=Save`");
        }
        if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
            let inner = unescape(&s[1..s.len() - 1]);
            let inner = collapse(&inner);
            if inner.is_empty() {
                bail!("`ocr=\"\"` has no text to look for");
            }
            return Ok(OcrQuery::Exact(inner));
        }
        if let Some(rest) = s.strip_prefix('/')
            && let Some(end) = rest.rfind('/')
        {
            let (pat, flags) = (&rest[..end], &rest[end + 1..]);
            if flags.chars().all(|c| "imsux".contains(c)) && !pat.is_empty() {
                // JavaScript-only flags (g, y, u...) mean nothing here; keep the ones Rust has
                let keep: String = flags.chars().filter(|c| "imsx".contains(*c)).collect();
                let full = if keep.is_empty() {
                    pat.to_string()
                } else {
                    format!("(?{keep}){pat}")
                };
                return Ok(OcrQuery::Regex(Regex::new(&full)?));
            }
        }
        Ok(OcrQuery::Contains(collapse(s).to_lowercase()))
    }

    pub fn describe(&self) -> String {
        match self {
            OcrQuery::Contains(s) => format!("containing {s:?}"),
            OcrQuery::Exact(s) => format!("{s:?}"),
            OcrQuery::Regex(r) => format!("matching /{}/", r.as_str()),
        }
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\'
            && let Some(n) = it.next()
        {
            out.push(n);
            continue;
        }
        out.push(c);
    }
    out
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl OcrResult {
    /// All the text, one line per line read.
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every match of `q`, in reading order. A match never spans two lines.
    pub fn find(&self, q: &OcrQuery) -> Vec<OcrMatch> {
        let mut out = Vec::new();
        for line in &self.lines {
            for (a, b) in find_in_line(&line.words, q) {
                out.push(span_match(line, a, b));
            }
        }
        out
    }

    /// The first `max_chars` of the text on one line, for failure messages.
    pub(crate) fn summary(&self, max_chars: usize) -> String {
        let all = self
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        if all.is_empty() {
            return "no text".into();
        }
        let mut s: String = all.chars().take(max_chars).collect();
        if s.len() < all.len() {
            s.push('…');
        }
        format!("{s:?}")
    }
}

fn span_match(line: &OcrLine, a: usize, b: usize) -> OcrMatch {
    let words = &line.words[a..b];
    let x0 = words.iter().map(|w| w.x).fold(f64::INFINITY, f64::min);
    let y0 = words.iter().map(|w| w.y).fold(f64::INFINITY, f64::min);
    let x1 = words
        .iter()
        .map(|w| w.x + w.width)
        .fold(f64::NEG_INFINITY, f64::max);
    let y1 = words
        .iter()
        .map(|w| w.y + w.height)
        .fold(f64::NEG_INFINITY, f64::max);
    OcrMatch {
        text: words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        line: line.text.clone(),
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

/// The words joined with single spaces, and each word's byte range in that string.
fn joined<'a>(words: impl Iterator<Item = &'a str>) -> (String, Vec<(usize, usize)>) {
    let mut s = String::new();
    let mut spans = Vec::new();
    for (i, w) in words.enumerate() {
        if i > 0 {
            s.push(' ');
        }
        let a = s.len();
        s.push_str(w);
        spans.push((a, s.len()));
    }
    (s, spans)
}

/// Word ranges `[a, b)` of the line that a match covers.
fn find_in_line(words: &[OcrWord], q: &OcrQuery) -> Vec<(usize, usize)> {
    let cover = |spans: &[(usize, usize)], ms: usize, me: usize| -> Option<(usize, usize)> {
        let a = spans.iter().position(|&(_, e)| e > ms)?;
        let b = spans.iter().rposition(|&(s, _)| s < me)? + 1;
        (a < b).then_some((a, b))
    };
    let mut out = Vec::new();
    match q {
        OcrQuery::Contains(needle) => {
            // lower-case word by word, so the spans fit the lowered string
            let lowered: Vec<String> = words.iter().map(|w| w.text.to_lowercase()).collect();
            let (s, spans) = joined(lowered.iter().map(String::as_str));
            let mut from = 0;
            while let Some(i) = s[from..].find(needle.as_str()) {
                let ms = from + i;
                let me = ms + needle.len();
                if let Some(r) = cover(&spans, ms, me) {
                    out.push(r);
                }
                from = me.max(ms + 1);
                while from < s.len() && !s.is_char_boundary(from) {
                    from += 1;
                }
                if from >= s.len() {
                    break;
                }
            }
        }
        OcrQuery::Exact(want) => {
            let n = want.split(' ').count();
            for a in 0..words.len().saturating_sub(n - 1) {
                let got = words[a..a + n]
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                if got == *want {
                    out.push((a, a + n));
                }
            }
        }
        OcrQuery::Regex(re) => {
            let (s, spans) = joined(words.iter().map(|w| w.text.as_str()));
            for m in re.find_iter(&s) {
                if m.start() == m.end() {
                    continue;
                }
                if let Some(r) = cover(&spans, m.start(), m.end()) {
                    out.push(r);
                }
            }
        }
    }
    out
}

/// Which way a target lies from its anchor (see [`OcrSelector`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// the closest one to the anchor, in any direction
    Near,
    /// its centre inside the anchor's box
    Inside,
    LeftOf,
    RightOf,
    Above,
    Below,
}

impl Relation {
    fn from_key(k: &str) -> Option<Self> {
        Some(match k.to_ascii_lowercase().replace('_', "-").as_str() {
            "near" => Relation::Near,
            "inside" | "in" => Relation::Inside,
            "left-of" | "leftof" => Relation::LeftOf,
            "right-of" | "rightof" => Relation::RightOf,
            "above" => Relation::Above,
            "below" => Relation::Below,
            _ => return None,
        })
    }

    pub fn key(&self) -> &'static str {
        match self {
            Relation::Near => "near",
            Relation::Inside => "inside",
            Relation::LeftOf => "left-of",
            Relation::RightOf => "right-of",
            Relation::Above => "above",
            Relation::Below => "below",
        }
    }
}

/// What an anchor is: more text read off the same capture (the default), an element on the
/// page (`css=...`), or a fixed area in viewport CSS pixels (`inside=x,y,width,height`).
#[derive(Debug, Clone)]
pub enum OcrAnchor {
    Text(OcrQuery),
    Element(String),
    Region([f64; 4]),
}

/// One `>> near=...` (or `inside=`, `left-of=`...) after an `ocr=` part.
#[derive(Debug, Clone)]
pub struct OcrFilter {
    pub relation: Relation,
    pub anchor: OcrAnchor,
    /// as written, for messages
    pub raw: String,
}

impl OcrFilter {
    fn parse(relation: Relation, value: &str, raw: &str) -> Result<Self> {
        let v = value.trim();
        if v.is_empty() {
            bail!("`{raw}` needs an anchor: text on screen, `css=SELECTOR` or (inside) x,y,w,h");
        }
        let anchor = if let Some(css) = v.strip_prefix("css=") {
            if css.trim().is_empty() {
                bail!("`{raw}`: `css=` needs a selector");
            }
            OcrAnchor::Element(css.trim().to_string())
        } else if let Some(r) = region(v) {
            if relation != Relation::Inside {
                bail!("`{raw}`: a region (x,y,width,height) only works with `inside=`");
            }
            if r[2] <= 0.0 || r[3] <= 0.0 {
                bail!("`{raw}`: the region needs a width and height above zero");
            }
            OcrAnchor::Region(r)
        } else {
            OcrAnchor::Text(OcrQuery::parse(v.strip_prefix("ocr=").unwrap_or(v))?)
        };
        Ok(Self {
            relation,
            anchor,
            raw: raw.to_string(),
        })
    }
}

fn region(s: &str) -> Option<[f64; 4]> {
    let n: Vec<f64> = s
        .split(',')
        .map(|p| p.trim().trim_end_matches("px").trim().parse::<f64>().ok())
        .collect::<Option<_>>()?;
    let r: [f64; 4] = n.try_into().ok()?;
    r.iter().all(|v| v.is_finite()).then_some(r)
}

/// Two candidates whose distances to their anchors differ by no more than this (CSS pixels,
/// plus [`TIE_SHARE`] of the nearer one) are equally good, so the selector is ambiguous.
pub(crate) const TIE_PX: f64 = 4.0;
pub(crate) const TIE_SHARE: f64 = 0.1;
/// How far past an anchor's edge a target may reach and still count as left of, above...
const EDGE_SLACK: f64 = 2.0;

/// A selector with an `ocr=` part: `[scope >>] ocr=text [>> near=ANCHOR ...] [>> within=PX]
/// [>> nth=N]`.
#[derive(Debug, Clone)]
pub(crate) struct OcrSelector {
    /// read only this element's area
    pub scope: Option<String>,
    pub query: OcrQuery,
    /// anchors, all of which a match must satisfy
    pub filters: Vec<OcrFilter>,
    /// the farthest (CSS pixels, edge to edge) a match may be from an anchor
    pub within: Option<f64>,
    pub nth: Option<i64>,
}

/// One match that passed every anchor, with how far it is from them (0 without anchors).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate<'a> {
    pub m: &'a OcrMatch,
    pub distance: f64,
}

/// What a selector resolved to on one capture.
#[derive(Debug)]
pub(crate) enum Pick<'a> {
    One(&'a OcrMatch),
    /// nothing to act on, and why
    Nothing(String),
    Ambiguous(OcrAmbiguous),
}

/// An `ocr=` selector matched more than one place equally well. The error lists every
/// candidate so the test can be given an anchor or `nth`; nothing is clicked.
#[derive(Debug, Clone)]
pub struct OcrAmbiguous {
    pub selector: String,
    pub anchored: bool,
    pub candidates: Vec<OcrMatch>,
    /// distance of each candidate to its anchors (CSS pixels), when there are anchors
    pub distances: Vec<f64>,
}

impl fmt::Display for OcrAmbiguous {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.anchored {
            write!(
                f,
                "`{}` matches {} places on screen that are equally close to their anchor, so \
                 nothing was clicked:",
                self.selector,
                self.candidates.len()
            )?;
        } else {
            write!(
                f,
                "`{}` matches {} places on screen, so nothing was clicked (it never guesses):",
                self.selector,
                self.candidates.len()
            )?;
        }
        for (i, m) in self.candidates.iter().enumerate().take(10) {
            write!(
                f,
                "\n  {}. {:?} at x={:.0} y={:.0} ({:.0}x{:.0} CSS px) on the line {:?}",
                i + 1,
                m.text,
                m.x,
                m.y,
                m.width,
                m.height,
                m.line
            )?;
            if let Some(d) = self.distances.get(i)
                && self.anchored
            {
                write!(f, ", {d:.0} px from the anchor")?;
            }
        }
        if self.candidates.len() > 10 {
            write!(f, "\n  ...and {} more", self.candidates.len() - 10)?;
        }
        write!(
            f,
            "\nSay which one: anchor it to text or an element next to it (`>> near=Billing`, \
             `>> right-of=Customer Name`, `>> inside=css=#orders`), match whole words \
             (`ocr=\"Save\"`), or pick by position (`>> nth=0`)."
        )
    }
}

impl std::error::Error for OcrAmbiguous {}

fn rect(m: &OcrMatch) -> [f64; 4] {
    [m.x, m.y, m.width, m.height]
}

/// Gap between two boxes, edge to edge (0 when they touch or overlap).
pub(crate) fn gap(a: [f64; 4], b: [f64; 4]) -> f64 {
    let dx = (b[0] - (a[0] + a[2])).max(a[0] - (b[0] + b[2])).max(0.0);
    let dy = (b[1] - (a[1] + a[3])).max(a[1] - (b[1] + b[3])).max(0.0);
    dx.hypot(dy)
}

/// Whether `a` and `b` are mostly the same place: an anchor that is the target itself (the
/// anchor text found the same words) cannot anchor it.
fn same_place(a: [f64; 4], b: [f64; 4]) -> bool {
    let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    if w <= 0.0 || h <= 0.0 {
        return false;
    }
    let small = (a[2] * a[3]).min(b[2] * b[3]).max(1e-9);
    w * h / small > 0.5
}

/// How far the target `t` is from the anchor `a` for `rel`, or `None` when it is not on that
/// side of it.
fn relate(rel: Relation, t: [f64; 4], a: [f64; 4]) -> Option<f64> {
    let (cx, cy) = (t[0] + t[2] / 2.0, t[1] + t[3] / 2.0);
    let ok = match rel {
        Relation::Near => true,
        Relation::Inside => {
            return (cx >= a[0] - EDGE_SLACK
                && cx <= a[0] + a[2] + EDGE_SLACK
                && cy >= a[1] - EDGE_SLACK
                && cy <= a[1] + a[3] + EDGE_SLACK)
                .then_some(0.0);
        }
        Relation::LeftOf => t[0] + t[2] <= a[0] + EDGE_SLACK,
        Relation::RightOf => t[0] >= a[0] + a[2] - EDGE_SLACK,
        Relation::Above => t[1] + t[3] <= a[1] + EDGE_SLACK,
        Relation::Below => t[1] >= a[1] + a[3] - EDGE_SLACK,
    };
    ok.then(|| gap(t, a))
}

/// Whether `selector` finds its target by reading the screen (has an `ocr=` part). Such a
/// target has no element behind it: waiting for it to be "attached" means waiting for the text
/// to be read on screen, which only an action (that scrolls it into view first) can be sure of.
pub fn is_ocr_selector(selector: &str) -> bool {
    OcrSelector::parse(selector).is_some()
}

impl OcrSelector {
    /// `None` when `selector` has no `ocr=` part (an ordinary selector).
    pub(crate) fn parse(selector: &str) -> Option<Result<Self>> {
        if !selector.contains("ocr=") {
            return None;
        }
        let parts = split_chain(selector);
        let at = parts.iter().position(|p| p.starts_with("ocr="))?;
        Some(Self::from_parts(&parts, at))
    }

    fn from_parts(parts: &[String], at: usize) -> Result<Self> {
        let query = OcrQuery::parse(&parts[at][4..])?;
        let mut nth = None;
        let mut within = None;
        let mut filters = Vec::new();
        for p in &parts[at + 1..] {
            let (k, v) = p.split_once('=').unwrap_or((p.as_str(), ""));
            if k == "nth" {
                match v.trim().parse::<i64>() {
                    Ok(n) if nth.is_none() => nth = Some(n),
                    _ => bail!("`{p}`: write `nth=N` once, with a whole number (-1 is the last)"),
                }
            } else if k == "within" {
                match v.trim().trim_end_matches("px").trim().parse::<f64>() {
                    Ok(d) if d >= 0.0 && d.is_finite() && within.is_none() => within = Some(d),
                    _ => bail!("`{p}`: write `within=PIXELS` once, like `within=80`"),
                }
            } else if let Some(rel) = Relation::from_key(k) {
                filters.push(OcrFilter::parse(rel, v, p)?);
            } else {
                bail!(
                    "`ocr=` reads the screen, so only these may follow it: `near=`, `inside=`, \
                     `left-of=`, `right-of=`, `above=`, `below=`, `within=` and `nth=` (got `{p}`)"
                );
            }
        }
        if within.is_some() && filters.is_empty() {
            bail!("`within=` needs an anchor to measure from, like `>> near=Billing >> within=80`");
        }
        let scope = (at > 0).then(|| parts[..at].join(" >> "));
        Ok(Self {
            scope,
            query,
            filters,
            within,
            nth,
        })
    }

    /// Every match that passes all the anchors, nearest first (reading order when there are
    /// no anchors, or for equal distances). `anchors[i]` holds the boxes of `filters[i]`'s
    /// anchor on this capture, in the same viewport CSS pixels as the matches.
    pub(crate) fn candidates<'a>(
        &self,
        matches: &'a [OcrMatch],
        anchors: &[Vec<[f64; 4]>],
    ) -> Vec<Candidate<'a>> {
        let mut out: Vec<Candidate<'a>> = Vec::new();
        'm: for m in matches {
            let t = rect(m);
            let mut total = 0.0;
            for (f, boxes) in self.filters.iter().zip(anchors) {
                let best = boxes
                    .iter()
                    .filter(|a| f.relation == Relation::Inside || !same_place(t, **a))
                    .filter_map(|a| relate(f.relation, t, *a))
                    .filter(|d| {
                        f.relation == Relation::Inside || self.within.is_none_or(|w| *d <= w)
                    })
                    .fold(None, |b: Option<f64>, d| Some(b.map_or(d, |b| b.min(d))));
                match best {
                    Some(d) => total += d,
                    None => continue 'm,
                }
            }
            out.push(Candidate { m, distance: total });
        }
        // stable: equal distances keep reading order
        out.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        out
    }

    /// The one match this selector means on one capture. Never a guess: with no `nth`, two
    /// candidates that are equally good (no anchors, or within [`TIE_PX`] of each other's
    /// distance) make it [`Pick::Ambiguous`].
    pub(crate) fn resolve<'a>(
        &self,
        selector: &str,
        matches: &'a [OcrMatch],
        anchors: &[Vec<[f64; 4]>],
    ) -> Pick<'a> {
        for (f, boxes) in self.filters.iter().zip(anchors) {
            if boxes.is_empty() {
                return Pick::Nothing(format!("the anchor `{}` is not on screen", f.raw));
            }
        }
        let c = self.candidates(matches, anchors);
        if let Some(n) = self.nth {
            let i = if n >= 0 {
                Some(n as usize)
            } else {
                c.len().checked_sub(n.unsigned_abs() as usize)
            };
            return match i.and_then(|i| c.get(i)) {
                Some(x) => Pick::One(x.m),
                None => Pick::Nothing(format!(
                    "{} on screen, so there is no nth={n}",
                    count(c.len(), &self.query, !self.filters.is_empty())
                )),
            };
        }
        match c.len() {
            0 if matches.is_empty() => Pick::Nothing(String::new()),
            0 => Pick::Nothing(format!(
                "{} on screen, but none is {}",
                count(matches.len(), &self.query, false),
                self.filters
                    .iter()
                    .map(|f| format!("`{}`", f.raw))
                    .collect::<Vec<_>>()
                    .join(" and ")
            )),
            1 => Pick::One(c[0].m),
            _ => {
                let anchored = !self.filters.is_empty();
                let tied: Vec<&Candidate> = if anchored {
                    let d0 = c[0].distance;
                    let limit = d0 + TIE_PX + TIE_SHARE * d0;
                    c.iter().take_while(|x| x.distance <= limit).collect()
                } else {
                    c.iter().collect()
                };
                if tied.len() == 1 {
                    return Pick::One(c[0].m);
                }
                Pick::Ambiguous(OcrAmbiguous {
                    selector: selector.to_string(),
                    anchored,
                    candidates: tied.iter().map(|x| x.m.clone()).collect(),
                    distances: tied.iter().map(|x| x.distance).collect(),
                })
            }
        }
    }
}

fn count(n: usize, q: &OcrQuery, anchored: bool) -> String {
    let what = if anchored { " next to the anchor" } else { "" };
    match n {
        0 => format!("no text {}{what}", q.describe()),
        1 => format!("1 match {}{what}", q.describe()),
        n => format!("{n} matches {}{what}", q.describe()),
    }
}

/// Split `a >> b` on top-level `>>`, not inside quotes, brackets or a `/regex/` (the same rule
/// as the page script's `splitChain`, plus regular expressions in `ocr=`).
fn split_chain(sel: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut in_re = false;
    let chars: Vec<char> = sel.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' && i + 1 < chars.len() {
                cur.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if in_re {
            cur.push(c);
            if c == '\\' && i + 1 < chars.len() {
                cur.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '/' {
                in_re = false;
            }
            i += 1;
            continue;
        }
        if c == '/' && takes_text(cur.trim_start()) {
            in_re = true;
            cur.push(c);
            i += 1;
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            '>' if depth == 0 && chars.get(i + 1) == Some(&'>') => {
                parts.push(cur.trim().to_string());
                cur.clear();
                i += 2;
                continue;
            }
            _ => {}
        }
        cur.push(c);
        i += 1;
    }
    parts.push(cur.trim().to_string());
    parts.retain(|p| !p.is_empty());
    parts
}

/// Whether a chain part written so far is `ocr=` or an anchor that takes text, so a `/` next
/// starts a regular expression (which may hold `>>`).
fn takes_text(cur: &str) -> bool {
    cur.strip_suffix('=')
        .is_some_and(|k| k == "ocr" || Relation::from_key(k).is_some())
}

/// `ocr=` selector for text drawn on screen, contains (case-insensitive).
pub fn by_ocr(text: &str) -> String {
    format!("ocr={}", text.trim())
}

/// `ocr="..."`: these exact words.
pub fn by_ocr_exact(text: &str) -> String {
    format!(
        "ocr=\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    )
}

/// Width and height of a PNG, from its header.
pub(crate) fn png_size(png: &[u8]) -> Result<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        bail!("the screenshot is not a PNG");
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    Ok((w, h))
}

/// The largest width or height the engine reads (the capture is scaled down to fit).
pub fn max_image_dimension() -> u32 {
    engine::max_image_dimension()
}

/// Fails with [`OcrUnavailable`] when the engine cannot run here (no capture, so cheap): no
/// Windows, no `ocr` feature, or no OCR language. `language` as in [`OcrOptions::language`].
pub fn check_available(language: Option<&str>) -> Result<()> {
    let tag = OcrOptions {
        language: language.map(String::from),
        ..OcrOptions::default()
    }
    .language_tag();
    engine::check(tag.as_deref())
}

/// Read a PNG. Boxes come back in the picture's pixels. Blocking: call it off the async
/// threads.
pub fn recognize_png(png: &[u8], language: Option<&str>) -> Result<OcrResult> {
    let t = std::time::Instant::now();
    let (w, h) = png_size(png)?;
    let r = if fast() {
        let img = crate::visual::Image::decode(png)?;
        let (px, w, h) = incremental::crop_bgra(
            &img,
            incremental::Rect {
                x: 0,
                y: 0,
                w: img.width,
                h: img.height,
            },
        );
        recognize_bgra(&px, w, h, language)?
    } else {
        engine::recognize_png(png, language)?
    };
    incremental::note_full(w as u64 * h as u64, t.elapsed());
    Ok(r)
}

/// Read a picture in any format Windows decodes (PNG, JPEG, TIFF including fax-coded, BMP),
/// scaled down first when it is larger than the engine reads (a 300 dpi page scan is).
/// Boxes come back in the scaled picture's pixels. Blocking.
pub fn recognize_image(bytes: &[u8], language: Option<&str>) -> Result<OcrResult> {
    engine::recognize_image(bytes, language)
}

/// Read raw pixels: `bgra` is `width * height` pixels of blue, green, red, alpha. Skips the
/// PNG decode on the engine's side. Boxes come back in the picture's pixels. Blocking.
pub fn recognize_bgra(
    bgra: &[u8],
    width: u32,
    height: u32,
    language: Option<&str>,
) -> Result<OcrResult> {
    if bgra.len() != width as usize * height as usize * 4 {
        bail!("{} bytes is not {width}x{height} BGRA pixels", bgra.len());
    }
    if width == 0 || height == 0 {
        return Ok(OcrResult::default());
    }
    engine::recognize_bgra(bgra, width, height, language)
}

/// Windows' engine straightens a picture it finds tilted before reading it, and gives every
/// word's box in the straightened picture: its `TextAngle` (degrees clockwise) says by how
/// much, about the picture's centre. On a screen of tilted buttons that put boxes up to ~45 px
/// off at the edges, so a click landed beside the word or on the next button. This turns a box
/// back into the picture as captured: its centre rotates back by `angle`, its size stays.
#[cfg_attr(not(all(windows, feature = "ocr")), allow(dead_code))]
pub(crate) fn unstraighten(
    (x, y, w, h): (f64, f64, f64, f64),
    angle_deg: f64,
    (img_w, img_h): (f64, f64),
) -> (f64, f64) {
    if angle_deg == 0.0 || !angle_deg.is_finite() {
        return (x, y);
    }
    let (s, c) = angle_deg.to_radians().sin_cos();
    let (ox, oy) = (img_w / 2.0, img_h / 2.0);
    let (dx, dy) = (x + w / 2.0 - ox, y + h / 2.0 - oy);
    // y points down, so this turns clockwise for a positive angle
    let (cx, cy) = (ox + dx * c - dy * s, oy + dx * s + dy * c);
    (cx - w / 2.0, cy - h / 2.0)
}

#[cfg(all(windows, feature = "ocr"))]
mod engine {
    use super::{OcrLine, OcrResult, OcrUnavailable, OcrWord};
    use anyhow::{Context as _, Result};
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, SoftwareBitmap,
    };
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    use windows::core::HSTRING;

    pub(super) fn max_image_dimension() -> u32 {
        OcrEngine::MaxImageDimension().unwrap_or(2600)
    }

    type Pool = Mutex<HashMap<Option<String>, Vec<OcrEngine>>>;

    fn pool() -> &'static Pool {
        static KEPT: OnceLock<Pool> = OnceLock::new();
        KEPT.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// An engine for `language`, this read's alone. One engine reads one picture at a time
    /// ("Another RecognizeAsync operation is already running"), so while [`super::fast`] is
    /// on, idle engines are kept in a pool (creating one loads the language's model) and a
    /// read that finds none idle makes another: two tabs, or the second look's threads, then
    /// read at once. With fast off, a new engine for every read.
    struct Lent {
        engine: Option<OcrEngine>,
        key: Option<Option<String>>,
    }

    impl std::ops::Deref for Lent {
        type Target = OcrEngine;
        fn deref(&self) -> &OcrEngine {
            self.engine.as_ref().expect("lent engine")
        }
    }

    impl Drop for Lent {
        fn drop(&mut self) {
            if let (Some(e), Some(key)) = (self.engine.take(), self.key.take()) {
                pool()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .entry(key)
                    .or_default()
                    .push(e);
            }
        }
    }

    fn engine(language: Option<&str>) -> Result<Lent> {
        if !super::fast() {
            return Ok(Lent {
                engine: Some(create(language)?),
                key: None,
            });
        }
        let key = language.map(String::from);
        let idle = pool()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(&key)
            .and_then(Vec::pop);
        let e = match idle {
            Some(e) => e,
            None => create(language)?,
        };
        Ok(Lent {
            engine: Some(e),
            key: Some(key),
        })
    }

    fn create(language: Option<&str>) -> Result<OcrEngine> {
        match language {
            Some(tag) => {
                let lang = Language::CreateLanguage(&HSTRING::from(tag))
                    .with_context(|| format!("`{tag}` is not a language tag"))?;
                if !OcrEngine::IsLanguageSupported(&lang).unwrap_or(false) {
                    return Err(OcrUnavailable(format!(
                        "Windows has no OCR for `{tag}`: add the language's \"Optical character \
                         recognition\" feature (Settings > Time & language > Language), or set \
                         PNEUMATIC_OCR_LANG to one that has it"
                    ))
                    .into());
                }
                OcrEngine::TryCreateFromLanguage(&lang).map_err(|e| {
                    OcrUnavailable(format!("OCR for `{tag}` did not start: {e}")).into()
                })
            }
            None => OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
                OcrUnavailable(
                    "none of this Windows user's languages has OCR installed: add a language's \
                     \"Optical character recognition\" feature, or set PNEUMATIC_OCR_LANG"
                        .into(),
                )
                .into()
            }),
        }
    }

    pub(super) fn check(language: Option<&str>) -> Result<()> {
        engine(language).map(|_| ())
    }

    pub(super) fn recognize_png(png: &[u8], language: Option<&str>) -> Result<OcrResult> {
        let engine = engine(language)?;
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(png)?;
        writer.StoreAsync()?.join()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
        let bitmap = decoder.GetSoftwareBitmapAsync()?.join()?;
        read(&engine, &bitmap)
    }

    pub(super) fn recognize_image(bytes: &[u8], language: Option<&str>) -> Result<OcrResult> {
        use windows::Graphics::Imaging::{
            BitmapInterpolationMode, BitmapTransform, ColorManagementMode, ExifOrientationMode,
        };
        let engine = engine(language)?;
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(bytes)?;
        writer.StoreAsync()?.join()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
        let (w, h) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
        let max = max_image_dimension().max(1);
        let scale = (max as f64 / w.max(h).max(1) as f64).min(1.0);
        let transform = BitmapTransform::new()?;
        if scale < 1.0 {
            transform.SetScaledWidth(((w as f64 * scale).floor() as u32).max(1))?;
            transform.SetScaledHeight(((h as f64 * scale).floor() as u32).max(1))?;
            transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
        }
        let bitmap = decoder
            .GetSoftwareBitmapTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Premultiplied,
                &transform,
                ExifOrientationMode::RespectExifOrientation,
                ColorManagementMode::DoNotColorManage,
            )?
            .join()?;
        read(&engine, &bitmap)
    }

    pub(super) fn recognize_bgra(
        bgra: &[u8],
        width: u32,
        height: u32,
        language: Option<&str>,
    ) -> Result<OcrResult> {
        let engine = engine(language)?;
        let writer = DataWriter::new()?;
        writer.WriteBytes(bgra)?;
        let buffer = writer.DetachBuffer()?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
            BitmapAlphaMode::Premultiplied,
        )?;
        read(&engine, &bitmap)
    }

    fn read(engine: &OcrEngine, bitmap: &SoftwareBitmap) -> Result<OcrResult> {
        let read = engine.RecognizeAsync(bitmap)?.join()?;
        // null when the engine kept the picture as it was
        let angle = read
            .TextAngle()
            .ok()
            .and_then(|a| a.Value().ok())
            .unwrap_or(0.0);
        let size = (bitmap.PixelWidth()? as f64, bitmap.PixelHeight()? as f64);
        let mut lines = Vec::new();
        for line in read.Lines()? {
            let mut words = Vec::new();
            for w in line.Words()? {
                let r = w.BoundingRect()?;
                let (width, height) = (r.Width as f64, r.Height as f64);
                let (x, y) =
                    super::unstraighten((r.X as f64, r.Y as f64, width, height), angle, size);
                words.push(OcrWord {
                    text: w.Text()?.to_string(),
                    x,
                    y,
                    width,
                    height,
                });
            }
            if !words.is_empty() {
                lines.push(OcrLine {
                    text: line.Text()?.to_string(),
                    words,
                });
            }
        }
        let language = engine
            .RecognizerLanguage()
            .and_then(|l| l.LanguageTag())
            .map(|t| t.to_string())
            .unwrap_or_default();
        Ok(OcrResult { lines, language })
    }
}

#[cfg(not(all(windows, feature = "ocr")))]
mod engine {
    use super::{OcrResult, OcrUnavailable};
    use anyhow::Result;

    pub(super) fn max_image_dimension() -> u32 {
        2600
    }

    pub(super) fn recognize_png(_png: &[u8], language: Option<&str>) -> Result<OcrResult> {
        check(language).map(|_| OcrResult::default())
    }

    pub(super) fn recognize_bgra(
        _: &[u8],
        _: u32,
        _: u32,
        language: Option<&str>,
    ) -> Result<OcrResult> {
        check(language).map(|_| OcrResult::default())
    }

    pub(super) fn recognize_image(_: &[u8], language: Option<&str>) -> Result<OcrResult> {
        check(language).map(|_| OcrResult::default())
    }

    pub(super) fn check(_language: Option<&str>) -> Result<()> {
        Err(OcrUnavailable(if cfg!(windows) {
            "OCR is off in this build: build Pneumatic with the `ocr` feature".into()
        } else {
            "OCR reads the screen with Windows' own engine (Windows.Media.Ocr), so it runs on \
             Windows only"
                .into()
        })
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unstraighten_turns_boxes_back_about_the_centre() {
        let img = (200.0, 100.0);
        // no angle (the engine kept the picture as it was): untouched
        assert_eq!(
            unstraighten((145.0, 45.0, 10.0, 10.0), 0.0, img),
            (145.0, 45.0)
        );
        // 90° clockwise, y down: a box right of the centre comes back below it, same size
        let (x, y) = unstraighten((145.0, 45.0, 10.0, 10.0), 90.0, img);
        assert!(
            (x - 95.0).abs() < 1e-9 && (y - 95.0).abs() < 1e-9,
            "{x},{y}"
        );
        // the centre itself never moves
        let (x, y) = unstraighten((90.0, 40.0, 20.0, 20.0), 7.5, img);
        assert!((x - 90.0).abs() < 1e-9 && (y - 40.0).abs() < 1e-9);
        // turning back and forth again gives the box it started from
        let (x1, y1) = unstraighten((20.0, 70.0, 30.0, 12.0), -6.0, img);
        let (x2, y2) = unstraighten((x1, y1, 30.0, 12.0), 6.0, img);
        assert!((x2 - 20.0).abs() < 1e-9 && (y2 - 70.0).abs() < 1e-9);
    }

    fn line(words: &[(&str, f64)]) -> OcrLine {
        // each word 10 px high on y = 100, at the given x, 8 px per character
        let words: Vec<OcrWord> = words
            .iter()
            .map(|(t, x)| OcrWord {
                text: t.to_string(),
                x: *x,
                y: 100.0,
                width: t.len() as f64 * 8.0,
                height: 10.0,
            })
            .collect();
        OcrLine {
            text: words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            words,
        }
    }

    fn read() -> OcrResult {
        OcrResult {
            lines: vec![
                line(&[
                    ("Bed", 0.0),
                    ("12", 40.0),
                    ("Discharge", 80.0),
                    ("patient", 170.0),
                ]),
                line(&[("Bed", 0.0), ("14", 40.0), ("Saved", 80.0)]),
            ],
            language: "en-US".into(),
        }
    }

    #[test]
    fn contains_ignores_case_and_spans_words() {
        let r = read();
        let m = r.find(&OcrQuery::parse("discharge PATIENT").unwrap());
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].text, "Discharge patient");
        assert_eq!(m[0].x, 80.0);
        assert_eq!(m[0].width, 170.0 + 7.0 * 8.0 - 80.0);
        assert_eq!(m[0].line, "Bed 12 Discharge patient");
        // part of a word matches the whole word
        let m = r.find(&OcrQuery::parse("Save").unwrap());
        assert_eq!(m[0].text, "Saved");
        // in reading order
        let m = r.find(&OcrQuery::parse("bed").unwrap());
        assert_eq!(m.len(), 2);
        assert_eq!(m[1].line, "Bed 14 Saved");
    }

    #[test]
    fn exact_needs_whole_words_and_case() {
        let r = read();
        assert!(r.find(&OcrQuery::parse("\"Save\"").unwrap()).is_empty());
        assert!(r.find(&OcrQuery::parse("\"saved\"").unwrap()).is_empty());
        let m = r.find(&OcrQuery::parse("\"Bed  12\"").unwrap());
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].text, "Bed 12");
    }

    #[test]
    fn regex_matches_within_a_line() {
        let r = read();
        let m = r.find(&OcrQuery::parse(r"/bed \d+/i").unwrap());
        assert_eq!(
            m.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            ["Bed 12", "Bed 14"]
        );
        assert!(r.find(&OcrQuery::parse("/12 Saved/").unwrap()).is_empty());
    }

    #[test]
    fn tells_ocr_selectors_apart() {
        assert!(is_ocr_selector("ocr=Save"));
        assert!(is_ocr_selector("#stage >> ocr=/\\bClose\\b/i >> nth=1"));
        assert!(!is_ocr_selector("#stage"));
        assert!(!is_ocr_selector("role=button[name=\"Save\"]"));
    }

    #[test]
    fn parses_selectors() {
        assert!(OcrSelector::parse("#save").is_none());
        assert!(OcrSelector::parse("text=ocr= is fine").is_none());
        let s = OcrSelector::parse("ocr=Save").unwrap().unwrap();
        assert!(s.scope.is_none());
        assert!(s.nth.is_none());
        let s = OcrSelector::parse("#board >> .grid >> ocr=/Bed \\d+ >> x/ >> nth=-1")
            .unwrap()
            .unwrap();
        assert_eq!(s.scope.as_deref(), Some("#board >> .grid"));
        assert_eq!(s.nth, Some(-1));
        match &s.query {
            OcrQuery::Regex(r) => assert_eq!(r.as_str(), r"Bed \d+ >> x"),
            q => panic!("{q:?}"),
        }
        let s = OcrSelector::parse("[data-x=\"a>>b\"] >> ocr=\"Say \\\"hi\\\"\"")
            .unwrap()
            .unwrap();
        assert_eq!(s.scope.as_deref(), Some("[data-x=\"a>>b\"]"));
        match &s.query {
            OcrQuery::Exact(e) => assert_eq!(e, "Say \"hi\""),
            q => panic!("{q:?}"),
        }
        assert!(OcrSelector::parse("ocr=Save >> .x").unwrap().is_err());
        assert!(OcrSelector::parse("ocr=").unwrap().is_err());
        assert_eq!(by_ocr_exact("Say \"hi\""), r#"ocr="Say \"hi\"""#);
    }

    #[test]
    fn picks_nth() {
        let r = read();
        let all = r.find(&OcrQuery::parse("bed").unwrap());
        let sel = |s: &str| OcrSelector::parse(s).unwrap().unwrap();
        let one = |s: &str| match sel(s).resolve(s, &all, &[]) {
            Pick::One(m) => Some(m.line.clone()),
            _ => None,
        };
        assert_eq!(one("ocr=bed >> nth=0").unwrap(), "Bed 12 Discharge patient");
        assert_eq!(one("ocr=bed >> nth=1").unwrap(), "Bed 14 Saved");
        assert_eq!(one("ocr=bed >> nth=-1").unwrap(), "Bed 14 Saved");
        assert!(one("ocr=bed >> nth=2").is_none());
        assert!(one("ocr=bed >> nth=-3").is_none());
    }

    /// A word box at (x, y), 8 px per character and 10 px high.
    fn at(text: &str, x: f64, y: f64) -> OcrMatch {
        OcrMatch {
            text: text.into(),
            line: text.into(),
            x,
            y,
            width: text.len() as f64 * 8.0,
            height: 10.0,
        }
    }

    fn boxes(ms: &[OcrMatch]) -> Vec<[f64; 4]> {
        ms.iter().map(rect).collect()
    }

    #[test]
    fn two_matches_and_no_anchor_is_an_error_not_a_guess() {
        let saves = [at("Save", 100.0, 100.0), at("Save", 500.0, 100.0)];
        let s = "ocr=Save";
        match OcrSelector::parse(s)
            .unwrap()
            .unwrap()
            .resolve(s, &saves, &[])
        {
            Pick::Ambiguous(a) => {
                assert_eq!(a.candidates.len(), 2);
                let msg = a.to_string();
                assert!(msg.contains("2 places"), "{msg}");
                assert!(msg.contains("x=100") && msg.contains("x=500"), "{msg}");
                assert!(msg.contains("near="), "{msg}");
            }
            p => panic!("{p:?}"),
        }
        // one match is no question
        match OcrSelector::parse(s)
            .unwrap()
            .unwrap()
            .resolve(s, &saves[..1], &[])
        {
            Pick::One(m) => assert_eq!(m.x, 100.0),
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn near_takes_the_copy_closest_to_its_anchor() {
        // two Save buttons, each with a caption under it
        let saves = [at("Save", 100.0, 100.0), at("Save", 500.0, 100.0)];
        let billing = [at("Billing", 96.0, 114.0)];
        let shipping = [at("Shipping", 492.0, 114.0)];
        let s = "ocr=Save >> near=Billing";
        let sel = OcrSelector::parse(s).unwrap().unwrap();
        match sel.resolve(s, &saves, &[boxes(&billing)]) {
            Pick::One(m) => assert_eq!(m.x, 100.0),
            p => panic!("{p:?}"),
        }
        match sel.resolve(s, &saves, &[boxes(&shipping)]) {
            Pick::One(m) => assert_eq!(m.x, 500.0),
            p => panic!("{p:?}"),
        }
        // the anchor missing from the screen says so
        match sel.resolve(s, &saves, &[vec![]]) {
            Pick::Nothing(why) => assert!(why.contains("near=Billing"), "{why}"),
            p => panic!("{p:?}"),
        }
        // an anchor halfway between them cannot choose
        let middle = [at("Billing", 290.0, 100.0)];
        match sel.resolve(s, &saves, &[boxes(&middle)]) {
            Pick::Ambiguous(a) => {
                assert!(a.anchored);
                assert!(a.to_string().contains("equally close"), "{a}");
            }
            p => panic!("{p:?}"),
        }
        // within= drops a target too far from its anchor
        let s = "ocr=Save >> near=Billing >> within=20";
        let sel = OcrSelector::parse(s).unwrap().unwrap();
        let far = [at("Billing", 100.0, 300.0)];
        assert!(matches!(
            sel.resolve(s, &saves, &[boxes(&far)]),
            Pick::Nothing(_)
        ));
    }

    #[test]
    fn directions_follow_the_anchor() {
        // a form row: [Customer Name] [Save]   and lower down   [Save] [Cancel]
        let saves = [at("Save", 200.0, 100.0), at("Save", 100.0, 300.0)];
        let label = [at("Customer Name", 0.0, 100.0)];
        let cancel = [at("Cancel", 160.0, 300.0)];
        let check = |s: &str, anchors: &[Vec<[f64; 4]>], want: f64| match OcrSelector::parse(s)
            .unwrap()
            .unwrap()
            .resolve(s, &saves, anchors)
        {
            Pick::One(m) => assert_eq!(m.y, want, "{s}"),
            p => panic!("{s}: {p:?}"),
        };
        check(
            "ocr=Save >> right-of=Customer Name",
            &[boxes(&label)],
            100.0,
        );
        check("ocr=Save >> left-of=Cancel", &[boxes(&cancel)], 300.0);
        check("ocr=Save >> below=Customer Name", &[boxes(&label)], 300.0);
        check("ocr=Save >> above=Cancel", &[boxes(&cancel)], 100.0);
        // inside a region (an element's box or x,y,w,h)
        check(
            "ocr=Save >> inside=0,250,400,100",
            &[vec![[0.0, 250.0, 400.0, 100.0]]],
            300.0,
        );
        // two anchors at once
        check(
            "ocr=Save >> below=Customer Name >> left-of=Cancel",
            &[boxes(&label), boxes(&cancel)],
            300.0,
        );
        // nothing to the left of the label
        let s = "ocr=Save >> left-of=Customer Name";
        match OcrSelector::parse(s)
            .unwrap()
            .unwrap()
            .resolve(s, &saves, &[boxes(&label)])
        {
            Pick::Nothing(why) => assert!(why.contains("none is"), "{why}"),
            p => panic!("{p:?}"),
        }
        // two inside the same region: ambiguous
        let s = "ocr=Save >> inside=0,0,1000,1000";
        assert!(matches!(
            OcrSelector::parse(s).unwrap().unwrap().resolve(
                s,
                &saves,
                &[vec![[0.0, 0.0, 1000.0, 1000.0]]]
            ),
            Pick::Ambiguous(_)
        ));
    }

    #[test]
    fn a_target_never_anchors_itself() {
        // `near=Save` on the word Save: the other copy is the anchor, not itself
        let saves = [at("Save", 100.0, 100.0), at("Save", 130.0, 400.0)];
        let anchor = [at("Save changes", 100.0, 100.0), at("Notes", 130.0, 380.0)];
        let s = "ocr=\"Save\" >> near=Notes";
        match OcrSelector::parse(s)
            .unwrap()
            .unwrap()
            .resolve(s, &saves, &[boxes(&anchor[1..])])
        {
            Pick::One(m) => assert_eq!(m.y, 400.0),
            p => panic!("{p:?}"),
        }
        let s = "ocr=Save >> near=Save changes";
        let sel = OcrSelector::parse(s).unwrap().unwrap();
        let c = sel.candidates(&saves, &[boxes(&anchor[..1])]);
        // the first Save is inside "Save changes", so only the second is measured
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].m.y, 400.0);
    }

    #[test]
    fn parses_anchors() {
        let p = |s: &str| OcrSelector::parse(s).unwrap();
        let s = p("#form >> ocr=Save >> near=/Customer\\s+Name/i >> within=80px >> nth=0").unwrap();
        assert_eq!(s.scope.as_deref(), Some("#form"));
        assert_eq!(s.within, Some(80.0));
        assert_eq!(s.nth, Some(0));
        assert_eq!(s.filters[0].relation, Relation::Near);
        assert!(matches!(
            &s.filters[0].anchor,
            OcrAnchor::Text(OcrQuery::Regex(_))
        ));
        let s = p("ocr=Save >> inside=css=#orders .panel >> right_of=\"Name\"").unwrap();
        assert!(matches!(&s.filters[0].anchor, OcrAnchor::Element(e) if e == "#orders .panel"));
        assert!(matches!(&s.filters[1].anchor, OcrAnchor::Text(OcrQuery::Exact(e)) if e == "Name"));
        let s = p("ocr=Save >> inside=10, 20, 300px, 40").unwrap();
        assert!(matches!(
            s.filters[0].anchor,
            OcrAnchor::Region([10.0, 20.0, 300.0, 40.0])
        ));
        // a regular expression anchor may hold `>>`
        let s = p("ocr=Go >> above=/a >> b/").unwrap();
        assert!(
            matches!(&s.filters[0].anchor, OcrAnchor::Text(OcrQuery::Regex(r)) if r.as_str() == "a >> b")
        );
        for bad in [
            "ocr=Save >> near=",
            "ocr=Save >> near=1,2,3,4",
            "ocr=Save >> inside=0,0,0,10",
            "ocr=Save >> within=40",
            "ocr=Save >> near=x >> within=-1",
            "ocr=Save >> nth=1 >> nth=2",
            "ocr=Save >> beside=Name",
            "ocr=Save >> inside=css=",
        ] {
            assert!(p(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_png_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(png_size(&png).unwrap(), (640, 480));
        assert!(png_size(b"GIF89a").is_err());
    }
}
