//! Visual comparison against saved baselines, like Playwright's `toHaveScreenshot`.
//!
//! The first run writes the baseline and fails (so a missing baseline is never a silent pass);
//! later runs compare pixel by pixel with a perceptual colour distance (YIQ, the same idea as
//! pixelmatch) and fail when more pixels differ than allowed. On a mismatch the expected,
//! actual and diff images are written to the results folder.
//!
//! Set `PNEUMATIC_UPDATE_SNAPSHOTS=1` (or `ScreenshotOptions::update`, or the runner's
//! `--update-baselines`) to accept the current look; only do that on purpose.
//! Baselines depend on the OS, fonts and browser version: keep one set per platform.
//!
//! **Masks and personal data.** Masked elements are covered with a solid box *before* the
//! capture, so baselines, actual and diff images never hold what was under them. With
//! [`ScreenshotOptions::strict_masks`] (the default) a mask selector that covers nothing
//! visible fails the check before anything is captured or written: a renamed selector cannot
//! quietly let a date of birth or a record number into a baseline. Mask by locator (`time`,
//! `role=cell[name=/Record no/]`, `[data-testid=customer-name]`...), and add
//! [`ScreenshotOptions::mask_dynamic`] for clocks, timers, progress bars and spinners.
//!
//! **Stable captures.** Before capturing, [`ScreenshotOptions::stabilize`] waits for web
//! fonts, for the Blazor circuit on Blazor pages, and for two animation frames; animations,
//! transitions and the text caret are switched off, and [`ScreenshotOptions::viewport`] fixes
//! the page size at pixel ratio 1 (so zoom and screen scaling do not change the image).
//!
//! **Tolerance.** Pixels that differ only by anti-aliasing (font and edge smoothing) are not
//! counted ([`ScreenshotOptions::ignore_anti_aliasing`], pixelmatch's method), and changed
//! areas smaller than [`ScreenshotOptions::min_region_pixels`] are ignored, so a one-pixel
//! shift does not fail a check while a changed word still does.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};

use crate::tab::Tab;

#[derive(Debug, Clone)]
pub struct ScreenshotOptions {
    pub full_page: bool,
    /// Selectors to cover with a solid box (dates, avatars, anything that changes every run).
    pub mask: Vec<String>,
    pub mask_color: String,
    /// Per-pixel colour distance allowed, 0 (exact) to 1 (anything). Playwright uses 0.2.
    pub threshold: f64,
    /// How many differing pixels still pass.
    pub max_diff_pixels: usize,
    /// Share of differing pixels that still passes (0.0 to 1.0); checked with
    /// `max_diff_pixels`, either one passing is enough.
    pub max_diff_pixel_ratio: Option<f64>,
    /// Stop CSS animations and transitions before the capture.
    pub disable_animations: bool,
    pub hide_caret: bool,
    /// Where baselines live. Default: `PNEUMATIC_SNAPSHOT_DIR` or `__screenshots__`.
    pub snapshot_dir: PathBuf,
    /// Where expected/actual/diff images go on failure. Default: `PNEUMATIC_RESULTS_DIR` or
    /// `test-results`.
    pub results_dir: PathBuf,
    /// Overwrite the baseline with the current screenshot instead of comparing.
    pub update: bool,
    /// Keep re-capturing until the page stops changing and matches, up to this long.
    pub timeout: Duration,
    /// Do not count pixels that differ only by anti-aliasing. Default true.
    pub ignore_anti_aliasing: bool,
    /// Ignore changed areas (pixels touching each other) smaller than this. 0 counts every
    /// pixel.
    pub min_region_pixels: usize,
    /// Fail before capturing when a mask selector covers nothing visible, so nothing it was
    /// meant to hide can reach a baseline. Default true.
    pub strict_masks: bool,
    /// Also mask common changing content ([`DYNAMIC_MASKS`]) where it is on the page.
    pub mask_dynamic: bool,
    /// Wait for web fonts, the Blazor circuit (on Blazor pages) and two frames. Default true.
    pub stabilize: bool,
    /// Fix the page size in CSS pixels at pixel ratio 1 for the capture, then restore it.
    pub viewport: Option<(u32, u32)>,
}

/// Content that changes every run: clocks, timers, progress bars and spinners. Masked when
/// [`ScreenshotOptions::mask_dynamic`] is on (not strict: most pages have none of them).
pub const DYNAMIC_MASKS: &[&str] = &[
    "time",
    "[role=timer]",
    "[role=progressbar]",
    "[aria-busy=true]",
    "progress",
    "[class*=spinner]",
    "[class*=loading]",
    "[data-dynamic]",
];

impl Default for ScreenshotOptions {
    fn default() -> Self {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Self {
            full_page: false,
            mask: Vec::new(),
            mask_color: "#FF00FF".into(),
            threshold: 0.2,
            max_diff_pixels: 0,
            max_diff_pixel_ratio: None,
            disable_animations: true,
            hide_caret: true,
            snapshot_dir: env("PNEUMATIC_SNAPSHOT_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("__screenshots__")),
            results_dir: env("PNEUMATIC_RESULTS_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("test-results")),
            update: env("PNEUMATIC_UPDATE_SNAPSHOTS").is_some_and(|v| v != "0" && v != "false"),
            timeout: Duration::from_secs(5),
            ignore_anti_aliasing: true,
            min_region_pixels: 0,
            strict_masks: true,
            mask_dynamic: false,
            stabilize: true,
            viewport: None,
        }
    }
}

/// A decoded RGBA image.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn decode(png_bytes: &[u8]) -> Result<Self> {
        let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
        dec.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = dec.read_info().context("not a PNG")?;
        let mut buf = vec![
            0;
            reader
                .output_buffer_size()
                .ok_or_else(|| anyhow!("PNG too large"))?
        ];
        let info = reader.next_frame(&mut buf)?;
        buf.truncate(info.buffer_size());
        let (w, h) = (info.width, info.height);
        let px = (w * h) as usize;
        let rgba = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|c| [c[0], c[1], c[2], 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => buf
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|c| [c[0], c[0], c[0], c[1]])
                .collect(),
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => bail!("indexed PNG was not expanded"),
        };
        if rgba.len() != px * 4 {
            bail!("unexpected PNG layout");
        }
        Ok(Self {
            width: w,
            height: h,
            rgba,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.width, self.height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header()?;
            w.write_image_data(&self.rgba)?;
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct Diff {
    pub diff_pixels: usize,
    pub total_pixels: usize,
    /// Expected image greyed out, differing pixels in red; `None` when sizes differ.
    pub diff_image: Option<Image>,
    pub size_mismatch: Option<((u32, u32), (u32, u32))>,
    /// pixels that differed only by anti-aliasing (not counted; yellow in the diff)
    pub anti_aliased: usize,
    /// pixels in changed areas below `min_region_pixels` (not counted; orange in the diff)
    pub small_regions: usize,
    /// changed areas that were counted
    pub regions: usize,
}

impl Diff {
    pub fn ratio(&self) -> f64 {
        if self.total_pixels == 0 {
            0.0
        } else {
            self.diff_pixels as f64 / self.total_pixels as f64
        }
    }
    pub fn passes(&self, opts: &ScreenshotOptions) -> bool {
        if self.size_mismatch.is_some() {
            return false;
        }
        self.diff_pixels <= opts.max_diff_pixels
            || opts.max_diff_pixel_ratio.is_some_and(|r| self.ratio() <= r)
    }
}

const MAX_YIQ_DELTA: f64 = 35215.0;

fn blend(c: u8, a: f64) -> f64 {
    255.0 + (c as f64 - 255.0) * a
}

/// Perceived colour difference of two RGBA pixels (pixelmatch's YIQ formula), 0..35215.
pub fn color_delta(a: &[u8], b: &[u8]) -> f64 {
    if a == b {
        return 0.0;
    }
    let (aa, ba) = (a[3] as f64 / 255.0, b[3] as f64 / 255.0);
    let (r1, g1, b1) = (blend(a[0], aa), blend(a[1], aa), blend(a[2], aa));
    let (r2, g2, b2) = (blend(b[0], ba), blend(b[1], ba), blend(b[2], ba));
    let y = |r: f64, g: f64, b: f64| r * 0.29889531 + g * 0.58662247 + b * 0.11448223;
    let i = |r: f64, g: f64, b: f64| r * 0.59597799 - g * 0.2741761 - b * 0.32180189;
    let q = |r: f64, g: f64, b: f64| r * 0.21147017 - g * 0.52261711 + b * 0.31114694;
    let dy = y(r1, g1, b1) - y(r2, g2, b2);
    let di = i(r1, g1, b1) - i(r2, g2, b2);
    let dq = q(r1, g1, b1) - q(r2, g2, b2);
    0.5053 * dy * dy + 0.299 * di * di + 0.1957 * dq * dq
}

/// Compare two images, counting every pixel over `threshold` (0..1 like Playwright's).
pub fn compare(expected: &Image, actual: &Image, threshold: f64) -> Diff {
    compare_with(expected, actual, threshold, false, 0)
}

/// Compare with the tolerance of `opts`: anti-aliased pixels and small changed areas are left
/// out of the count.
pub fn compare_opts(expected: &Image, actual: &Image, opts: &ScreenshotOptions) -> Diff {
    compare_with(
        expected,
        actual,
        opts.threshold,
        opts.ignore_anti_aliasing,
        opts.min_region_pixels,
    )
}

/// The brightness (Y of YIQ) of an RGBA pixel blended on white.
fn luma(p: &[u8]) -> f64 {
    let a = p[3] as f64 / 255.0;
    blend(p[0], a) * 0.29889531 + blend(p[1], a) * 0.58662247 + blend(p[2], a) * 0.11448223
}

fn px(img: &Image, x: u32, y: u32) -> &[u8] {
    let i = ((y * img.width + x) * 4) as usize;
    &img.rgba[i..i + 4]
}

/// Whether the pixel at (x, y) has more than two identical neighbours (pixelmatch).
fn many_siblings(img: &Image, x1: u32, y1: u32) -> bool {
    let (x0, y0) = (x1.saturating_sub(1), y1.saturating_sub(1));
    let (x2, y2) = ((x1 + 1).min(img.width - 1), (y1 + 1).min(img.height - 1));
    let mut zeroes = u32::from(x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2);
    let me = px(img, x1, y1);
    for x in x0..=x2 {
        for y in y0..=y2 {
            if (x, y) != (x1, y1) && px(img, x, y) == me {
                zeroes += 1;
                if zeroes > 2 {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether the pixel at (x, y) of `img` looks like anti-aliasing: it sits between a darker and
/// a brighter neighbour, one of which is part of a flat area in both images (pixelmatch).
fn anti_aliased(img: &Image, other: &Image, x1: u32, y1: u32) -> bool {
    let (x0, y0) = (x1.saturating_sub(1), y1.saturating_sub(1));
    let (x2, y2) = ((x1 + 1).min(img.width - 1), (y1 + 1).min(img.height - 1));
    let mut zeroes = u32::from(x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2);
    let me = luma(px(img, x1, y1));
    let (mut min, mut max) = (0.0f64, 0.0f64);
    let (mut min_at, mut max_at) = ((0, 0), (0, 0));
    for x in x0..=x2 {
        for y in y0..=y2 {
            if (x, y) == (x1, y1) {
                continue;
            }
            let delta = me - luma(px(img, x, y));
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if delta < min {
                min = delta;
                min_at = (x, y);
            } else if delta > max {
                max = delta;
                max_at = (x, y);
            }
        }
    }
    if min == 0.0 || max == 0.0 {
        return false;
    }
    (many_siblings(img, min_at.0, min_at.1) && many_siblings(other, min_at.0, min_at.1))
        || (many_siblings(img, max_at.0, max_at.1) && many_siblings(other, max_at.0, max_at.1))
}

fn compare_with(
    expected: &Image,
    actual: &Image,
    threshold: f64,
    ignore_aa: bool,
    min_region: usize,
) -> Diff {
    if (expected.width, expected.height) != (actual.width, actual.height) {
        return Diff {
            diff_pixels: (expected.width * expected.height).max(actual.width * actual.height)
                as usize,
            total_pixels: (expected.width * expected.height) as usize,
            diff_image: None,
            size_mismatch: Some((
                (expected.width, expected.height),
                (actual.width, actual.height),
            )),
            anti_aliased: 0,
            small_regions: 0,
            regions: 0,
        };
    }
    let max = MAX_YIQ_DELTA * threshold.clamp(0.0, 1.0) * threshold.clamp(0.0, 1.0);
    let (w, h) = (expected.width, expected.height);
    // 0 same, 1 changed, 2 anti-aliasing, 3 small area
    let mut mark = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            if color_delta(px(expected, x, y), px(actual, x, y)) > max {
                mark[i] = if ignore_aa
                    && (anti_aliased(expected, actual, x, y)
                        || anti_aliased(actual, expected, x, y))
                {
                    2
                } else {
                    1
                };
            }
        }
    }
    // changed areas: pixels touching each other (8 ways)
    let mut regions = 0;
    let mut small = 0;
    let mut seen = vec![false; mark.len()];
    for start in 0..mark.len() {
        if mark[start] != 1 || seen[start] {
            continue;
        }
        let mut area = vec![start];
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(i) = stack.pop() {
            let (x, y) = ((i as u32) % w, (i as u32) / w);
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                        continue;
                    }
                    let j = (ny as u32 * w + nx as u32) as usize;
                    if mark[j] == 1 && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                        area.push(j);
                    }
                }
            }
        }
        if area.len() < min_region {
            small += area.len();
            for i in area {
                mark[i] = 3;
            }
        } else {
            regions += 1;
        }
    }
    let mut out = Vec::with_capacity(expected.rgba.len());
    let mut n = 0;
    let mut aa = 0;
    for (e, m) in expected.rgba.as_chunks::<4>().0.iter().zip(&mark) {
        match m {
            1 => {
                n += 1;
                out.extend_from_slice(&[255, 0, 0, 255]);
            }
            2 => {
                aa += 1;
                out.extend_from_slice(&[255, 255, 0, 255]);
            }
            3 => out.extend_from_slice(&[255, 165, 0, 255]),
            _ => {
                // faded grey copy of the expected pixel, so the red stands out
                let g = (blend(e[0], e[3] as f64 / 255.0) * 0.3
                    + blend(e[1], e[3] as f64 / 255.0) * 0.59
                    + blend(e[2], e[3] as f64 / 255.0) * 0.11)
                    / 255.0;
                let v = (255.0 + (g * 255.0 - 255.0) * 0.1) as u8;
                out.extend_from_slice(&[v, v, v, 255]);
            }
        }
    }
    Diff {
        diff_pixels: n,
        total_pixels: (w * h) as usize,
        diff_image: Some(Image {
            width: w,
            height: h,
            rgba: out,
        }),
        size_mismatch: None,
        anti_aliased: aa,
        small_regions: small,
        regions,
    }
}

/// Keep only file-name-safe characters; `name` may use `/` for sub-folders.
pub fn sanitize(name: &str) -> String {
    let base = name.strip_suffix(".png").unwrap_or(name);
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let parts: Vec<&str> = clean
        .split('/')
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .collect();
    parts.join("/")
}

/// Compare `actual` PNG bytes with the baseline `name`, writing files as described in the
/// module docs. Separate from the browser so it can be tested on its own.
pub fn assert_png(actual_png: &[u8], name: &str, opts: &ScreenshotOptions) -> Result<()> {
    let name = sanitize(name);
    if name.is_empty() {
        bail!("screenshot name is empty");
    }
    let baseline = opts.snapshot_dir.join(format!("{name}.png"));
    if opts.update {
        write(&baseline, actual_png)?;
        return Ok(());
    }
    if !baseline.exists() {
        write(&baseline, actual_png)?;
        bail!(
            "no baseline for `{name}` yet; wrote {}. Check it and run again",
            baseline.display()
        );
    }
    let expected = Image::decode(&std::fs::read(&baseline)?)
        .with_context(|| format!("reading baseline {}", baseline.display()))?;
    let actual = Image::decode(actual_png)?;
    let diff = compare_opts(&expected, &actual, opts);
    if diff.passes(opts) {
        return Ok(());
    }
    let out = |kind: &str| opts.results_dir.join(format!("{name}-{kind}.png"));
    write(&out("expected"), &std::fs::read(&baseline)?)?;
    write(&out("actual"), actual_png)?;
    if let Some(d) = &diff.diff_image {
        write(&out("diff"), &d.encode()?)?;
    }
    if let Some((e, a)) = diff.size_mismatch {
        bail!(
            "screenshot `{name}` is {}x{}, baseline is {}x{}; images in {}",
            a.0,
            a.1,
            e.0,
            e.1,
            opts.results_dir.display()
        );
    }
    let mut ignored = Vec::new();
    if diff.anti_aliased > 0 {
        ignored.push(format!("{} anti-aliased", diff.anti_aliased));
    }
    if diff.small_regions > 0 {
        ignored.push(format!("{} in small areas", diff.small_regions));
    }
    let ignored = if ignored.is_empty() {
        String::new()
    } else {
        format!(" (not counted: {})", ignored.join(", "))
    };
    bail!(
        "screenshot `{name}` differs from the baseline: {} pixels ({:.2}%) in {} area(s) over \
         threshold {}{ignored}; expected, actual and diff images in {}",
        diff.diff_pixels,
        diff.ratio() * 100.0,
        diff.regions,
        opts.threshold,
        opts.results_dir.display()
    )
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Wait (within `deadline`) for web fonts, the Blazor circuit on Blazor pages, and two
/// animation frames. Best effort: a page without them goes on at once.
async fn settle(tab: &Tab, deadline: Instant) {
    let left = deadline.saturating_duration_since(Instant::now());
    let _ = tokio::time::timeout(left / 2, tab.helpers("L.settleForShot()")).await;
    if let Ok(st) = tab.blazor_state().await
        && st.blazor
        && st.hooked
    {
        let o = crate::blazor::BlazorWait {
            timeout: Some(deadline.saturating_duration_since(Instant::now()) / 2),
            ..Default::default()
        };
        let _ = tab.wait_for_blazor(&o).await;
    }
}

async fn capture_stable(
    tab: &Tab,
    selector: Option<&str>,
    opts: &ScreenshotOptions,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut prev: Option<Vec<u8>> = None;
    loop {
        let shot = match selector {
            Some(s) => tab.element_screenshot(s).await?,
            None => tab.screenshot(opts.full_page).await?,
        };
        if prev.as_ref() == Some(&shot) || Instant::now() >= deadline {
            return Ok(shot);
        }
        prev = Some(shot);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn assert_shot(
    tab: &Tab,
    selector: Option<&str>,
    name: &str,
    opts: &ScreenshotOptions,
) -> Result<()> {
    if let Some((w, h)) = opts.viewport {
        tab.set_viewport(w, h, 1.0, false).await?;
    }
    let result = shot_inner(tab, selector, name, opts).await;
    if opts.viewport.is_some() {
        let _ = tab.clear_viewport().await;
    }
    result
}

/// What a page shows under each mask selector: how many visible elements it covers.
pub async fn mask_coverage(tab: &Tab, masks: &[String]) -> Result<Vec<(String, u64)>> {
    let v = tab
        .helpers(&format!("L.maskCounts({})", serde_json::to_string(masks)?))
        .await?;
    Ok(masks
        .iter()
        .zip(v.as_array().cloned().unwrap_or_default())
        .map(|(m, n)| (m.clone(), n.as_u64().unwrap_or(0)))
        .collect())
}

/// The mask selectors that cover nothing visible (for `strict_masks`).
pub fn uncovered(coverage: &[(String, u64)]) -> Vec<String> {
    coverage
        .iter()
        .filter(|(_, n)| *n == 0)
        .map(|(m, _)| m.clone())
        .collect()
}

async fn shot_inner(
    tab: &Tab,
    selector: Option<&str>,
    name: &str,
    opts: &ScreenshotOptions,
) -> Result<()> {
    let deadline = Instant::now() + opts.timeout;
    if opts.stabilize {
        settle(tab, deadline).await;
    }
    if opts.strict_masks && !opts.mask.is_empty() {
        let missing = uncovered(&mask_coverage(tab, &opts.mask).await?);
        if !missing.is_empty() {
            bail!(
                "screenshot `{}` not taken: mask {} covers nothing visible, so what it should \
                 hide could reach the images; nothing was captured or written. Fix the \
                 selector, or turn strict_masks off for masks that are not always there",
                sanitize(name),
                missing
                    .iter()
                    .map(|m| format!("`{m}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    let mut masks = opts.mask.clone();
    if opts.mask_dynamic {
        masks.extend(DYNAMIC_MASKS.iter().map(|m| m.to_string()));
    }
    let masks = serde_json::to_string(&masks)?;
    let color = serde_json::to_string(&opts.mask_color)?;
    tab.helpers(&format!(
        "L.prepareScreenshot({masks}, {color}, {}, {})",
        opts.hide_caret, opts.disable_animations
    ))
    .await?;
    let result = async {
        loop {
            let png = capture_stable(tab, selector, opts, deadline).await?;
            let r = assert_png(&png, name, opts);
            // a missing baseline or an update is final; a mismatch is retried until the
            // deadline in case the page was still settling
            let retry = r.as_ref().err().is_some_and(|e| {
                e.to_string().contains("differs") || e.to_string().contains("baseline is")
            });
            if !retry || Instant::now() >= deadline {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    .await;
    let _ = tab.helpers("L.unprepareScreenshot()").await;
    result
}

pub async fn assert_page_screenshot(tab: &Tab, name: &str, opts: &ScreenshotOptions) -> Result<()> {
    assert_shot(tab, None, name, opts).await
}

pub async fn assert_element_screenshot(
    tab: &Tab,
    selector: &str,
    name: &str,
    opts: &ScreenshotOptions,
) -> Result<()> {
    assert_shot(tab, Some(selector), name, opts).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 4]) -> Image {
        Image {
            width: w,
            height: h,
            rgba: (0..w * h).flat_map(|_| c).collect(),
        }
    }

    fn opts(dir: &Path) -> ScreenshotOptions {
        ScreenshotOptions {
            snapshot_dir: dir.join("snaps"),
            results_dir: dir.join("results"),
            update: false,
            ..Default::default()
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pneumatic-visual-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn png_round_trip() {
        let img = solid(3, 2, [10, 20, 30, 255]);
        let back = Image::decode(&img.encode().unwrap()).unwrap();
        assert_eq!(img, back);
    }

    #[test]
    fn identical_and_near_identical_pass() {
        let a = solid(4, 4, [200, 200, 200, 255]);
        assert_eq!(compare(&a, &a, 0.2).diff_pixels, 0);
        let b = solid(4, 4, [201, 200, 199, 255]);
        assert_eq!(
            compare(&a, &b, 0.2).diff_pixels,
            0,
            "tiny shift is under threshold"
        );
        assert_eq!(compare(&a, &b, 0.0).diff_pixels, 16, "threshold 0 is exact");
    }

    #[test]
    fn counts_changed_pixels_and_marks_them_red() {
        let a = solid(4, 4, [255, 255, 255, 255]);
        let mut b = a.clone();
        b.rgba[0..4].copy_from_slice(&[0, 0, 0, 255]);
        b.rgba[4..8].copy_from_slice(&[0, 0, 255, 255]);
        let d = compare(&a, &b, 0.2);
        assert_eq!(d.diff_pixels, 2);
        assert_eq!(&d.diff_image.unwrap().rgba[0..4], &[255, 0, 0, 255]);
        let mut o = ScreenshotOptions {
            max_diff_pixels: 1,
            ..Default::default()
        };
        assert!(!d_pass(&a, &b, &o));
        o.max_diff_pixels = 2;
        assert!(d_pass(&a, &b, &o));
        o.max_diff_pixels = 0;
        o.max_diff_pixel_ratio = Some(0.125);
        assert!(d_pass(&a, &b, &o), "2/16 = 0.125");
    }

    fn d_pass(a: &Image, b: &Image, o: &ScreenshotOptions) -> bool {
        compare(a, b, o.threshold).passes(o)
    }

    #[test]
    fn size_mismatch_always_fails() {
        let d = compare(&solid(2, 2, [0; 4]), &solid(3, 2, [0; 4]), 1.0);
        assert!(d.size_mismatch.is_some());
        let o = ScreenshotOptions {
            max_diff_pixel_ratio: Some(1.0),
            ..Default::default()
        };
        assert!(!d.passes(&o));
    }

    #[test]
    fn transparent_pixels_blend_with_white() {
        assert_eq!(color_delta(&[0, 0, 0, 0], &[255, 255, 255, 255]), 0.0);
        assert!(color_delta(&[0, 0, 0, 255], &[255, 255, 255, 255]) > 30000.0);
    }

    #[test]
    fn sanitize_blocks_path_escape() {
        assert_eq!(sanitize("../../etc/passwd"), "etc/passwd");
        assert_eq!(sanitize("login page.png"), "login-page");
        assert_eq!(sanitize("forms/login"), "forms/login");
    }

    #[test]
    fn first_run_writes_baseline_and_fails_then_passes() {
        let d = tmp("first");
        let o = opts(&d);
        let png = solid(5, 5, [1, 2, 3, 255]).encode().unwrap();
        let e = assert_png(&png, "home", &o).unwrap_err().to_string();
        assert!(e.contains("no baseline"), "{e}");
        assert!(d.join("snaps/home.png").exists());
        assert_png(&png, "home", &o).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mismatch_writes_expected_actual_diff() {
        let d = tmp("mismatch");
        let o = opts(&d);
        let a = solid(5, 5, [255, 255, 255, 255]).encode().unwrap();
        let b = solid(5, 5, [0, 0, 0, 255]).encode().unwrap();
        let _ = assert_png(&a, "card", &o);
        let e = assert_png(&b, "card", &o).unwrap_err().to_string();
        assert!(e.contains("25 pixels"), "{e}");
        for f in ["card-expected.png", "card-actual.png", "card-diff.png"] {
            assert!(d.join("results").join(f).exists(), "{f}");
        }
        let up = ScreenshotOptions {
            update: true,
            ..opts(&d)
        };
        assert_png(&b, "card", &up).unwrap();
        assert_png(&b, "card", &o).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn anti_aliased_edge_is_not_counted_but_a_new_block_is() {
        // a dark bar on white; in the new image one edge pixel turns grey, the way font
        // smoothing shifts by a fraction of a pixel
        let mut a = solid(8, 8, [255, 255, 255, 255]);
        for y in 2..6 {
            for x in 2..4 {
                let i = ((y * 8 + x) * 4) as usize;
                a.rgba[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
        let mut b = a.clone();
        let i = ((3 * 8 + 4) * 4) as usize;
        b.rgba[i..i + 4].copy_from_slice(&[128, 128, 128, 255]);
        let plain = compare(&a, &b, 0.1);
        assert_eq!(plain.diff_pixels, 1);
        let o = ScreenshotOptions {
            threshold: 0.1,
            ..Default::default()
        };
        let smooth = compare_opts(&a, &b, &o);
        assert_eq!((smooth.diff_pixels, smooth.anti_aliased), (0, 1));
        assert!(smooth.passes(&o));
        assert_eq!(
            &smooth.diff_image.unwrap().rgba[i..i + 4],
            &[255, 255, 0, 255]
        );

        // a whole new block is still a change
        let mut c = a.clone();
        for y in 5..8 {
            for x in 5..8 {
                let i = ((y * 8 + x) * 4) as usize;
                c.rgba[i..i + 4].copy_from_slice(&[0, 0, 200, 255]);
            }
        }
        let d = compare_opts(&a, &c, &o);
        assert_eq!((d.diff_pixels, d.regions), (9, 1));
    }

    #[test]
    fn small_areas_are_ignored_large_ones_are_not() {
        let a = solid(10, 10, [255, 255, 255, 255]);
        let mut b = a.clone();
        let dot = |img: &mut Image, x: u32, y: u32| {
            let i = ((y * 10 + x) * 4) as usize;
            img.rgba[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
        };
        dot(&mut b, 0, 0); // a lone pixel
        for x in 3..9 {
            dot(&mut b, x, 6); // a 6-pixel line
        }
        let o = ScreenshotOptions {
            min_region_pixels: 4,
            ..Default::default()
        };
        let d = compare_opts(&a, &b, &o);
        assert_eq!((d.diff_pixels, d.small_regions, d.regions), (6, 1, 1));
        let o = ScreenshotOptions {
            min_region_pixels: 7,
            ..Default::default()
        };
        let d = compare_opts(&a, &b, &o);
        assert_eq!((d.diff_pixels, d.small_regions, d.regions), (0, 7, 0));
        assert!(d.passes(&o));
    }

    #[test]
    fn masks_that_cover_nothing_are_named() {
        let cov = vec![("time".to_string(), 2), ("#record-no".to_string(), 0)];
        assert_eq!(uncovered(&cov), vec!["#record-no".to_string()]);
        let o = ScreenshotOptions::default();
        assert!(o.strict_masks && o.stabilize && o.ignore_anti_aliasing && !o.mask_dynamic);
        assert!(DYNAMIC_MASKS.contains(&"[role=timer]"));
    }
}
