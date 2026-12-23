//! A second look when a read did not find the text asked for. Windows' engine skips or garbles
//! some words in a busy picture that it reads alone: heavy, tight fonts such as Impact above
//! all (about half of them on the shape-shifter page). This finds word-shaped blobs of ink,
//! reads each one cut out, straightened by the tilt of its letters, with its contrast
//! stretched and enlarged (see [`TRIES`]), and keeps a word only when that reading matches the
//! query. A misread here can therefore never put a different word on screen, and every blob is
//! looked at, so two copies of the text still read as ambiguous rather than one being guessed.
//! Blobs are read several at a time ([`threads`]).
//!
//! On the shape-shifter page (180 live screens, levels 2 and 3, every word looked for by an
//! exact query) it took Impact from 48% to 83% of words found and every other font from 92%
//! to 99.5%, with no word found in the wrong place. It costs a median ~370 ms (p95 ~520 ms)
//! there, and only when the text was not found. `PNEUMATIC_OCR_RESCUE=0` turns it off.

use std::collections::BTreeMap;

use anyhow::Result;

use super::incremental::Recognize;
use super::{OcrQuery, OcrResult, OcrWord};

/// Whether reads that miss get the second look (`PNEUMATIC_OCR_RESCUE=0` turns it off).
pub fn enabled() -> bool {
    !matches!(
        std::env::var("PNEUMATIC_OCR_RESCUE").as_deref(),
        Ok("0" | "false" | "off" | "no")
    )
}

/// How many blobs the second look reads at once: `PNEUMATIC_OCR_RESCUE_THREADS`, else one per
/// core up to eight (each read takes one engine on one core, and the blobs are independent;
/// on 180 screens the median second look took 538 ms on one thread, 218 ms on four and
/// 176 ms on eight, with the same words found).
pub fn threads() -> usize {
    std::env::var("PNEUMATIC_OCR_RESCUE_THREADS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|&n: &usize| n >= 1)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get().min(8))
                .unwrap_or(1)
        })
}

/// One way of showing a blob to the engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Try {
    /// enlargement
    pub up: f64,
    /// contrast stretched to dark ink on white first
    pub norm: bool,
    /// after stretching, each grey `v` becomes `255 (v / 255)^gamma`: above 1 thickens the
    /// strokes (mid greys go darker), below 1 thins them (heavy fonts such as Impact)
    pub gamma: f32,
    /// the word shown twice, one copy above the other: a word alone is sometimes not seen as
    /// a line at all, and two copies are (only the top copy's words are kept)
    pub twice: bool,
}

impl Try {
    const fn new(up: f64, norm: bool, gamma: f32, twice: bool) -> Try {
        Try {
            up,
            norm,
            gamma,
            twice,
        }
    }

    /// `2n`, `1.5n`, `2p` (plain), with `g0.5` for a gamma and `t` for twice: `2ng0.5t`.
    pub fn parse(s: &str) -> Option<Try> {
        let s = s.trim();
        let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
        let up: f64 = s[..end].parse().ok()?;
        let mut rest = &s[end..];
        let norm = match rest.chars().next()? {
            'n' => true,
            'p' => false,
            _ => return None,
        };
        rest = &rest[1..];
        let mut t = Try::new(up, norm, 1.0, false);
        if let Some(r) = rest.strip_suffix('t') {
            t.twice = true;
            rest = r;
        }
        if let Some(g) = rest.strip_prefix('g') {
            t.gamma = g.parse().ok()?;
        } else if !rest.is_empty() {
            return None;
        }
        Some(t)
    }
}

/// The tries on each blob, in order, until one matches. Picked greedily on 360 screens of the
/// shape-shifter page (two sets of six seeds, Impact words cut out alone): each adds the most
/// words the ones before it missed, on both sets.
pub const TRIES: [Try; 4] = [
    Try::new(2.0, true, 1.0, true),
    Try::new(2.0, true, 0.5, false),
    Try::new(2.0, true, 2.0, false),
    Try::new(1.5, true, 1.0, false),
];

/// How far a pixel must stand out from its surroundings (0-255 luminance) to count as ink.
const INK: f32 = 35.0;
/// Half the side of the square each pixel is compared with, in CSS pixels. Wide enough that
/// ink stays the minority even inside large heavy letters (12 found 65% of Impact words, 20
/// found 75%, 30 found 76%).
const WINDOW: f64 = 30.0;
/// Blank margin round each cut-out, in its own pixels after enlarging.
const PAD: usize = 40;

/// A grey picture: luminance 0-255, row by row.
#[derive(Clone, Debug)]
pub struct Grey {
    pub p: Vec<f32>,
    pub w: usize,
    pub h: usize,
}

impl Grey {
    /// From RGBA bytes (as [`crate::visual::Image`] holds them).
    pub fn from_rgba(rgba: &[u8], w: usize, h: usize) -> Self {
        let p = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|q| 0.2126 * q[0] as f32 + 0.7152 * q[1] as f32 + 0.0722 * q[2] as f32)
            .collect();
        Grey { p, w, h }
    }

    fn bgra(&self) -> Vec<u8> {
        self.p
            .iter()
            .flat_map(|&v| {
                let b = v.clamp(0.0, 255.0) as u8;
                [b, b, b, 255]
            })
            .collect()
    }

    fn crop(&self, x: usize, y: usize, cw: usize, ch: usize) -> Grey {
        let (x1, y1) = ((x + cw).min(self.w), (y + ch).min(self.h));
        let mut p = Vec::with_capacity(x1.saturating_sub(x) * y1.saturating_sub(y));
        for yy in y..y1 {
            p.extend_from_slice(&self.p[yy * self.w + x..yy * self.w + x1]);
        }
        Grey {
            p,
            w: x1.saturating_sub(x),
            h: y1.saturating_sub(y),
        }
    }

    /// The median of the border: the background behind the word.
    fn background(&self) -> f32 {
        let mut v = Vec::with_capacity(2 * (self.w + self.h));
        for x in 0..self.w {
            v.push(self.p[x]);
            v.push(self.p[(self.h - 1) * self.w + x]);
        }
        for y in 0..self.h {
            v.push(self.p[y * self.w]);
            v.push(self.p[y * self.w + self.w - 1]);
        }
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    }

    /// Turned `deg` clockwise about its centre; corners filled with the background.
    fn rotate(&self, deg: f64) -> Grey {
        if deg == 0.0 {
            return self.clone();
        }
        let bg = self.background();
        let (s, c) = deg.to_radians().sin_cos();
        let (ox, oy) = (self.w as f64 / 2.0, self.h as f64 / 2.0);
        let mut p = vec![bg; self.w * self.h];
        for y in 0..self.h {
            for x in 0..self.w {
                let (dx, dy) = (x as f64 + 0.5 - ox, y as f64 + 0.5 - oy);
                let sx = ox + dx * c + dy * s - 0.5;
                let sy = oy - dx * s + dy * c - 0.5;
                if sx >= 0.0 && sy >= 0.0 && sx < (self.w - 1) as f64 && sy < (self.h - 1) as f64 {
                    let (x0, y0) = (sx as usize, sy as usize);
                    let (tx, ty) = ((sx - x0 as f64) as f32, (sy - y0 as f64) as f32);
                    let at = |xx: usize, yy: usize| self.p[yy * self.w + xx];
                    let a = at(x0, y0) * (1.0 - tx) + at(x0 + 1, y0) * tx;
                    let b = at(x0, y0 + 1) * (1.0 - tx) + at(x0 + 1, y0 + 1) * tx;
                    p[y * self.w + x] = a * (1.0 - ty) + b * ty;
                }
            }
        }
        Grey {
            p,
            w: self.w,
            h: self.h,
        }
    }

    /// Dark ink on white over the full range, flipped when the background is dark.
    fn normalize(&self) -> Grey {
        let flip = self.background() < 128.0;
        let mut p: Vec<f32> = self
            .p
            .iter()
            .map(|&v| if flip { 255.0 - v } else { v })
            .collect();
        let (lo, hi) = p
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        let k = 255.0 / (hi - lo).max(1.0);
        for v in &mut p {
            *v = (*v - lo) * k;
        }
        Grey {
            p,
            w: self.w,
            h: self.h,
        }
    }

    /// Bilinear resize by `k`.
    fn scale(&self, k: f64) -> Grey {
        let (nw, nh) = (
            ((self.w as f64 * k).round() as usize).max(1),
            ((self.h as f64 * k).round() as usize).max(1),
        );
        let mut p = vec![0f32; nw * nh];
        for y in 0..nh {
            let fy = ((y as f64 + 0.5) / k - 0.5).clamp(0.0, (self.h - 1) as f64);
            let (y0, ty) = (fy as usize, (fy - fy.floor()) as f32);
            let y1 = (y0 + 1).min(self.h - 1);
            for x in 0..nw {
                let fx = ((x as f64 + 0.5) / k - 0.5).clamp(0.0, (self.w - 1) as f64);
                let (x0, tx) = (fx as usize, (fx - fx.floor()) as f32);
                let x1 = (x0 + 1).min(self.w - 1);
                let at = |xx: usize, yy: usize| self.p[yy * self.w + xx];
                let a = at(x0, y0) * (1.0 - tx) + at(x1, y0) * tx;
                let b = at(x0, y1) * (1.0 - tx) + at(x1, y1) * tx;
                p[y * nw + x] = a * (1.0 - ty) + b * ty;
            }
        }
        Grey { p, w: nw, h: nh }
    }

    /// Each grey `v` as `255 (v / 255)^g`.
    fn gamma(&self, g: f32) -> Grey {
        Grey {
            p: self
                .p
                .iter()
                .map(|&v| 255.0 * (v / 255.0).clamp(0.0, 1.0).powf(g))
                .collect(),
            w: self.w,
            h: self.h,
        }
    }

    /// Two copies, one above the other, half a copy's height of background between.
    fn twice(&self) -> Grey {
        let bg = self.background();
        let gap = self.h / 2;
        let h = 2 * self.h + gap;
        let mut p = vec![bg; self.w * h];
        p[..self.p.len()].copy_from_slice(&self.p);
        p[(self.h + gap) * self.w..].copy_from_slice(&self.p);
        Grey { p, w: self.w, h }
    }

    /// With `m` pixels of background all round.
    fn pad(&self, m: usize) -> Grey {
        let bg = self.background();
        let (w, h) = (self.w + 2 * m, self.h + 2 * m);
        let mut p = vec![bg; w * h];
        for y in 0..self.h {
            p[(y + m) * w + m..(y + m) * w + m + self.w]
                .copy_from_slice(&self.p[y * self.w..(y + 1) * self.w]);
        }
        Grey { p, w, h }
    }

    /// Mean and standard deviation over a (2r+1) square round each pixel, by integral
    /// images.
    fn local_stats(&self, r: usize) -> (Vec<f32>, Vec<f32>) {
        let (w, h) = (self.w, self.h);
        let mut ii = vec![0f64; (w + 1) * (h + 1)];
        let mut ii2 = vec![0f64; (w + 1) * (h + 1)];
        for y in 0..h {
            let (mut row, mut row2) = (0f64, 0f64);
            for x in 0..w {
                let v = self.p[y * w + x] as f64;
                row += v;
                row2 += v * v;
                ii[(y + 1) * (w + 1) + x + 1] = ii[y * (w + 1) + x + 1] + row;
                ii2[(y + 1) * (w + 1) + x + 1] = ii2[y * (w + 1) + x + 1] + row2;
            }
        }
        let sum = |t: &[f64], x0: usize, y0: usize, x1: usize, y1: usize| {
            t[y1 * (w + 1) + x1] - t[y0 * (w + 1) + x1] - t[y1 * (w + 1) + x0]
                + t[y0 * (w + 1) + x0]
        };
        let (mut mean, mut sd) = (vec![0f32; w * h], vec![0f32; w * h]);
        for y in 0..h {
            let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
            for x in 0..w {
                let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
                let n = ((y1 - y0) * (x1 - x0)) as f64;
                let m = sum(&ii, x0, y0, x1, y1) / n;
                let var = (sum(&ii2, x0, y0, x1, y1) / n - m * m).max(0.0);
                mean[y * w + x] = m as f32;
                sd[y * w + x] = var.sqrt() as f32;
            }
        }
        (mean, sd)
    }
}

/// A connected piece of ink.
#[derive(Clone, Copy, Debug)]
struct Piece {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    n: usize,
}

impl Piece {
    fn w(&self) -> usize {
        self.x1 - self.x0 + 1
    }
    fn h(&self) -> usize {
        self.y1 - self.y0 + 1
    }
    fn cx(&self) -> f64 {
        (self.x0 + self.x1) as f64 / 2.0
    }
    fn cy(&self) -> f64 {
        (self.y0 + self.y1) as f64 / 2.0
    }
}

fn pieces(mask: &[bool], w: usize, h: usize) -> Vec<Piece> {
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..w * h {
        if !mask[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let mut c = Piece {
            x0: usize::MAX,
            y0: usize::MAX,
            x1: 0,
            y1: 0,
            n: 0,
        };
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            c.x0 = c.x0.min(x);
            c.y0 = c.y0.min(y);
            c.x1 = c.x1.max(x);
            c.y1 = c.y1.max(y);
            c.n += 1;
            let neighbours = [
                (x > 0).then(|| i - 1),
                (x + 1 < w).then(|| i + 1),
                (y > 0).then(|| i - w),
                (y + 1 < h).then(|| i + w),
            ];
            for j in neighbours.into_iter().flatten() {
                if mask[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        out.push(c);
    }
    out
}

/// Where a word seems to be: its box in the picture's pixels and the tilt of its letters
/// (degrees clockwise).
#[derive(Clone, Debug, PartialEq)]
pub struct Blob {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub tilt: f64,
}

/// Word-shaped blobs of ink. `k` is picture pixels per CSS pixel: letters 5 to 60 CSS pixels
/// tall count.
pub fn blobs(g: &Grey, k: f64) -> Vec<Blob> {
    let (min_h, max_h) = ((5.0 * k) as usize, (60.0 * k) as usize);
    // ink stands out from its surroundings, and by more than their spread: with a share f of
    // ink round it, background is off the mean by f of the contrast and the spread is
    // sqrt(f(1 - f)) of it, so background only passes where ink is the majority. That keeps
    // the light halo round dark letters (and the reverse) out.
    let (mean, sd) = g.local_stats((WINDOW * k).round() as usize);
    let mask: Vec<bool> =
        g.p.iter()
            .zip(mean.iter().zip(&sd))
            .map(|(v, (m, s))| (v - m).abs() > INK.max(*s))
            .collect();
    // letters: not thin lines, not hollow rings (a button's edge); words in tight fonts
    // come as one piece, so a piece may be up to twelve times as wide as tall
    let letters: Vec<Piece> = pieces(&mask, g.w, g.h)
        .into_iter()
        .filter(|c| {
            let (w, h) = (c.w(), c.h());
            h >= min_h && h <= max_h && w <= h * 12 && c.n as f64 / (w * h) as f64 > 0.12
        })
        .collect();
    // letters side by side on the same row, with gaps under 0.7 of a letter's height
    let n = letters.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    for i in 0..n {
        for j in i + 1..n {
            let (a, b) = (&letters[i], &letters[j]);
            let overlap = (a.y1.min(b.y1) as i64 - a.y0.max(b.y0) as i64 + 1).max(0) as f64;
            let (lo, hi) = (a.h().min(b.h()) as f64, a.h().max(b.h()) as f64);
            if overlap < 0.5 * lo || hi > 2.5 * lo {
                continue;
            }
            let gap = (a.x0.max(b.x0) as i64 - a.x1.min(b.x1) as i64) as f64;
            if gap <= 0.7 * hi {
                let (ra, rb) = (root(&mut parent, i), root(&mut parent, j));
                parent[ra] = rb;
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<Piece>> = BTreeMap::new();
    for (i, l) in letters.iter().enumerate() {
        groups.entry(root(&mut parent, i)).or_default().push(*l);
    }
    groups
        .into_values()
        .filter(|cs| cs.len() >= 2 || cs[0].w() as f64 >= 1.5 * cs[0].h() as f64)
        .map(|cs| {
            let x0 = cs.iter().map(|c| c.x0).min().unwrap_or(0) as f64;
            let y0 = cs.iter().map(|c| c.y0).min().unwrap_or(0) as f64;
            let x1 = cs.iter().map(|c| c.x1).max().unwrap_or(0) as f64;
            let y1 = cs.iter().map(|c| c.y1).max().unwrap_or(0) as f64;
            // a straight line through the letters' centres
            let n = cs.len() as f64;
            let mx = cs.iter().map(Piece::cx).sum::<f64>() / n;
            let my = cs.iter().map(Piece::cy).sum::<f64>() / n;
            let sxx: f64 = cs.iter().map(|c| (c.cx() - mx).powi(2)).sum();
            let sxy: f64 = cs.iter().map(|c| (c.cx() - mx) * (c.cy() - my)).sum();
            let tilt = if cs.len() >= 3 && sxx > 0.0 {
                (sxy / sxx).atan().to_degrees().clamp(-15.0, 15.0)
            } else {
                0.0
            };
            Blob {
                x0,
                y0,
                x1,
                y1,
                tilt,
            }
        })
        .collect()
}

/// Read each blob alone until a try matches `wanted`; return the matching tries' words in the
/// picture's pixels. `engine` reads BGRA pixels (width, height).
pub fn rescue(
    g: &Grey,
    k: f64,
    wanted: &OcrQuery,
    engine: &mut Recognize<'_>,
) -> Result<Vec<OcrWord>> {
    rescue_with(g, k, wanted, engine, &TRIES)
}

/// [`rescue`] with other tries than [`TRIES`] (for measuring them).
pub fn rescue_with(
    g: &Grey,
    k: f64,
    wanted: &OcrQuery,
    engine: &mut Recognize<'_>,
    tries: &[Try],
) -> Result<Vec<OcrWord>> {
    let mut out = Vec::new();
    for b in blobs(g, k) {
        out.extend(look_at(g, &b, wanted, engine, tries)?);
    }
    Ok(out)
}

/// A reader that several threads may call at once (BGRA pixels, width, height).
pub type SharedRecognize<'a> = dyn Fn(&[u8], u32, u32) -> Result<OcrResult> + Sync + 'a;

/// [`rescue`], reading up to `threads` blobs at a time. The blobs do not depend on each other,
/// so the words are the same, in the same order (by blob), as reading them one by one.
pub fn rescue_parallel(
    g: &Grey,
    k: f64,
    wanted: &OcrQuery,
    engine: &SharedRecognize<'_>,
    threads: usize,
) -> Result<Vec<OcrWord>> {
    rescue_parallel_with(g, k, wanted, engine, threads, &TRIES)
}

/// [`rescue_parallel`] with other tries than [`TRIES`] (for measuring them).
pub fn rescue_parallel_with(
    g: &Grey,
    k: f64,
    wanted: &OcrQuery,
    engine: &SharedRecognize<'_>,
    threads: usize,
    tries: &[Try],
) -> Result<Vec<OcrWord>> {
    let found = blobs(g, k);
    let threads = threads.clamp(1, found.len().max(1));
    if threads == 1 {
        let mut one = |px: &[u8], w: u32, h: u32| engine(px, w, h);
        return rescue_with(g, k, wanted, &mut one, tries);
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut done: Vec<(usize, Result<Vec<OcrWord>>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    let mut one = |px: &[u8], w: u32, h: u32| engine(px, w, h);
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(b) = found.get(i) else { break };
                        mine.push((i, look_at(g, b, wanted, &mut one, tries)));
                    }
                    mine
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    });
    done.sort_by_key(|(i, _)| *i);
    let mut out = Vec::new();
    for (_, words) in done {
        out.extend(words?);
    }
    Ok(out)
}

/// One blob: cut out with a margin, turned straight, then each of `tries` until a reading
/// matches `wanted`. That reading's words, back in the picture's pixels; none if no try matched.
fn look_at(
    g: &Grey,
    b: &Blob,
    wanted: &OcrQuery,
    engine: &mut Recognize<'_>,
    tries: &[Try],
) -> Result<Vec<OcrWord>> {
    let mut out = Vec::new();
    let bh = b.y1 - b.y0 + 1.0;
    let m = (0.35 * bh).max(4.0);
    let (x, y) = ((b.x0 - m).max(0.0) as usize, (b.y0 - m).max(0.0) as usize);
    let cut = g.crop(
        x,
        y,
        (b.x1 - b.x0 + 1.0 + 2.0 * m) as usize,
        (bh + 2.0 * m) as usize,
    );
    if cut.w < 4 || cut.h < 4 {
        return Ok(out);
    }
    let straight = cut.rotate(-b.tilt);
    for t in tries {
        let mut v = if t.norm {
            straight.normalize()
        } else {
            straight.clone()
        };
        if t.gamma != 1.0 {
            v = v.gamma(t.gamma);
        }
        let v = v.scale(t.up);
        // the top copy's height: a word below it is the second copy's
        let top = v.h as f64;
        let v = if t.twice { v.twice() } else { v };
        let v = v.pad(PAD);
        let mut read = engine(&v.bgra(), v.w as u32, v.h as u32)?;
        if t.twice {
            // only the top copy: its words map back to the blob
            for line in &mut read.lines {
                line.words
                    .retain(|w| w.y + w.height / 2.0 - PAD as f64 <= top);
            }
            read.lines.retain(|l| !l.words.is_empty());
        }
        if read.find(wanted).is_empty() {
            continue;
        }
        // back: off the margin, down in size, turned back, into the picture
        let up = t.up;
        let (ox, oy) = (cut.w as f64 / 2.0, cut.h as f64 / 2.0);
        let (s, c) = b.tilt.to_radians().sin_cos();
        for line in read.lines {
            for mut w in line.words {
                let px = (w.x + w.width / 2.0 - PAD as f64) / up - ox;
                let py = (w.y + w.height / 2.0 - PAD as f64) / up - oy;
                w.width /= up;
                w.height /= up;
                w.x = x as f64 + ox + px * c - py * s - w.width / 2.0;
                w.y = y as f64 + oy + px * s + py * c - w.height / 2.0;
                out.push(w);
            }
        }
        break;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::{OcrLine, OcrResult};

    /// A light picture with dark letters: each an "n" of 3 px strokes in the box given (a solid
    /// block would darken its surroundings' average and drag a halo of background in with it).
    fn picture(w: usize, h: usize, letters: &[(usize, usize, usize, usize)]) -> Grey {
        let mut p = vec![240.0; w * h];
        for &(x, y, lw, lh) in letters {
            for yy in y..y + lh {
                for xx in x..x + lw {
                    if xx < x + 3 || xx + 3 >= x + lw || yy < y + 3 {
                        p[yy * w + xx] = 20.0;
                    }
                }
            }
        }
        Grey { p, w, h }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() <= 2.0
    }

    fn word(text: &str, x: f64, y: f64, w: f64, h: f64) -> OcrResult {
        OcrResult {
            lines: vec![OcrLine {
                text: text.into(),
                words: vec![OcrWord {
                    text: text.into(),
                    x,
                    y,
                    width: w,
                    height: h,
                }],
            }],
            language: "en-US".into(),
        }
    }

    #[test]
    fn letters_side_by_side_make_one_word() {
        // four letters 20 px tall with 6 px gaps, and a lone dot that is no word
        let g = picture(
            300,
            120,
            &[
                (40, 50, 12, 20),
                (58, 50, 12, 20),
                (76, 50, 12, 20),
                (94, 50, 12, 20),
                (250, 10, 3, 3),
            ],
        );
        let b = blobs(&g, 1.0);
        assert_eq!(b.len(), 1, "{b:?}");
        let b = &b[0];
        assert!(
            near(b.x0, 40.0) && near(b.y0, 50.0) && near(b.x1, 105.0) && near(b.y1, 69.0),
            "{b:?}"
        );
        assert!(b.tilt.abs() < 0.01);
    }

    #[test]
    fn far_apart_words_stay_apart_and_slanted_letters_give_the_tilt() {
        // each letter 4 px lower than the last: a word tilted clockwise
        let g = picture(
            400,
            160,
            &[
                (20, 40, 12, 20),
                (38, 44, 12, 20),
                (56, 48, 12, 20),
                (250, 100, 12, 20),
                (268, 100, 12, 20),
            ],
        );
        let b = blobs(&g, 1.0);
        assert_eq!(b.len(), 2, "{b:?}");
        let tilted = b.iter().find(|b| b.x0 < 100.0).unwrap();
        let want = (4.0f64 / 18.0).atan().to_degrees();
        assert!((tilted.tilt - want).abs() < 0.5, "{}", tilted.tilt);
    }

    #[test]
    fn a_word_that_touches_itself_is_still_a_word() {
        // Impact's letters often run together: one piece three times as wide as tall
        let g = picture(200, 100, &[(30, 40, 60, 20)]);
        let mut g = g;
        // a stroke across the middle, so it is one piece of ink rather than a frame
        for x in 30..90 {
            g.p[50 * 200 + x] = 20.0;
        }
        assert_eq!(blobs(&g, 1.0).len(), 1);
    }

    #[test]
    fn keeps_only_tries_that_match_and_maps_them_back() {
        let g = picture(300, 120, &[(100, 50, 12, 20), (118, 50, 12, 20)]);
        let want = OcrQuery::parse("Save").unwrap();
        let mut calls = 0;
        // the engine says "Save" over the middle of whatever it is shown
        let mut engine = |_: &[u8], w: u32, h: u32| {
            calls += 1;
            Ok(word(
                "Save",
                w as f64 / 2.0 - 20.0,
                h as f64 / 2.0 - 10.0,
                40.0,
                20.0,
            ))
        };
        let tries = [
            Try::new(2.0, true, 1.0, false),
            Try::new(1.5, true, 1.0, false),
        ];
        let words = rescue_with(&g, 1.0, &want, &mut engine, &tries).unwrap();
        assert_eq!(calls, 1, "stops at the first try that matches");
        assert_eq!(words.len(), 1);
        let (cx, cy) = (
            words[0].x + words[0].width / 2.0,
            words[0].y + words[0].height / 2.0,
        );
        // the blob's centre: (100 + 129) / 2, (50 + 69) / 2
        assert!(near(cx, 114.5) && near(cy, 59.5), "{cx},{cy}");
        assert!((words[0].width - 20.0).abs() < 1e-9, "sizes come back down");
    }

    #[test]
    fn reading_blobs_at_once_finds_the_same_words_in_the_same_order() {
        // six words, far apart, each two letters
        let mut letters = Vec::new();
        for i in 0..6 {
            let (x, y) = (40 + (i % 3) * 200, 40 + (i / 3) * 120);
            letters.push((x, y, 12, 20));
            letters.push((x + 18, y, 12, 20));
        }
        let g = picture(700, 260, &letters);
        let want = OcrQuery::parse("Save").unwrap();
        // blobs take different numbers of reads, so they finish out of order
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let engine = |_: &[u8], w: u32, h: u32| {
            reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // some cut-outs read, some do not, by their size
            let text = if (w + h).is_multiple_of(2) {
                "Save"
            } else {
                "Sane"
            };
            Ok(word(
                text,
                w as f64 / 2.0 - 20.0,
                h as f64 / 2.0 - 10.0,
                40.0,
                20.0,
            ))
        };
        let mut one = |px: &[u8], w: u32, h: u32| engine(px, w, h);
        let alone = rescue(&g, 1.0, &want, &mut one).unwrap();
        let n_alone = reads.swap(0, std::sync::atomic::Ordering::Relaxed);
        let together = rescue_parallel(&g, 1.0, &want, &engine, 4).unwrap();
        assert_eq!(
            reads.load(std::sync::atomic::Ordering::Relaxed),
            n_alone,
            "same reads"
        );
        assert_eq!(alone.len(), together.len());
        assert!(!alone.is_empty());
        for (a, b) in alone.iter().zip(&together) {
            assert!(near(a.x, b.x) && near(a.y, b.y) && a.text == b.text);
        }
    }

    #[test]
    fn an_engine_error_while_reading_at_once_is_returned() {
        let g = picture(
            700,
            140,
            &[
                (40, 40, 12, 20),
                (58, 40, 12, 20),
                (440, 40, 12, 20),
                (458, 40, 12, 20),
            ],
        );
        let want = OcrQuery::parse("Save").unwrap();
        let engine =
            |_: &[u8], _: u32, _: u32| -> Result<OcrResult> { anyhow::bail!("engine gone") };
        let e = rescue_parallel(&g, 1.0, &want, &engine, 2).unwrap_err();
        assert!(e.to_string().contains("engine gone"));
    }

    #[test]
    fn shown_twice_only_the_top_copy_counts_and_maps_back() {
        let g = picture(300, 120, &[(100, 50, 12, 20), (118, 50, 12, 20)]);
        let want = OcrQuery::parse("Save").unwrap();
        let up = 2.0;
        // the engine reads both copies: the cut-out is 2.5 copies high (the gap is half one)
        let mut engine = |_: &[u8], w: u32, h: u32| {
            let copy = (h as f64 - 2.0 * PAD as f64) / 2.5;
            let mut r = word(
                "Save",
                w as f64 / 2.0 - 20.0,
                PAD as f64 + copy / 2.0 - 10.0,
                40.0,
                20.0,
            );
            let low = PAD as f64 + 2.0 * copy;
            r.lines.push(
                word("Save", w as f64 / 2.0 - 20.0, low - 10.0, 40.0, 20.0)
                    .lines
                    .remove(0),
            );
            Ok(r)
        };
        let words = rescue_with(
            &g,
            1.0,
            &want,
            &mut engine,
            &[Try::new(up, true, 1.0, true)],
        )
        .unwrap();
        assert_eq!(words.len(), 1, "the bottom copy is dropped");
        let (cx, cy) = (
            words[0].x + words[0].width / 2.0,
            words[0].y + words[0].height / 2.0,
        );
        assert!(
            (cx - 114.5).abs() < 1.0 && (cy - 59.5).abs() < 1.0,
            "{cx},{cy}"
        );
    }

    #[test]
    fn a_bottom_copy_alone_is_not_a_match() {
        let g = picture(300, 120, &[(100, 50, 12, 20), (118, 50, 12, 20)]);
        let want = OcrQuery::parse("Save").unwrap();
        let mut engine = |_: &[u8], w: u32, h: u32| {
            Ok(word(
                "Save",
                w as f64 / 2.0 - 20.0,
                h as f64 - PAD as f64 - 25.0,
                40.0,
                20.0,
            ))
        };
        let tries = [Try::new(2.0, true, 1.0, true)];
        assert!(
            rescue_with(&g, 1.0, &want, &mut engine, &tries)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn tries_parse_from_their_short_names() {
        assert_eq!(Try::parse("2n"), Some(Try::new(2.0, true, 1.0, false)));
        assert_eq!(Try::parse("1.5p"), Some(Try::new(1.5, false, 1.0, false)));
        assert_eq!(Try::parse("2ng0.5t"), Some(Try::new(2.0, true, 0.5, true)));
        assert_eq!(Try::parse("2nt"), Some(Try::new(2.0, true, 1.0, true)));
        assert_eq!(Try::parse("2x"), None);
        assert_eq!(Try::parse("n"), None);
    }

    #[test]
    fn a_reading_that_does_not_match_adds_nothing() {
        let g = picture(300, 120, &[(100, 50, 12, 20), (118, 50, 12, 20)]);
        // exact: the near-miss "Saved" must not count as "Save"
        let want = OcrQuery::parse("\"Save\"").unwrap();
        let mut calls = 0;
        let mut engine = |_: &[u8], _: u32, _: u32| {
            calls += 1;
            Ok(word("Saved", 10.0, 10.0, 40.0, 20.0))
        };
        assert!(rescue(&g, 1.0, &want, &mut engine).unwrap().is_empty());
        assert_eq!(calls, TRIES.len(), "every try, then gives up");
    }

    #[test]
    fn the_switch_turns_it_off() {
        // SAFETY: tests in this module do not read the variable concurrently except here
        unsafe { std::env::set_var("PNEUMATIC_OCR_RESCUE", "0") };
        assert!(!enabled());
        unsafe { std::env::remove_var("PNEUMATIC_OCR_RESCUE") };
        assert!(enabled());
    }
}
