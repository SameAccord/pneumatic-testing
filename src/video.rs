//! Video of a test run, like Playwright's `record_video`: the browser's screencast
//! (`Page.startScreencast`, JPEG frames sent as the page changes) written to a Motion-JPEG AVI
//! file, which Windows' own Media Player, VLC, browsers' players and ffmpeg all open. No ffmpeg
//! or codec is needed: each frame is the JPEG the browser sent, in a small AVI container
//! written here.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab, passed: bool) -> anyhow::Result<()> {
//! use pneumatic::video::{VideoMode, VideoOptions};
//! let mode = VideoMode::RetainOnFailure;
//! tab.start_video(VideoOptions::new("test-results/videos", "discharge_flow")).await?;
//! // ... the test ...
//! if let Some(path) = tab.stop_video(mode.keep(passed)).await? {
//!     println!("video: {}", path.display());
//! }
//! # Ok(()) }
//! ```
//!
//! Timing: the browser sends a frame only when the screen changes, so the file has a fixed
//! frame rate ([`VideoOptions::fps`], 10 by default) and each frame slot shows the last picture
//! sent before it: a page that sat still for 3 seconds plays for 3 seconds. Size: frames are
//! scaled to fit [`VideoOptions::max_width`] x [`VideoOptions::max_height`] (800 x 800 by
//! default) at JPEG quality 60, and recording stops adding frames at [`VideoOptions::max_bytes`]
//! (200 MB by default; AVI files of this kind cannot pass 1 GB). Roughly 15 to 30 MB a minute
//! for an ordinary form at the defaults.
//!
//! Modes ([`VideoMode`]) match the trace modes: `off`, `on`, `retain-on-failure` (record every
//! test, keep the file only when it failed). The test runner's flag will be
//! `--video off|on|retain-on-failure`; until then a test calls [`crate::Tab::start_video`] and
//! [`crate::Tab::stop_video`] itself.
//!
//! Videos are **not masked**: they show the screen as it was, like screenshots in traces. Keep
//! video folders out of version control and use synthetic patient data.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine;
use chromiumoxide::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, CaptureScreenshotParams, EventScreencastFrame,
    ScreencastFrameAckParams, StartScreencastFormat, StartScreencastParams, StopScreencastParams,
};
use futures::StreamExt;
use tokio::task::JoinHandle;

use crate::observe::now;
use crate::tab::Tab;

/// When to record and keep videos (the runner's `--video`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoMode {
    #[default]
    Off,
    On,
    /// record every test, keep the video only when the test failed
    RetainOnFailure,
}

impl VideoMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Some(VideoMode::Off),
            "on" => Some(VideoMode::On),
            "retain-on-failure" => Some(VideoMode::RetainOnFailure),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            VideoMode::Off => "off",
            VideoMode::On => "on",
            VideoMode::RetainOnFailure => "retain-on-failure",
        }
    }
    /// Whether to record at all.
    pub fn records(self) -> bool {
        self != VideoMode::Off
    }
    /// Whether to keep the file of a test that `passed`.
    pub fn keep(self, passed: bool) -> bool {
        match self {
            VideoMode::Off => false,
            VideoMode::On => true,
            VideoMode::RetainOnFailure => !passed,
        }
    }
}

/// Where and how to record.
#[derive(Debug, Clone)]
pub struct VideoOptions {
    /// the folder for the file (created when missing)
    pub dir: PathBuf,
    /// the file name, without `.avi` (characters a file name can't hold become `_`)
    pub name: String,
    /// frames per second in the file, 1 to 30
    pub fps: u32,
    pub max_width: u32,
    pub max_height: u32,
    /// JPEG quality, 1 to 100
    pub quality: u8,
    /// stop adding frames past this size (at most 1 GB)
    pub max_bytes: u64,
}

impl VideoOptions {
    pub fn new(dir: impl Into<PathBuf>, name: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            name: name.into(),
            ..Default::default()
        }
    }
    pub fn path(&self) -> PathBuf {
        let clean: String = self
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let clean = clean.trim_matches('.');
        let clean = if clean.is_empty() { "video" } else { clean };
        self.dir.join(format!("{clean}.avi"))
    }
}

impl Default for VideoOptions {
    fn default() -> Self {
        Self {
            dir: PathBuf::from("test-results/videos"),
            name: "video".into(),
            fps: 10,
            max_width: 800,
            max_height: 800,
            quality: 60,
            max_bytes: 200 * 1024 * 1024,
        }
    }
}

/// AVI 1.0 files are limited to 1 GB in practice.
const AVI_LIMIT: u64 = 1_000_000_000;

/// The width and height in a JPEG's start-of-frame header.
pub fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = b[i + 1];
        // fill bytes, and markers without a length
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        let is_sof = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof && i + 9 <= b.len() {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return Some((w, h));
        }
        if marker == 0xDA {
            return None;
        }
        i += 2 + len;
    }
    None
}

/// Writes a Motion-JPEG AVI (RIFF `AVI `, one `vids`/`MJPG` stream, an `idx1` index). The
/// header is written with the first frame and completed by [`AviWriter::finish`].
pub struct AviWriter {
    path: PathBuf,
    file: Option<BufWriter<File>>,
    fps: u32,
    width: u32,
    height: u32,
    /// (offset from the `movi` tag, size) of each frame
    index: Vec<(u32, u32)>,
    /// file position of the `movi` tag
    movi_tag: u64,
    pos: u64,
    max_bytes: u64,
    largest: u32,
    /// frames left out because the file reached its size cap
    pub dropped: u64,
}

fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn put16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}

// positions of the fields completed at the end (see `header`)
const RIFF_SIZE: u64 = 4;
const AVIH_MAX_BPS: u64 = 36;
const AVIH_TOTAL: u64 = 48;
const AVIH_BUFFER: u64 = 60;
const STRH_LENGTH: u64 = 140;
const STRH_BUFFER: u64 = 144;
const MOVI_SIZE: u64 = 216;
const MOVI_TAG: u64 = 220;
const HEADER_LEN: u64 = 224;

fn header(fps: u32, w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_LEN as usize);
    v.extend_from_slice(b"RIFF");
    put32(&mut v, 0); // completed at the end
    v.extend_from_slice(b"AVI ");
    v.extend_from_slice(b"LIST");
    put32(&mut v, 192);
    v.extend_from_slice(b"hdrl");
    v.extend_from_slice(b"avih");
    put32(&mut v, 56);
    put32(&mut v, 1_000_000 / fps); // microseconds per frame
    put32(&mut v, 0); // max bytes per second, completed
    put32(&mut v, 0); // padding granularity
    put32(&mut v, 0x10); // AVIF_HASINDEX
    put32(&mut v, 0); // total frames, completed
    put32(&mut v, 0); // initial frames
    put32(&mut v, 1); // streams
    put32(&mut v, 0); // suggested buffer size, completed
    put32(&mut v, w);
    put32(&mut v, h);
    for _ in 0..4 {
        put32(&mut v, 0);
    }
    v.extend_from_slice(b"LIST");
    put32(&mut v, 116);
    v.extend_from_slice(b"strl");
    v.extend_from_slice(b"strh");
    put32(&mut v, 56);
    v.extend_from_slice(b"vids");
    v.extend_from_slice(b"MJPG");
    put32(&mut v, 0); // flags
    put16(&mut v, 0); // priority
    put16(&mut v, 0); // language
    put32(&mut v, 0); // initial frames
    put32(&mut v, 1); // scale
    put32(&mut v, fps); // rate: fps / 1
    put32(&mut v, 0); // start
    put32(&mut v, 0); // length in frames, completed
    put32(&mut v, 0); // suggested buffer size, completed
    put32(&mut v, u32::MAX); // quality: default
    put32(&mut v, 0); // sample size: varies
    put16(&mut v, 0);
    put16(&mut v, 0);
    put16(&mut v, w.min(u16::MAX as u32) as u16);
    put16(&mut v, h.min(u16::MAX as u32) as u16);
    v.extend_from_slice(b"strf");
    put32(&mut v, 40);
    put32(&mut v, 40); // BITMAPINFOHEADER size
    put32(&mut v, w);
    put32(&mut v, h);
    put16(&mut v, 1); // planes
    put16(&mut v, 24); // bits per pixel
    v.extend_from_slice(b"MJPG");
    put32(&mut v, w * h * 3);
    put32(&mut v, 0);
    put32(&mut v, 0);
    put32(&mut v, 0);
    put32(&mut v, 0);
    v.extend_from_slice(b"LIST");
    put32(&mut v, 0); // movi size, completed
    v.extend_from_slice(b"movi");
    debug_assert_eq!(v.len() as u64, HEADER_LEN);
    v
}

impl AviWriter {
    pub fn new(path: &Path, fps: u32, max_bytes: u64) -> Self {
        Self {
            path: path.to_path_buf(),
            file: None,
            fps: fps.clamp(1, 30),
            width: 0,
            height: 0,
            index: Vec::new(),
            movi_tag: MOVI_TAG,
            pos: 0,
            max_bytes: max_bytes.min(AVI_LIMIT),
            largest: 0,
            dropped: 0,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn frames(&self) -> usize {
        self.index.len()
    }

    /// The size the first frame set (0 x 0 before it).
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Append one JPEG frame (written as it is).
    pub fn push(&mut self, jpeg: &[u8]) -> Result<()> {
        if self.file.is_none() {
            let (w, h) = jpeg_size(jpeg).ok_or_else(|| anyhow!("not a JPEG frame"))?;
            if let Some(d) = self.path.parent() {
                std::fs::create_dir_all(d)?;
            }
            let f = File::create(&self.path)
                .with_context(|| format!("creating {}", self.path.display()))?;
            let mut f = BufWriter::new(f);
            f.write_all(&header(self.fps, w, h))?;
            self.width = w;
            self.height = h;
            self.pos = HEADER_LEN;
            self.file = Some(f);
        }
        let len = jpeg.len() as u64;
        let padded = len + (len & 1);
        // room left for this chunk and the index entries still to come
        let after = self.pos + 8 + padded + 16 * (self.index.len() as u64 + 1) + 8;
        if after > self.max_bytes {
            self.dropped += 1;
            return Ok(());
        }
        let f = self.file.as_mut().unwrap();
        f.write_all(b"00dc")?;
        f.write_all(&(len as u32).to_le_bytes())?;
        f.write_all(jpeg)?;
        if len & 1 == 1 {
            f.write_all(&[0])?;
        }
        self.index
            .push(((self.pos - self.movi_tag) as u32, len as u32));
        self.pos += 8 + padded;
        self.largest = self.largest.max(len as u32);
        Ok(())
    }

    /// Write the index and complete the header. Returns `false` when no frame was written
    /// (no file exists then).
    pub fn finish(&mut self) -> Result<bool> {
        let Some(mut f) = self.file.take() else {
            return Ok(false);
        };
        let mut idx = Vec::with_capacity(8 + 16 * self.index.len());
        idx.extend_from_slice(b"idx1");
        put32(&mut idx, 16 * self.index.len() as u32);
        for (off, size) in &self.index {
            idx.extend_from_slice(b"00dc");
            put32(&mut idx, 0x10); // AVIIF_KEYFRAME: every MJPEG frame stands alone
            put32(&mut idx, *off);
            put32(&mut idx, *size);
        }
        f.write_all(&idx)?;
        let end = self.pos + idx.len() as u64;
        let at = |f: &mut BufWriter<File>, pos: u64, v: u32| -> Result<()> {
            f.seek(SeekFrom::Start(pos))?;
            f.write_all(&v.to_le_bytes())?;
            Ok(())
        };
        let frames = self.index.len() as u32;
        let buffer = self.largest + 8;
        at(&mut f, RIFF_SIZE, (end - 8) as u32)?;
        at(&mut f, AVIH_MAX_BPS, self.largest.saturating_mul(self.fps))?;
        at(&mut f, AVIH_TOTAL, frames)?;
        at(&mut f, AVIH_BUFFER, buffer)?;
        at(&mut f, STRH_LENGTH, frames)?;
        at(&mut f, STRH_BUFFER, buffer)?;
        at(&mut f, MOVI_SIZE, (self.pos - MOVI_SIZE - 4) as u32)?;
        f.flush()?;
        Ok(true)
    }
}

/// Turns frames that arrive when the screen changes into a fixed frame rate: each slot of
/// `1/fps` seconds shows the last frame that arrived before it ends.
pub struct FrameClock {
    pub writer: AviWriter,
    start: f64,
    /// slots written so far
    next: u64,
    last: Option<Vec<u8>>,
}

impl FrameClock {
    pub fn new(writer: AviWriter, start: f64) -> Self {
        Self {
            writer,
            start,
            next: 0,
            last: None,
        }
    }

    fn slot(&self, t: f64) -> u64 {
        ((t - self.start).max(0.0) * self.writer.fps as f64).floor() as u64
    }

    /// A frame the browser sent at `t` (seconds since the Unix epoch).
    pub fn frame(&mut self, t: f64, jpeg: Vec<u8>) -> Result<()> {
        let s = self.slot(t);
        while self.next < s {
            // before the first frame, the first frame fills in
            let f = self.last.as_ref().unwrap_or(&jpeg).clone();
            self.writer.push(&f)?;
            self.next += 1;
        }
        self.last = Some(jpeg);
        Ok(())
    }

    /// Fill up to `t` with the last frame and close the file. `false` if nothing was recorded.
    pub fn finish(&mut self, t: f64) -> Result<bool> {
        let end = self.slot(t).max(self.next);
        if let Some(last) = self.last.take() {
            while self.next <= end {
                self.writer.push(&last)?;
                self.next += 1;
            }
        }
        self.writer.finish()
    }

    pub fn has_frame(&self) -> bool {
        self.last.is_some() || self.writer.frames() > 0
    }
}

/// A video being recorded by a tab.
pub(crate) struct Recording {
    clock: Arc<Mutex<FrameClock>>,
    task: JoinHandle<()>,
    path: PathBuf,
}

impl Recording {
    /// Close the file without the browser (the tab is being dropped): stop taking frames and
    /// write the index, so what was recorded plays.
    pub(crate) fn abandon(self) {
        self.task.abort();
        if let Ok(mut c) = self.clock.lock()
            && let Err(e) = c.finish(now())
        {
            tracing::debug!("video {}: {e}", self.path.display());
        }
    }
}

impl Tab {
    /// Start recording this tab to `<dir>/<name>.avi` (see [`crate::video`]). Fails if a video
    /// is already being recorded.
    pub async fn start_video(&self, opts: VideoOptions) -> Result<()> {
        if self.addons.video.lock().unwrap().is_some() {
            bail!("this tab is already recording a video");
        }
        let path = opts.path();
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
        }
        let writer = AviWriter::new(&path, opts.fps, opts.max_bytes);
        let clock = Arc::new(Mutex::new(FrameClock::new(writer, now())));
        let mut frames = self.page().event_listener::<EventScreencastFrame>().await?;
        let page = self.page().clone();
        let c2 = clock.clone();
        let p2 = path.clone();
        let task = tokio::spawn(async move {
            while let Some(ev) = frames.next().await {
                // the browser waits for each acknowledgement before sending more
                if let Err(e) = page
                    .execute(ScreencastFrameAckParams::new(ev.session_id))
                    .await
                {
                    tracing::debug!("screencast ack: {e}");
                }
                let b64: &str = ev.data.as_ref();
                let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(b64) else {
                    continue;
                };
                let t = ev
                    .metadata
                    .timestamp
                    .as_ref()
                    .map(|t| *t.inner())
                    .unwrap_or_else(now);
                if let Ok(mut c) = c2.lock()
                    && let Err(e) = c.frame(t, jpeg)
                {
                    tracing::warn!("video {}: {e}", p2.display());
                }
            }
        });
        let start = StartScreencastParams::builder()
            .format(StartScreencastFormat::Jpeg)
            .quality(opts.quality.clamp(1, 100) as i64)
            .max_width(opts.max_width.max(16) as i64)
            .max_height(opts.max_height.max(16) as i64)
            .every_nth_frame(1)
            .build();
        if let Err(e) = self.page().execute(start).await {
            task.abort();
            return Err(e.into());
        }
        *self.addons.video.lock().unwrap() = Some(Recording { clock, task, path });
        Ok(())
    }

    /// Whether a video is being recorded.
    pub fn is_recording_video(&self) -> bool {
        self.addons.video.lock().unwrap().is_some()
    }

    /// Stop recording. With `keep`, the file's path is returned; without it the file is
    /// deleted (a passing test under `retain-on-failure`) and the result is `None`. `None` too
    /// when no video was being recorded.
    pub async fn stop_video(&self, keep: bool) -> Result<Option<PathBuf>> {
        let Some(rec) = self.addons.video.lock().unwrap().take() else {
            return Ok(None);
        };
        if let Err(e) = self.page().execute(StopScreencastParams::default()).await {
            tracing::debug!("stop screencast: {e}");
        }
        // frames already sent are still in the channel: give them a moment
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        rec.task.abort();
        // a page that never changed may not have sent a frame: take one picture
        let needs_frame = !rec.clock.lock().unwrap().has_frame();
        if needs_frame && keep {
            let shot = CaptureScreenshotParams::builder()
                .format(CaptureScreenshotFormat::Jpeg)
                .quality(60)
                .build();
            match self.page().execute(shot).await {
                Ok(r) => {
                    let b64: &str = r.result.data.as_ref();
                    if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        let mut c = rec.clock.lock().unwrap();
                        let start = c.start;
                        c.frame(start, jpeg)?;
                    }
                }
                Err(e) => tracing::debug!("video still: {e}"),
            }
        }
        let wrote = {
            let mut c = rec.clock.lock().unwrap();
            let wrote = c.finish(now())?;
            if c.writer.dropped > 0 {
                tracing::warn!(
                    "video {} reached its size cap: {} frames left out",
                    rec.path.display(),
                    c.writer.dropped
                );
            }
            wrote
        };
        if !keep {
            if wrote && let Err(e) = std::fs::remove_file(&rec.path) {
                tracing::debug!("removing {}: {e}", rec.path.display());
            }
            return Ok(None);
        }
        Ok(wrote.then_some(rec.path))
    }
}

/// Facts read back from an AVI written here (for tests and the runner's report).
#[derive(Debug, Clone, PartialEq)]
pub struct AviInfo {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u32,
    pub index_entries: usize,
}

/// Read an AVI's header and check its index points at JPEG frames.
pub fn inspect(path: &Path) -> Result<AviInfo> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let u32_at = |p: usize| -> Result<u32> {
        b.get(p..p + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .ok_or_else(|| anyhow!("file too short"))
    };
    if b.get(0..4) != Some(b"RIFF") || b.get(8..12) != Some(b"AVI ") {
        bail!("not an AVI file");
    }
    if u32_at(4)? as usize + 8 != b.len() {
        bail!(
            "RIFF size {} does not match the file ({} bytes)",
            u32_at(4)?,
            b.len()
        );
    }
    let movi_size = u32_at(MOVI_SIZE as usize)? as usize;
    let idx_at = MOVI_TAG as usize + movi_size;
    if b.get(idx_at..idx_at + 4) != Some(b"idx1") {
        bail!("no idx1 after the movi list");
    }
    let n = u32_at(idx_at + 4)? as usize / 16;
    for k in 0..n {
        let e = idx_at + 8 + 16 * k;
        let off = u32_at(e + 8)? as usize;
        let size = u32_at(e + 12)? as usize;
        let chunk = MOVI_TAG as usize + off;
        if b.get(chunk..chunk + 4) != Some(b"00dc") || u32_at(chunk + 4)? as usize != size {
            bail!("index entry {k} does not point at a frame");
        }
        if b.get(chunk + 8..chunk + 10) != Some(&[0xFF, 0xD8]) {
            bail!("frame {k} is not a JPEG");
        }
    }
    Ok(AviInfo {
        width: u32_at(64)?,
        height: u32_at(68)?,
        fps: u32_at(132)?,
        frames: u32_at(AVIH_TOTAL as usize)?,
        index_entries: n,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The smallest bytes `jpeg_size` reads: SOI, an APP0 segment, SOF0 with the size, EOI.
    fn fake_jpeg(w: u16, h: u16, extra: usize) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x4A, 0x46];
        v.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        v.extend(std::iter::repeat_n(0u8, extra));
        v.extend_from_slice(&[0xFF, 0xD9]);
        v
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pneumatic-video-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn modes_parse_like_trace_modes() {
        assert_eq!(
            VideoMode::parse("retain-on-failure"),
            Some(VideoMode::RetainOnFailure)
        );
        assert_eq!(VideoMode::parse(" ON "), Some(VideoMode::On));
        assert_eq!(VideoMode::parse("sometimes"), None);
        assert!(VideoMode::RetainOnFailure.keep(false) && !VideoMode::RetainOnFailure.keep(true));
        assert!(VideoMode::On.keep(true) && !VideoMode::Off.keep(false));
        assert!(!VideoMode::Off.records());
        assert_eq!(VideoMode::RetainOnFailure.as_str(), "retain-on-failure");
    }

    #[test]
    fn reads_the_jpeg_size() {
        assert_eq!(jpeg_size(&fake_jpeg(800, 450, 0)), Some((800, 450)));
        assert_eq!(jpeg_size(b"\x89PNG...."), None);
    }

    #[test]
    fn writes_a_playable_avi_structure() {
        let d = tmp("avi");
        let p = d.join("a.avi");
        let mut w = AviWriter::new(&p, 10, 10_000_000);
        w.push(&fake_jpeg(640, 360, 3)).unwrap(); // odd length: padded
        w.push(&fake_jpeg(640, 360, 10)).unwrap();
        w.push(&fake_jpeg(640, 360, 0)).unwrap();
        assert!(w.finish().unwrap());
        let info = inspect(&p).unwrap();
        assert_eq!(
            info,
            AviInfo {
                width: 640,
                height: 360,
                fps: 10,
                frames: 3,
                index_entries: 3
            }
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_frame_no_file() {
        let d = tmp("empty");
        let mut w = AviWriter::new(&d.join("e.avi"), 10, 1000);
        assert!(!w.finish().unwrap());
        assert!(!d.join("e.avi").exists());
    }

    #[test]
    fn the_clock_holds_frames_for_their_time() {
        let d = tmp("clock");
        let p = d.join("c.avi");
        let mut c = FrameClock::new(AviWriter::new(&p, 10, 10_000_000), 100.0);
        // first frame at 0.25 s: slots 0 and 1 show it
        c.frame(100.25, fake_jpeg(10, 10, 1)).unwrap();
        // the next at 1.0 s: slots 2..9 still show the first
        c.frame(101.0, fake_jpeg(10, 10, 2)).unwrap();
        // two frames in the same slot: only the later one is shown
        c.frame(101.01, fake_jpeg(10, 10, 3)).unwrap();
        c.frame(101.05, fake_jpeg(10, 10, 4)).unwrap();
        // stop at 1.5 s: slots 10..15 show the last
        assert!(c.finish(101.5).unwrap());
        let info = inspect(&p).unwrap();
        assert_eq!(info.frames, 16, "1.6 s at 10 fps");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_size_cap_drops_frames_but_keeps_the_file_valid() {
        let d = tmp("cap");
        let p = d.join("cap.avi");
        let mut w = AviWriter::new(&p, 10, 600);
        for _ in 0..20 {
            w.push(&fake_jpeg(8, 8, 40)).unwrap();
        }
        assert!(w.dropped > 0);
        w.finish().unwrap();
        let len = std::fs::metadata(&p).unwrap().len();
        assert!(len <= 600, "{len}");
        assert_eq!(inspect(&p).unwrap().frames as u64 + w.dropped, 20);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn file_names_are_safe() {
        let o = VideoOptions::new("v", "Discharge: bed 4/ward");
        assert_eq!(o.path(), Path::new("v").join("Discharge__bed_4_ward.avi"));
        assert_eq!(
            VideoOptions::new("v", "..").path(),
            Path::new("v").join("video.avi")
        );
    }
}
