//! Reading the screen for [`Tab`]: [`Tab::ocr`], and the waits behind `ocr=` selectors (see
//! [`crate::ocr`]).

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use chromiumoxide::cdp::browser_protocol::page::{CaptureScreenshotFormat, Viewport};
use chromiumoxide::page::ScreenshotParams;
use serde_json::{Value, json};

use super::{POLL_MS, Tab};
use crate::frames::Reach;
use crate::mouse::Position;
use crate::ocr::{
    OcrAnchor, OcrFound, OcrLine, OcrMatch, OcrOptions, OcrQuery, OcrResult, OcrSelector,
    OcrUnavailable, Pick, fast, incremental, max_image_dimension, png_size, recognize_bgra,
    recognize_png, rescue,
};

/// Two reads whose boxes differ by no more than this (CSS pixels) count as the same place.
const STILL_PX: f64 = 2.0;
/// With fast reading on: a word seen this long without its centre moving more than
/// [`SETTLE_PX`] is acted on even if something keeps redrawing over it, so a page that never
/// settles (a spinner, a ticking clock, an animation behind the text) cannot stall the wait.
const SETTLE_AFTER: Duration = Duration::from_millis(1200);
const SETTLE_PX: f64 = 12.0;
/// Waits between reads with fast reading on: reads are cheaper, so look sooner.
const FAST_POLL_MS: [u64; 5] = [0, 30, 60, 100, 150];
/// An `ocr=` selector that stays ambiguous this long (over two reads or more) fails at once
/// with the list of candidates, rather than waiting out the timeout. The pause lets a page
/// that briefly shows two copies (one fading out) settle first.
const AMBIGUOUS_AFTER: Duration = Duration::from_millis(500);

/// One read of the screen: the text, and (fast reading only) the areas that changed since the
/// last capture of the same area, in viewport CSS pixels as `[x, y, width, height]`. `None`
/// when nothing is known (no earlier capture, or fast reading off).
pub(crate) struct OcrCapture {
    pub read: OcrResult,
    pub changed: Option<Vec<[f64; 4]>>,
    pub shot: Shot,
}

/// The picture a read came from, kept for a second look: the PNG, where its top left is in
/// viewport CSS pixels, its pixels per CSS pixel, and the language it was read in.
#[derive(Clone)]
pub(crate) struct Shot {
    png: std::sync::Arc<Vec<u8>>,
    origin: (f64, f64),
    k: f64,
    language: Option<String>,
}

impl Shot {
    /// Tells captures apart, so a second look on an unchanged screen is not done twice.
    fn id(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.png.hash(&mut h);
        h.finish()
    }

    /// A second look for `wanted` when the read did not find it (see
    /// [`crate::ocr::rescue`]): the words it found, in viewport CSS pixels.
    async fn rescue(&self, wanted: &OcrQuery) -> Result<Vec<crate::ocr::OcrWord>> {
        let (me, q) = (self.clone(), wanted.clone());
        tokio::task::spawn_blocking(move || {
            let img = crate::visual::Image::decode(&me.png)?;
            let g = rescue::Grey::from_rgba(&img.rgba, img.width as usize, img.height as usize);
            let lang = me.language.as_deref();
            let engine = |px: &[u8], w: u32, h: u32| recognize_bgra(px, w, h, lang);
            let mut words = rescue::rescue_parallel(&g, me.k, &q, &engine, rescue::threads())?;
            for w in &mut words {
                w.x = me.origin.0 + w.x / me.k;
                w.y = me.origin.1 + w.y / me.k;
                w.width /= me.k;
                w.height /= me.k;
            }
            Ok(words)
        })
        .await
        .map_err(|e| anyhow!("the OCR engine stopped: {e}"))?
    }
}

/// The capture's words plus what a second look found, on a line of their own.
fn with_rescued(read: &OcrResult, extra: &[crate::ocr::OcrWord]) -> OcrResult {
    let mut r = read.clone();
    for w in extra {
        r.lines.push(OcrLine {
            text: w.text.clone(),
            words: vec![w.clone()],
        });
    }
    r
}

fn overlaps(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// Whether the word box `b` was untouched between the last two captures.
pub(crate) fn untouched(b: [f64; 4], changed: &Option<Vec<[f64; 4]>>) -> bool {
    let grown = [
        b[0] - STILL_PX,
        b[1] - STILL_PX,
        b[2] + 2.0 * STILL_PX,
        b[3] + 2.0 * STILL_PX,
    ];
    changed
        .as_ref()
        .is_some_and(|c| !c.iter().any(|r| overlaps(*r, grown)))
}

impl Tab {
    /// Read the text on screen: the whole viewport, or only `scope`'s area (scrolled into
    /// view first). Boxes are in viewport CSS pixels, ready for [`Tab::mouse_click`]. Windows
    /// only (see [`crate::ocr`]).
    pub async fn ocr(&self, scope: Option<&str>) -> Result<OcrResult> {
        self.ocr_with(scope, &OcrOptions::default()).await
    }

    /// [`Tab::ocr`] with a capture scale or language of its own.
    pub async fn ocr_with(&self, scope: Option<&str>, opts: &OcrOptions) -> Result<OcrResult> {
        let target = scope.unwrap_or("the viewport");
        self.traced("ocr", target, "", async move {
            if let Some(s) = scope {
                self.wait_internal(s, "visible", true).await?;
            }
            self.ocr_read(scope, true, opts)
                .await?
                .ok_or_else(|| anyhow!("`{target}` has no area on screen to read"))
        })
        .await
    }

    /// Find `query` on screen: [`Tab::ocr`] then [`OcrResult::find`], with a second look word
    /// by word when the read misses it (see [`crate::ocr::rescue`]; `PNEUMATIC_OCR_RESCUE=0`
    /// turns that off). Boxes are in viewport CSS pixels, ready for [`Tab::mouse_click`].
    pub async fn ocr_find(&self, scope: Option<&str>, query: &OcrQuery) -> Result<Vec<OcrMatch>> {
        Ok(self
            .ocr_find_with(scope, query, &OcrOptions::default())
            .await?
            .matches)
    }

    /// [`Tab::ocr_find`] with a capture scale or language of its own, also giving the read
    /// and the words the second look added, so a caller can show both.
    pub async fn ocr_find_with(
        &self,
        scope: Option<&str>,
        query: &OcrQuery,
        opts: &OcrOptions,
    ) -> Result<OcrFound> {
        let target = scope.unwrap_or("the viewport");
        self.traced("ocr", target, "", async move {
            if let Some(s) = scope {
                self.wait_internal(s, "visible", true).await?;
            }
            let cap = self
                .ocr_capture(scope, true, opts)
                .await?
                .ok_or_else(|| anyhow!("`{target}` has no area on screen to read"))?;
            let matches = cap.read.find(query);
            if !matches.is_empty() || !rescue::enabled() {
                return Ok(OcrFound {
                    read: cap.read,
                    rescued: Vec::new(),
                    matches,
                });
            }
            let rescued = cap.shot.rescue(query).await?;
            let matches = with_rescued(&cap.read, &rescued).find(query);
            Ok(OcrFound {
                read: cap.read,
                rescued,
                matches,
            })
        })
        .await
    }

    /// Capture the viewport, or the part of it `scope` covers, and read it. `None` when the
    /// scope element is not on the page or not on screen.
    pub(crate) async fn ocr_read(
        &self,
        scope: Option<&str>,
        scroll: bool,
        opts: &OcrOptions,
    ) -> Result<Option<OcrResult>> {
        Ok(self.ocr_capture(scope, scroll, opts).await?.map(|c| c.read))
    }

    /// [`Tab::ocr_read`], also saying what changed since the last capture of the same area.
    pub(crate) async fn ocr_capture(
        &self,
        scope: Option<&str>,
        scroll: bool,
        opts: &OcrOptions,
    ) -> Result<Option<OcrCapture>> {
        let mut area = None;
        if let Some(scope) = scope {
            // scrolled only when not wholly in view, so polling does not jiggle the page
            let bring = if scroll {
                "const q = e.getBoundingClientRect(); \
                 if (q.top < 0 || q.left < 0 || q.bottom > innerHeight || q.right > innerWidth) \
                 e.scrollIntoView({block: 'center', inline: 'center'});"
            } else {
                ""
            };
            let reach = Reach {
                scroll,
                place: true,
                ..Reach::default()
            };
            let r = self
                .pneumatic_sel(scope, reach, |s| {
                    format!(
                        "(e => {{ if (!e) return {{ok: false}}; {bring} \
                         const r = e.getBoundingClientRect(), o = L.frameOffset(e); \
                         return {{ok: true, x: r.left + o.x, y: r.top + o.y, \
                         box: {{x: r.left + o.x, y: r.top + o.y, width: r.width, height: r.height}}}}; }})\
                         (L.queryAll({s}).find(L.isVisible))"
                    )
                })
                .await?;
            if let Some(e) = r.get("error").and_then(Value::as_str) {
                bail!("{e}");
            }
            if r.get("ok").and_then(Value::as_bool) != Some(true) {
                return Ok(None);
            }
            let f = |k: &str| r["box"][k].as_f64().unwrap_or(0.0);
            area = Some((f("x"), f("y"), f("width"), f("height")));
        }
        // read after any scrolling above
        let view = self
            .eval("[scrollX, scrollY, innerWidth, innerHeight, devicePixelRatio]")
            .await?;
        let n = |i: usize| view[i].as_f64().unwrap_or(0.0);
        let (sx, sy, vw, vh) = (n(0), n(1), n(2), n(3));
        let dpr = if n(4) > 0.0 { n(4) } else { 1.0 };
        let (mut x0, mut y0, mut x1, mut y1) = (0.0, 0.0, vw, vh);
        if let Some((x, y, w, h)) = area {
            x0 = x.max(0.0);
            y0 = y.max(0.0);
            x1 = (x + w).min(vw);
            y1 = (y + h).min(vh);
        }
        let (w, h) = (x1 - x0, y1 - y0);
        if w < 1.0 || h < 1.0 {
            return Ok(None);
        }
        // the engine refuses pictures past its limit: capture smaller rather than fail
        let fit = (max_image_dimension() as f64 - 2.0) / (w.max(h) * dpr);
        let scale = opts.scale.clamp(0.25, 4.0).min(fit);
        let clip = Viewport {
            x: x0 + sx,
            y: y0 + sy,
            width: w,
            height: h,
            scale,
        };
        let p = ScreenshotParams::builder()
            .format(CaptureScreenshotFormat::Png)
            .clip(clip)
            .build();
        // shared with the reader thread and kept for a second look
        let png = std::sync::Arc::new(self.page.screenshot(p).await?);
        let (iw, _) = png_size(&png)?;
        let k = iw as f64 / w;
        let lang = opts.language_tag();
        let (mut read, changed) = if fast() {
            let tab = self.target_id();
            let key = format!(
                "{:.1},{:.1},{:.1},{:.1},{scale:.4},{}",
                x0 + sx,
                y0 + sy,
                w,
                h,
                lang.as_deref().unwrap_or("")
            );
            let last = incremental::kept(&tab);
            let (png, lang) = (png.clone(), lang.clone());
            let (r, kept) = tokio::task::spawn_blocking(move || {
                let mut engine =
                    |px: &[u8], cw: u32, ch: u32| recognize_bgra(px, cw, ch, lang.as_deref());
                incremental::read(last.as_ref(), &key, &png, &mut engine)
            })
            .await
            .map_err(|e| anyhow!("the OCR engine stopped: {e}"))??;
            incremental::keep(&tab, kept);
            let changed = r.changed.map(|c| {
                c.iter()
                    .map(|q| {
                        [
                            x0 + q.x as f64 / k,
                            y0 + q.y as f64 / k,
                            q.w as f64 / k,
                            q.h as f64 / k,
                        ]
                    })
                    .collect()
            });
            (r.reading, changed)
        } else {
            let (png, lang) = (png.clone(), lang.clone());
            let r = tokio::task::spawn_blocking(move || recognize_png(&png, lang.as_deref()))
                .await
                .map_err(|e| anyhow!("the OCR engine stopped: {e}"))??;
            (r, None)
        };
        for line in &mut read.lines {
            for word in &mut line.words {
                word.x = x0 + word.x / k;
                word.y = y0 + word.y / k;
                word.width /= k;
                word.height /= k;
            }
        }
        Ok(Some(OcrCapture {
            read,
            changed,
            shot: Shot {
                png,
                origin: (x0, y0),
                k,
                language: lang,
            },
        }))
    }

    /// The wait behind every action and `wait_for` on an `ocr=` selector: read the screen until
    /// the text is there (and, for `stable`, in the same place twice running), or gone for
    /// `hidden`. Returns the point to act on like the page-side check does.
    pub(super) async fn ocr_wait(
        &self,
        selector: &str,
        sel: OcrSelector,
        state: &str,
        scroll: bool,
        pos: Option<Position>,
        timeout: Duration,
    ) -> Result<Value> {
        let absent = matches!(state, "hidden" | "detached");
        let stable = state.starts_with("stable");
        if !absent && !matches!(state, "attached" | "visible" | "stable" | "stable-click") {
            bail!(
                "`{selector}` is text read off the screen, with no element behind it to be \
                 {state}: `ocr=` works with click, hover, drag, wait_for and expect. To type into \
                 a field found by its drawn label, click it, then use press"
            );
        }
        let action = if scroll { "act" } else { "wait_for" };
        let _busy = self.begin_busy(action, selector);
        let start = Instant::now();
        let blazor = self.blazor.lock().unwrap().clone();
        if scroll && let Some(b) = blazor {
            self.wait_for_blazor_until(&b, start + timeout, timeout)
                .await
                .map_err(|e| anyhow!("before acting on `{selector}`: {e}"))?;
        }
        let opts = OcrOptions::default();
        let quick = fast();
        let mut i = 0;
        let mut prev: Option<[f64; 4]> = None;
        // when the match was first seen without a gap, and its centre then
        let mut since: Option<(Instant, (f64, f64))> = None;
        let mut seen = false;
        // when the selector first read as ambiguous without a break, and how many reads since
        let mut ambiguous: Option<(Instant, u32)> = None;
        // the last second look: which picture, and what it found
        let mut rescued: Option<(u64, Vec<crate::ocr::OcrWord>)> = None;
        let mut last_picture: Option<u64> = None;
        let mut last;
        loop {
            let mut again_soon = false;
            match self.ocr_capture(sel.scope.as_deref(), scroll, &opts).await {
                Ok(cap) => {
                    let (mut read, changed, shot) = match cap {
                        Some(c) => (Some(c.read), c.changed, Some(c.shot)),
                        None => (None, None, None),
                    };
                    let mut matches = read
                        .as_ref()
                        .map(|r| r.find(&sel.query))
                        .unwrap_or_default();
                    // the same picture twice running: the screen has settled
                    let id = shot.as_ref().map(Shot::id);
                    let settled_picture = id.is_some() && id == last_picture;
                    last_picture = id;
                    // not found on a settled screen: look again, word by word (once per
                    // picture; a screen still animating would pay for it on every frame)
                    if matches.is_empty()
                        && !absent
                        && settled_picture
                        && rescue::enabled()
                        && let (Some(r), Some(shot), Some(id)) = (&read, &shot, id)
                    {
                        let extra = match &rescued {
                            Some((seen, words)) if *seen == id => words.clone(),
                            _ => {
                                let words = shot.rescue(&sel.query).await.unwrap_or_default();
                                rescued = Some((id, words.clone()));
                                words
                            }
                        };
                        if !extra.is_empty() {
                            let r = with_rescued(r, &extra);
                            matches = r.find(&sel.query);
                            read = Some(r);
                        }
                    }
                    let anchors = match &read {
                        Some(r) => Some(self.anchor_boxes(&sel, r).await),
                        None => None,
                    };
                    let picked = match &anchors {
                        Some(Ok(a)) => sel.resolve(selector, &matches, a),
                        Some(Err(e)) => Pick::Nothing(format!("reading the anchors: {e}")),
                        None => Pick::Nothing(String::new()),
                    };
                    let count = match &anchors {
                        Some(Ok(a)) if a.iter().all(|b| !b.is_empty()) => {
                            sel.candidates(&matches, a).len()
                        }
                        _ => 0,
                    };
                    if !matches!(picked, Pick::Ambiguous(_)) {
                        ambiguous = None;
                    }
                    if absent {
                        let still = match &picked {
                            Pick::One(m) => Some(m.text.clone()),
                            Pick::Ambiguous(a) => a.candidates.first().map(|m| m.text.clone()),
                            Pick::Nothing(_) => None,
                        };
                        let Some(t) = still else {
                            return Ok(json!({"ok": true}));
                        };
                        last = format!("the text is still on screen ({t:?})");
                    } else {
                        match picked {
                            Pick::One(m) => {
                                seen = true;
                                let b = [m.x, m.y, m.width, m.height];
                                let still = prev.is_some_and(|p| {
                                    p.iter().zip(&b).all(|(a, b)| (a - b).abs() <= STILL_PX)
                                });
                                let c = m.center();
                                let settled = match since {
                                    Some((t, c0))
                                        if (c.0 - c0.0).hypot(c.1 - c0.1) <= SETTLE_PX =>
                                    {
                                        t.elapsed() >= SETTLE_AFTER
                                    }
                                    _ => {
                                        since = Some((Instant::now(), c));
                                        false
                                    }
                                };
                                // fast: nothing redrew over the word since the last capture,
                                // or it has stayed put long enough while something else moves
                                let quiet = quick && (untouched(b, &changed) || settled);
                                if !stable || still || quiet {
                                    return Ok(found(m, pos, count));
                                }
                                prev = Some(b);
                                last = "the text is still moving".into();
                                again_soon = true;
                            }
                            Pick::Ambiguous(a) => {
                                prev = None;
                                since = None;
                                let (t0, n) = ambiguous.get_or_insert((Instant::now(), 0));
                                *n += 1;
                                if *n >= 2 && t0.elapsed() >= AMBIGUOUS_AFTER {
                                    return Err(anyhow::Error::new(a));
                                }
                                last = a.to_string();
                                again_soon = true;
                            }
                            Pick::Nothing(why) => {
                                prev = None;
                                since = None;
                                last = match (&read, &sel.scope) {
                                    (None, Some(scope)) => format!("`{scope}` is not on screen"),
                                    (None, None) => "the viewport has no size".into(),
                                    (Some(r), _) if why.is_empty() => format!(
                                        "no text on screen {} (read: {})",
                                        sel.query.describe(),
                                        r.summary(300)
                                    ),
                                    (Some(_), _) => why,
                                };
                            }
                        }
                    }
                }
                Err(e) if e.downcast_ref::<OcrUnavailable>().is_some() => return Err(e),
                Err(e) => last = e.to_string(),
            }
            self.note_element(&last, seen);
            if start.elapsed() >= timeout {
                let msg = format!(
                    "Timeout {}ms waiting for `{selector}` to be {state}: {last}",
                    timeout.as_millis()
                );
                return Err(self
                    .timeout_error(action, selector, msg, Some((last, seen)))
                    .await);
            }
            let ms = match (again_soon, quick) {
                (true, true) => 30,
                (true, false) => 50,
                (false, true) => FAST_POLL_MS[i.min(FAST_POLL_MS.len() - 1)],
                (false, false) => POLL_MS[i.min(POLL_MS.len() - 1)],
            };
            tokio::time::sleep(Duration::from_millis(ms)).await;
            i += 1;
        }
    }

    /// What `expect` needs about an `ocr=` selector, read once: `count`, `attached` and
    /// `visible` (a match is on screen), and `text` / `texts`, the whole line of each match.
    /// Counts every match that passes the anchors (an assertion is not an action, so two
    /// matches are not an error here); `nth` picks one.
    pub(super) async fn ocr_probe(&self, sel: &OcrSelector) -> Result<Value> {
        let read = self
            .ocr_read(sel.scope.as_deref(), false, &OcrOptions::default())
            .await?;
        let (all, anchors) = match &read {
            Some(r) => (r.find(&sel.query), Some(self.anchor_boxes(sel, r).await?)),
            None => (Vec::new(), None),
        };
        let picked: Vec<&OcrMatch> = match &anchors {
            Some(a) if a.iter().all(|b| !b.is_empty()) => match sel.nth {
                Some(_) => match sel.resolve("", &all, a) {
                    Pick::One(m) => vec![m],
                    _ => Vec::new(),
                },
                None => sel.candidates(&all, a).into_iter().map(|c| c.m).collect(),
            },
            _ => Vec::new(),
        };
        let on = !picked.is_empty();
        Ok(json!({
            "count": picked.len(),
            "attached": on,
            "visible": on,
            "enabled": on,
            "text": picked.first().map(|m| m.line.clone()),
            "texts": picked.iter().map(|m| m.line.clone()).collect::<Vec<_>>(),
        }))
    }

    /// Where each anchor of `sel` is on this capture, in viewport CSS pixels (the same space
    /// as the words): text from the same reading, elements from the page, regions as given.
    pub(crate) async fn anchor_boxes(
        &self,
        sel: &OcrSelector,
        read: &OcrResult,
    ) -> Result<Vec<Vec<[f64; 4]>>> {
        let mut out = Vec::with_capacity(sel.filters.len());
        for f in &sel.filters {
            out.push(match &f.anchor {
                OcrAnchor::Text(q) => read
                    .find(q)
                    .iter()
                    .map(|m| [m.x, m.y, m.width, m.height])
                    .collect(),
                OcrAnchor::Region(r) => vec![*r],
                OcrAnchor::Element(css) => self.element_boxes(css).await?,
            });
        }
        Ok(out)
    }

    /// The boxes of every visible element `selector` matches, in the top page's viewport CSS
    /// pixels (elements in same-origin frames included).
    async fn element_boxes(&self, selector: &str) -> Result<Vec<[f64; 4]>> {
        let v = self
            .pneumatic_sel(selector, Reach::default(), |s| {
                format!(
                    "({{boxes: L.queryAll({s}).filter(L.isVisible).map(e => {{ \
                     const r = e.getBoundingClientRect(), o = L.frameOffset(e); \
                     return [r.left + o.x, r.top + o.y, r.width, r.height]; }})}})"
                )
            })
            .await?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            bail!("{e}");
        }
        Ok(v["boxes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|b| {
                        let n = |i: usize| b.get(i).and_then(Value::as_f64);
                        Some([n(0)?, n(1)?, n(2)?, n(3)?])
                    })
                    .collect()
            })
            .unwrap_or_default())
    }
}

fn found(m: &OcrMatch, pos: Option<Position>, count: usize) -> Value {
    let (x, y) = match pos {
        Some(p) => (m.x + p.x, m.y + p.y),
        None => m.center(),
    };
    json!({
        "ok": true,
        "x": x,
        "y": y,
        "box": {"x": m.x, "y": m.y, "width": m.width, "height": m.height},
        "text": m.text,
        "line": m.line,
        "count": count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_untouched_only_when_no_change_reaches_it() {
        let word = [100.0, 50.0, 40.0, 16.0];
        // nothing known: not still
        assert!(!untouched(word, &None));
        // nothing changed: still
        assert!(untouched(word, &Some(vec![])));
        // a spinner far away: still
        assert!(untouched(word, &Some(vec![[400.0, 300.0, 20.0, 20.0]])));
        // a change over the word, or just at its edge: not still
        assert!(!untouched(word, &Some(vec![[110.0, 55.0, 4.0, 4.0]])));
        assert!(!untouched(word, &Some(vec![[141.0, 50.0, 4.0, 4.0]])));
    }
}
