//! Faster screen reading for pages that keep changing: read only what changed.
//!
//! Each capture is compared with the one before it for the same tab and area:
//!
//! - the same picture (same bytes): the last reading is reused, with no OCR at all;
//! - small changes: only the changed areas are read, widened to whole lines of the last
//!   reading, and spliced into it;
//! - large changes (most of the area), a new size or scroll, every [`FULL_EVERY`] reads or after
//!   [`FULL_AFTER`]: a full read, so small errors never pile up.
//!
//! A spinner or a ticking clock elsewhere on the screen then costs a small read of its own
//! area, not a full one. The changed areas also tell the `ocr=` waits whether the word they
//! found has moved since the last capture, so one read is enough to act on a word that is
//! still (see `Tab::ocr_wait`).
//!
//! [`set_fast`] switches all of this off and on (`PNEUMATIC_OCR_FAST=0` turns it off), so the
//! two can be timed against each other; off, every read is a full read with a fresh engine,
//! as before.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;

use super::{OcrLine, OcrResult, OcrWord};
use crate::visual::Image;

/// Side of the squares two captures are compared in, in image pixels.
pub const TILE: u32 = 16;
/// Room around a changed area, in image pixels, so a word at its edge is read whole.
pub const MARGIN: u32 = 12;
/// A full read at least this often, counted in reads of the same area.
pub const FULL_EVERY: u32 = 15;
/// And at least this often in time.
pub const FULL_AFTER: Duration = Duration::from_secs(3);
/// Changed areas covering more than this share of the capture get a full read instead.
pub const MAX_PARTIAL_SHARE: f64 = 0.5;

static FAST: AtomicU8 = AtomicU8::new(0);

/// Whether reads reuse the engine and read only what changed (on unless
/// `PNEUMATIC_OCR_FAST=0`, or [`set_fast`] says otherwise).
pub fn fast() -> bool {
    match FAST.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = !matches!(
                std::env::var("PNEUMATIC_OCR_FAST").as_deref(),
                Ok("0" | "off" | "false" | "no")
            );
            FAST.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

/// Turn the faster reading on or off for the whole process (for timing the two against each
/// other). Off clears what was kept from earlier reads.
pub fn set_fast(on: bool) {
    FAST.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    if !on {
        cache().lock().unwrap().clear();
    }
}

/// What the reads did since [`reset_stats`].
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct OcrStats {
    /// whole-area reads
    pub full_reads: u64,
    /// reads of changed areas only
    pub partial_reads: u64,
    /// captures that had not changed, answered without OCR
    pub reused: u64,
    /// pixels handed to the engine
    pub pixels_read: u64,
    /// time inside the engine, in milliseconds
    pub engine_ms: u64,
}

static FULL: AtomicU64 = AtomicU64::new(0);
static PARTIAL: AtomicU64 = AtomicU64::new(0);
static REUSED: AtomicU64 = AtomicU64::new(0);
static PIXELS: AtomicU64 = AtomicU64::new(0);
static ENGINE_US: AtomicU64 = AtomicU64::new(0);

pub fn stats() -> OcrStats {
    OcrStats {
        full_reads: FULL.load(Ordering::Relaxed),
        partial_reads: PARTIAL.load(Ordering::Relaxed),
        reused: REUSED.load(Ordering::Relaxed),
        pixels_read: PIXELS.load(Ordering::Relaxed),
        engine_ms: ENGINE_US.load(Ordering::Relaxed) / 1000,
    }
}

pub fn reset_stats() {
    for c in [&FULL, &PARTIAL, &REUSED, &PIXELS, &ENGINE_US] {
        c.store(0, Ordering::Relaxed);
    }
}

pub(crate) fn note_full(pixels: u64, took: Duration) {
    FULL.fetch_add(1, Ordering::Relaxed);
    PIXELS.fetch_add(pixels, Ordering::Relaxed);
    ENGINE_US.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

/// A rectangle in image pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    fn right(&self) -> u32 {
        self.x + self.w
    }
    fn bottom(&self) -> u32 {
        self.y + self.h
    }
    pub fn area(&self) -> u64 {
        self.w as u64 * self.h as u64
    }
    fn touches(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect {
            x,
            y,
            w: self.right().max(o.right()) - x,
            h: self.bottom().max(o.bottom()) - y,
        }
    }
    fn grow(&self, m: u32, w: u32, h: u32) -> Rect {
        let x = self.x.saturating_sub(m);
        let y = self.y.saturating_sub(m);
        Rect {
            x,
            y,
            w: (self.right() + m).min(w) - x,
            h: (self.bottom() + m).min(h) - y,
        }
    }
    /// Whether a box in floating image pixels overlaps this one.
    pub fn overlaps(&self, x: f64, y: f64, w: f64, h: f64) -> bool {
        x < self.right() as f64
            && self.x as f64 <= x + w
            && y < self.bottom() as f64
            && self.y as f64 <= y + h
    }
}

/// The areas where two captures of the same size differ, as groups of changed squares
/// (squares one apart count as one group). `None` when the sizes differ.
pub fn changed_boxes(a: &Image, b: &Image) -> Option<Vec<Rect>> {
    if a.width != b.width || a.height != b.height {
        return None;
    }
    let (w, h) = (a.width, a.height);
    let (tw, th) = (w.div_ceil(TILE), h.div_ceil(TILE));
    let mut changed = vec![false; (tw * th) as usize];
    let stride = w as usize * 4;
    for ty in 0..th {
        for tx in 0..tw {
            let x0 = (tx * TILE) as usize * 4;
            let x1 = ((tx + 1) * TILE).min(w) as usize * 4;
            let differs = (ty * TILE..((ty + 1) * TILE).min(h)).any(|y| {
                let row = y as usize * stride;
                a.rgba[row + x0..row + x1] != b.rgba[row + x0..row + x1]
            });
            changed[(ty * tw + tx) as usize] = differs;
        }
    }
    // group changed squares that are within one square of each other
    let mut seen = vec![false; changed.len()];
    let mut out = Vec::new();
    for start in 0..changed.len() {
        if !changed[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![start];
        let (mut minx, mut miny, mut maxx, mut maxy) = (u32::MAX, u32::MAX, 0, 0);
        while let Some(i) = stack.pop() {
            let (tx, ty) = (i as u32 % tw, i as u32 / tw);
            minx = minx.min(tx);
            miny = miny.min(ty);
            maxx = maxx.max(tx);
            maxy = maxy.max(ty);
            for ny in ty.saturating_sub(2)..=(ty + 2).min(th - 1) {
                for nx in tx.saturating_sub(2)..=(tx + 2).min(tw - 1) {
                    let j = (ny * tw + nx) as usize;
                    if changed[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        let x = minx * TILE;
        let y = miny * TILE;
        out.push(Rect {
            x,
            y,
            w: ((maxx + 1) * TILE).min(w) - x,
            h: ((maxy + 1) * TILE).min(h) - y,
        });
    }
    Some(out)
}

fn line_box(l: &OcrLine) -> Option<Rect> {
    let x0 = l.words.iter().map(|w| w.x).fold(f64::INFINITY, f64::min);
    let y0 = l.words.iter().map(|w| w.y).fold(f64::INFINITY, f64::min);
    let x1 = l
        .words
        .iter()
        .map(|w| w.x + w.width)
        .fold(f64::NEG_INFINITY, f64::max);
    let y1 = l
        .words
        .iter()
        .map(|w| w.y + w.height)
        .fold(f64::NEG_INFINITY, f64::max);
    if !x0.is_finite() || !y0.is_finite() {
        return None;
    }
    let x = x0.max(0.0).floor() as u32;
    let y = y0.max(0.0).floor() as u32;
    Some(Rect {
        x,
        y,
        w: (x1.ceil() as u32).saturating_sub(x).max(1),
        h: (y1.ceil() as u32).saturating_sub(y).max(1),
    })
}

/// The areas to read again: each changed area with a margin, widened to cover every line of
/// the last reading it touches, overlapping areas joined.
pub fn regions_to_read(last: &OcrResult, changed: &[Rect], w: u32, h: u32) -> Vec<Rect> {
    let lines: Vec<Rect> = last.lines.iter().filter_map(line_box).collect();
    let mut rs: Vec<Rect> = changed.iter().map(|r| r.grow(MARGIN, w, h)).collect();
    loop {
        let mut grew = false;
        for r in rs.iter_mut() {
            for l in &lines {
                let lb = l.grow(MARGIN / 2, w, h);
                if r.touches(&lb) {
                    let u = r.union(&lb);
                    if u != *r {
                        *r = u;
                        grew = true;
                    }
                }
            }
        }
        // join overlapping areas
        let mut joined: Vec<Rect> = Vec::new();
        for r in rs.drain(..) {
            if let Some(j) = joined.iter_mut().find(|j| j.touches(&r)) {
                *j = j.union(&r);
                grew = true;
            } else {
                joined.push(r);
            }
        }
        rs = joined;
        if !grew {
            return rs;
        }
    }
}

/// The last reading with the words in `regions` replaced by fresh reads of them (each fresh
/// reading already in whole-image pixels), lines in reading order.
pub fn splice(last: &OcrResult, regions: &[Rect], fresh: Vec<OcrResult>) -> OcrResult {
    let mut lines: Vec<OcrLine> = Vec::new();
    for l in &last.lines {
        let words: Vec<OcrWord> = l
            .words
            .iter()
            .filter(|w| {
                !regions
                    .iter()
                    .any(|r| r.overlaps(w.x, w.y, w.width, w.height))
            })
            .cloned()
            .collect();
        if words.is_empty() {
            continue;
        }
        let text = if words.len() == l.words.len() {
            l.text.clone()
        } else {
            words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        lines.push(OcrLine { text, words });
    }
    for f in fresh {
        lines.extend(f.lines.into_iter().filter(|l| !l.words.is_empty()));
    }
    // reading order: top to bottom in bands of about half a line, then left to right
    let key = |l: &OcrLine| {
        let y = l.words.iter().map(|w| w.y + w.height / 2.0).sum::<f64>() / l.words.len() as f64;
        let hgt = l
            .words
            .iter()
            .map(|w| w.height)
            .fold(0.0, f64::max)
            .max(1.0);
        let x = l.words.iter().map(|w| w.x).fold(f64::INFINITY, f64::min);
        ((y / (hgt / 2.0)).floor() as i64, x)
    };
    lines.sort_by(|a, b| {
        let (ka, kb) = (key(a), key(b));
        ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
    });
    OcrResult {
        lines,
        language: last.language.clone(),
    }
}

/// One area of a capture as BGRA pixels (what the engine takes), with its size.
pub fn crop_bgra(img: &Image, r: Rect) -> (Vec<u8>, u32, u32) {
    let mut out = Vec::with_capacity(r.area() as usize * 4);
    let stride = img.width as usize * 4;
    for y in r.y..r.bottom() {
        let row = y as usize * stride;
        let line = &img.rgba[row + r.x as usize * 4..row + r.right() as usize * 4];
        for px in line.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    (out, r.w, r.h)
}

fn offset(mut r: OcrResult, dx: u32, dy: u32) -> OcrResult {
    for l in &mut r.lines {
        for w in &mut l.words {
            w.x += dx as f64;
            w.y += dy as f64;
        }
    }
    r
}

/// What one read did.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadKind {
    /// the whole area was read
    Full,
    /// only these areas (image pixels) were read
    Partial(Vec<Rect>),
    /// the capture had not changed
    Reused,
}

/// The last reading of one tab's area, kept for the next read.
#[derive(Debug, Clone)]
pub struct Kept {
    /// the area and capture scale it was read at
    pub key: String,
    pub hash: u64,
    pub image: Arc<Image>,
    /// in image pixels
    pub reading: OcrResult,
    pub since_full: u32,
    pub full_at: Instant,
}

/// Everything about one read: the reading in image pixels, what was done, and the areas that
/// changed since the last capture of the same area (`None` when there was none to compare
/// with, so nothing is known to be still).
#[derive(Debug, Clone)]
pub struct Read {
    pub reading: OcrResult,
    pub kind: ReadKind,
    pub changed: Option<Vec<Rect>>,
    pub image_size: (u32, u32),
}

/// The engine as a function of BGRA pixels, width and height.
pub type Recognize<'a> = dyn FnMut(&[u8], u32, u32) -> Result<OcrResult> + 'a;

fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

/// Read a PNG capture of the area `key`, using what `last` kept from the previous capture of
/// the same area. Returns the read and what to keep for the next one.
pub fn read(
    last: Option<&Kept>,
    key: &str,
    png: &[u8],
    recognize: &mut Recognize<'_>,
) -> Result<(Read, Kept)> {
    let hash = hash_bytes(png);
    let same_area = last.filter(|k| k.key == key);
    if let Some(k) = same_area
        && k.hash == hash
    {
        REUSED.fetch_add(1, Ordering::Relaxed);
        let size = (k.image.width, k.image.height);
        return Ok((
            Read {
                reading: k.reading.clone(),
                kind: ReadKind::Reused,
                changed: Some(Vec::new()),
                image_size: size,
            },
            k.clone(),
        ));
    }
    let img = Arc::new(Image::decode(png)?);
    let (w, h) = (img.width, img.height);
    let changed = same_area.and_then(|k| changed_boxes(&k.image, &img));
    let mut timed = |bgra: &[u8], cw: u32, ch: u32| -> Result<OcrResult> {
        let t = Instant::now();
        let r = recognize(bgra, cw, ch);
        ENGINE_US.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
        PIXELS.fetch_add(cw as u64 * ch as u64, Ordering::Relaxed);
        r
    };
    if let (Some(k), Some(ch)) = (same_area, &changed) {
        let due = k.since_full + 1 >= FULL_EVERY || k.full_at.elapsed() >= FULL_AFTER;
        if ch.is_empty() {
            // a new encoding of the same pixels
            REUSED.fetch_add(1, Ordering::Relaxed);
            let kept = Kept {
                hash,
                image: img,
                ..k.clone()
            };
            return Ok((
                Read {
                    reading: k.reading.clone(),
                    kind: ReadKind::Reused,
                    changed: Some(Vec::new()),
                    image_size: (w, h),
                },
                kept,
            ));
        }
        let regions = regions_to_read(&k.reading, ch, w, h);
        let share =
            regions.iter().map(Rect::area).sum::<u64>() as f64 / (w as u64 * h as u64) as f64;
        if !due && share <= MAX_PARTIAL_SHARE {
            let mut fresh = Vec::new();
            for r in &regions {
                let (px, cw, chh) = crop_bgra(&img, *r);
                fresh.push(offset(timed(&px, cw, chh)?, r.x, r.y));
            }
            PARTIAL.fetch_add(1, Ordering::Relaxed);
            let reading = splice(&k.reading, &regions, fresh);
            let kept = Kept {
                key: key.to_string(),
                hash,
                image: img,
                reading: reading.clone(),
                since_full: k.since_full + 1,
                full_at: k.full_at,
            };
            return Ok((
                Read {
                    reading,
                    kind: ReadKind::Partial(regions),
                    changed,
                    image_size: (w, h),
                },
                kept,
            ));
        }
    }
    let (px, cw, chh) = crop_bgra(&img, Rect { x: 0, y: 0, w, h });
    let reading = timed(&px, cw, chh)?;
    FULL.fetch_add(1, Ordering::Relaxed);
    let kept = Kept {
        key: key.to_string(),
        hash,
        image: img,
        reading: reading.clone(),
        since_full: 0,
        full_at: Instant::now(),
    };
    Ok((
        Read {
            reading,
            kind: ReadKind::Full,
            changed,
            image_size: (w, h),
        },
        kept,
    ))
}

/// What each tab's last read kept, by tab.
pub(crate) fn cache() -> &'static Mutex<HashMap<String, Kept>> {
    static C: OnceLock<Mutex<HashMap<String, Kept>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Keep `kept` for `tab`, dropping the oldest entries past a few dozen tabs.
pub(crate) fn keep(tab: &str, kept: Kept) {
    let mut c = cache().lock().unwrap();
    if c.len() >= 48
        && !c.contains_key(tab)
        && let Some(oldest) = c
            .iter()
            .min_by_key(|(_, k)| k.full_at)
            .map(|(t, _)| t.clone())
    {
        c.remove(&oldest);
    }
    c.insert(tab.to_string(), kept);
}

pub(crate) fn kept(tab: &str) -> Option<Kept> {
    cache().lock().unwrap().get(tab).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank(w: u32, h: u32) -> Image {
        Image {
            width: w,
            height: h,
            rgba: vec![255; (w * h * 4) as usize],
        }
    }

    fn paint(img: &mut Image, r: Rect, v: u8) {
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let i = ((y * img.width + x) * 4) as usize;
                img.rgba[i..i + 3].copy_from_slice(&[v, v, v]);
            }
        }
    }

    fn rect(x: u32, y: u32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    fn word(t: &str, x: f64, y: f64, w: f64, h: f64) -> OcrWord {
        OcrWord {
            text: t.into(),
            x,
            y,
            width: w,
            height: h,
        }
    }

    fn line(words: Vec<OcrWord>) -> OcrLine {
        OcrLine {
            text: words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            words,
        }
    }

    #[test]
    fn identical_captures_change_nothing() {
        let a = blank(100, 60);
        assert_eq!(changed_boxes(&a, &a.clone()), Some(vec![]));
        assert_eq!(changed_boxes(&a, &blank(100, 61)), None);
    }

    #[test]
    fn changes_far_apart_are_separate_areas() {
        let a = blank(400, 200);
        let mut b = a.clone();
        paint(&mut b, rect(5, 5, 2, 2), 0);
        paint(&mut b, rect(300, 150, 30, 10), 0);
        let mut boxes = changed_boxes(&a, &b).unwrap();
        boxes.sort_by_key(|r| r.x);
        assert_eq!(boxes.len(), 2, "{boxes:?}");
        assert_eq!(boxes[0], rect(0, 0, 16, 16));
        // 300..330 x 150..160 covers squares 18..20 and 9
        assert_eq!(boxes[1], rect(288, 144, 48, 16));
        // a change one square away joins the same area
        paint(&mut b, rect(40, 5, 1, 1), 0);
        assert_eq!(changed_boxes(&a, &b).unwrap().len(), 2);
    }

    #[test]
    fn regions_cover_whole_lines_and_join() {
        let last = OcrResult {
            lines: vec![line(vec![
                word("Save", 100.0, 50.0, 40.0, 16.0),
                word("now", 150.0, 50.0, 30.0, 16.0),
            ])],
            language: "en-US".into(),
        };
        // a change under "now" reads the whole line again
        let r = regions_to_read(&last, &[rect(160, 52, 4, 4)], 640, 360);
        assert_eq!(r.len(), 1);
        assert!(r[0].x <= 100 && r[0].right() >= 180, "{r:?}");
        // two changes that overlap once widened become one area
        let r = regions_to_read(&last, &[rect(10, 300, 8, 8), rect(20, 305, 8, 8)], 640, 360);
        assert_eq!(r.len(), 1);
        // and stay inside the image
        let r = regions_to_read(&last, &[rect(630, 350, 10, 10)], 640, 360);
        assert!(r[0].right() <= 640 && r[0].bottom() <= 360);
    }

    #[test]
    fn splice_replaces_only_the_read_areas() {
        let last = OcrResult {
            lines: vec![
                line(vec![word("Print", 10.0, 10.0, 40.0, 16.0)]),
                line(vec![word("Save", 10.0, 100.0, 40.0, 16.0)]),
            ],
            language: "en-US".into(),
        };
        let fresh = OcrResult {
            lines: vec![line(vec![word("Saved", 12.0, 101.0, 50.0, 16.0)])],
            language: "en-US".into(),
        };
        let out = splice(&last, &[rect(0, 90, 100, 40)], vec![fresh]);
        assert_eq!(out.text(), "Print\nSaved");
        // a new line above the old one comes first
        let top = OcrResult {
            lines: vec![line(vec![word("Undo", 200.0, 2.0, 40.0, 16.0)])],
            language: "en-US".into(),
        };
        let out = splice(&out, &[rect(190, 0, 60, 20)], vec![top]);
        assert_eq!(out.text(), "Undo\nPrint\nSaved");
    }

    #[test]
    fn crop_turns_rgba_into_bgra() {
        let mut img = blank(4, 2);
        img.rgba[0..4].copy_from_slice(&[10, 20, 30, 255]);
        let (px, w, h) = crop_bgra(&img, rect(0, 0, 1, 1));
        assert_eq!((px, w, h), (vec![30, 20, 10, 255], 1, 1));
        let (px, w, h) = crop_bgra(&img, rect(1, 0, 3, 2));
        assert_eq!((px.len(), w, h), (24, 3, 2));
    }

    #[test]
    fn reads_reuse_unchanged_and_read_only_changes() {
        let mut calls: Vec<(u32, u32)> = Vec::new();
        let mut fake = |_: &[u8], w: u32, h: u32| -> Result<OcrResult> {
            calls.push((w, h));
            Ok(OcrResult {
                lines: vec![line(vec![word("Word", 2.0, 2.0, 20.0, 10.0)])],
                language: "en-US".into(),
            })
        };
        let a = blank(320, 180);
        let png_a = a.encode().unwrap();
        let (r1, k1) = read(None, "k", &png_a, &mut fake).unwrap();
        assert_eq!(r1.kind, ReadKind::Full);
        assert!(r1.changed.is_none());
        // the same picture: no engine call
        let (r2, k2) = read(Some(&k1), "k", &png_a, &mut fake).unwrap();
        assert_eq!(r2.kind, ReadKind::Reused);
        assert_eq!(r2.changed, Some(vec![]));
        // a small change: only that area is read
        let mut b = a.clone();
        paint(&mut b, rect(250, 120, 20, 10), 0);
        let (r3, k3) = read(Some(&k2), "k", &b.encode().unwrap(), &mut fake).unwrap();
        let ReadKind::Partial(areas) = &r3.kind else {
            panic!("{:?}", r3.kind)
        };
        assert_eq!(areas.len(), 1);
        assert!(areas[0].area() < 320 * 180 / 4);
        // the fresh word lands where its area is, and the old one stays
        assert_eq!(r3.reading.lines.len(), 2);
        assert!(r3.reading.lines.iter().any(|l| l.words[0].x > 200.0));
        // a big change: full read
        let mut c = b.clone();
        paint(&mut c, rect(0, 0, 320, 150), 40);
        let (r4, _) = read(Some(&k3), "k", &c.encode().unwrap(), &mut fake).unwrap();
        assert_eq!(r4.kind, ReadKind::Full);
        // another area of the page: full read, nothing known to be still
        let (r5, _) = read(Some(&k3), "other", &c.encode().unwrap(), &mut fake).unwrap();
        assert_eq!(r5.kind, ReadKind::Full);
        assert!(r5.changed.is_none());
        assert_eq!(calls.len(), 4, "{calls:?}");
    }

    #[test]
    fn a_full_read_comes_round_regularly() {
        let mut n = 0;
        let mut fake = |_: &[u8], _: u32, _: u32| -> Result<OcrResult> {
            n += 1;
            Ok(OcrResult::default())
        };
        let mut img = blank(200, 100);
        let (_, mut k) = read(None, "k", &img.encode().unwrap(), &mut fake).unwrap();
        let mut kinds = Vec::new();
        for i in 0..FULL_EVERY {
            paint(&mut img, rect(10, 10, 4, 4), (i * 7) as u8);
            let (r, k2) = read(Some(&k), "k", &img.encode().unwrap(), &mut fake).unwrap();
            kinds.push(r.kind);
            k = k2;
        }
        assert!(matches!(kinds[0], ReadKind::Partial(_)));
        assert_eq!(kinds.last(), Some(&ReadKind::Full));
    }

    #[test]
    fn the_switch_turns_fast_reading_on_and_off() {
        set_fast(false);
        assert!(!fast());
        set_fast(true);
        assert!(fast());
    }
}
