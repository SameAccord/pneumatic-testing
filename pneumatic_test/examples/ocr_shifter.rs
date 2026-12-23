//! Screen reading (OCR) against the shape-shifter page (`demo-sites/shifter/`), whose look
//! keeps changing: labels, places, sizes, colours, fonts, themes, text drawn on a canvas or
//! in an image, near-miss decoys, pop-overs and animations. Each round reads the word the page
//! asks for, finds it on screen by OCR alone, clicks it, and asks the page whether the right
//! thing was hit. Windows only (the OCR engine is Windows'); elsewhere the tests are skipped.
//!
//! ```text
//! cargo run --release --example demo_server -- 127.0.0.1:8098
//! cargo run --release -p pneumatic-runner --example ocr_shifter -- --base-url http://127.0.0.1:8098 --workers 1
//! ```
//!
//! Or `demo-sites/shifter/ocr-timing.ps1`, which does both. `ocr_before_and_after` runs the
//! same seeded screens with the faster reading off, then on, and writes
//! `ocr-shifter-report.md` and `.json` beside the test's other output: read and find times
//! per level, every miss by kind, and what the engine did. Rounds per level:
//! `PNEUMATIC_SHIFTER_ROUNDS` (default 15). Run with one worker, so the timings are not
//! sharing the machine with other tests.
//!
//! Twins mode (`?twins=1`) puts the word on screen twice, each copy with a caption under it.
//! `twins_*` tests click the right copy with `near="<caption>"`, check that a bare `ocr=`
//! refuses to guess and names both copies, and run on several screen sizes, pixel ratios and
//! zoom levels (`Test::viewport`), including `native`, to show the anchors and the clicks
//! (CSS page coordinates) hold on all of them.
//!
//! `ocr_word_survey` measures accuracy alone, with no clock in it: seeded screens with no
//! timers, every target word looked for, scored by font (`ocr-word-survey.md`). Looks per
//! seed: `PNEUMATIC_SURVEY_LOOKS` (default 10). CI runs it on Windows (ci.yml, OCR job).
//!
//! Tag: `@ocr`.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use pneumatic::ocr::{self, OcrAmbiguous, OcrQuery, OcrStats};
use pneumatic::ocrbench::{Gates, LevelSummary, Outcome, Round, summarize, to_markdown};
use pneumatic::{ClickOptions, OcrOptions, Tab};
use pneumatic_test::{Runner, Test, TestContext, expect, tests};
use serde::Serialize;
use serde_json::Value;

/// How long one round may take before it counts as not found.
const ROUND_DEADLINE: Duration = Duration::from_secs(8);

fn rounds_per_level() -> usize {
    std::env::var("PNEUMATIC_SHIFTER_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(15)
}

/// The word the page asks for now, and which look it belongs to (`None` while loading).
async fn goal(page: &Tab) -> Result<Option<(String, u64)>> {
    let v = page
        .eval("(s => s.loading || !s.goal ? null : [s.goal.label, s.look])(window.__shifter)")
        .await?;
    Ok(match v {
        Value::Array(a) => Some((
            a[0].as_str().unwrap_or_default().to_string(),
            a[1].as_u64().unwrap_or_default(),
        )),
        _ => None,
    })
}

async fn look(page: &Tab) -> Result<u64> {
    Ok(page
        .eval("window.__shifter.look")
        .await?
        .as_u64()
        .unwrap_or_default())
}

/// The whole word, any case: `Save` must not match the decoy `Saved`.
fn query_for(word: &str) -> Result<OcrQuery> {
    OcrQuery::parse(&format!("/\\b{}\\b/i", regex_escape(word)))
}

fn regex_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            if "\\.^$|?*+()[]{}/".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}

/// One round: find the word the page asks for by reading the screen, click it, and return what
/// the page made of the click.
async fn round(page: &Tab, level: u8) -> Result<Round> {
    let started = Instant::now();
    let mut reads_ms = Vec::new();
    loop {
        let Some((word, look_now)) = goal(page).await? else {
            ensure!(
                started.elapsed() < ROUND_DEADLINE,
                "the page never finished loading"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        let q = query_for(&word)?;
        let t = Instant::now();
        // a read, and when it misses the word, a second look word by word
        let found = page.ocr_find(Some("#stage"), &q).await?.into_iter().next();
        reads_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        if let Some(m) = found {
            // the look may have changed while reading: then this word is stale, read again
            if look(page).await? != look_now {
                continue;
            }
            let find_ms = started.elapsed().as_secs_f64() * 1000.0;
            let before = page.eval("window.__shifter.hits.length").await?;
            let (x, y) = m.center();
            page.mouse_click(x, y, &ClickOptions::default()).await?;
            let hit = page
                .eval(&format!(
                    "(s => s.hits.length > {before} ? s.hits[s.hits.length - 1] : null)(window.__shifter)"
                ))
                .await?;
            let outcome = hit["kind"]
                .as_str()
                .and_then(Outcome::from_kind)
                .unwrap_or(Outcome::Empty);
            if outcome != Outcome::Hit {
                // move on, so every round starts on a fresh look
                page.eval("window.__shifter.next()").await?;
            }
            return Ok(Round {
                level,
                look: look_now,
                word,
                reads_ms,
                find_ms: Some(find_ms),
                since_change_ms: hit["sinceChangeMs"].as_f64(),
                outcome,
            });
        }
        if started.elapsed() >= ROUND_DEADLINE {
            page.eval("window.__shifter.next()").await?;
            return Ok(Round {
                level,
                look: look_now,
                word,
                reads_ms,
                find_ms: None,
                since_change_ms: None,
                outcome: Outcome::NotFound,
            });
        }
    }
}

async fn run_level(t: &TestContext, level: u8, seed: u64, rounds: usize) -> Result<Vec<Round>> {
    let page = t
        .goto(&format!("/shifter/?level={level}&seed={seed}"))
        .await?;
    expect(&page, "#stage").to_be_visible().await?;
    let mut out = Vec::new();
    for _ in 0..rounds {
        out.push(round(&page, level).await?);
    }
    Ok(out)
}

/// Level 1 (calm): every word found and clicked right.
async fn ocr_calm_screens(t: TestContext) -> Result<()> {
    let rounds = run_level(&t, 1, 11, 8).await?;
    let levels = summarize(&rounds);
    t.annotate(&to_markdown(&levels));
    let gates = Gates::default().check(&levels);
    ensure!(gates.is_empty(), "{}", gates.join("; "));
    Ok(())
}

/// Level 2 and 3: drawn text, tilted words, decoys, themes, pop-overs and a look that changes
/// on a timer. Wrong clicks fail the test; slow finds are reported.
async fn ocr_shifting_screens(t: TestContext) -> Result<()> {
    let mut rounds = run_level(&t, 2, 22, 10).await?;
    rounds.extend(run_level(&t, 3, 33, 10).await?);
    let levels = summarize(&rounds);
    t.annotate(&to_markdown(&levels));
    let gates = Gates::default().check(&levels);
    ensure!(gates.is_empty(), "{}", gates.join("; "));
    Ok(())
}

/// The built-in `ocr=` click finds the word, waits for it to hold still, and clicks it.
async fn ocr_selector_clicks_the_word(t: TestContext) -> Result<()> {
    let page = t.goto("/shifter/?level=2&seed=7&every=0").await?;
    for _ in 0..5 {
        let (word, _) = loop {
            if let Some(g) = goal(&page).await? {
                break g;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let before = page.eval("window.__shifter.hits.length").await?;
        page.click(&format!("#stage >> ocr=/\\b{}\\b/i", regex_escape(&word)))
            .await
            .with_context(|| format!("clicking {word:?} by reading the screen"))?;
        let kind = page
            .eval(&format!(
                "(window.__shifter.hits[{before}] || {{}}).kind || null"
            ))
            .await?;
        ensure!(kind == "ok", "clicking {word:?} landed as {kind}");
    }
    Ok(())
}

/// Screens the twins tests run on: size in CSS pixels at 100%, `@` pixel ratio, browser zoom.
const TWIN_SCREENS: &[&str] = &[
    "1280x720",
    "1366x768@1.25",
    "1920x1080@1.5",
    "1024x640@2",
    "1280x720,zoom=125%",
    "1280x720,zoom=80%",
    "native",
];

/// The word asked for and the caption under the copy that counts (twins mode).
async fn twin_goal(page: &Tab) -> Result<(String, String)> {
    let started = Instant::now();
    loop {
        let v = page
            .eval("(s => s.loading || !s.goal ? null : [s.goal.label, s.goal.caption])(window.__shifter)")
            .await?;
        if let Value::Array(a) = v {
            let word = a[0].as_str().unwrap_or_default().to_string();
            let caption = a[1].as_str().context("no caption: is ?twins=1 on?")?;
            return Ok((word, caption.to_string()));
        }
        ensure!(
            started.elapsed() < ROUND_DEADLINE,
            "the page never finished loading"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn screen_note(t: &TestContext, page: &Tab) -> Result<String> {
    let s = page
        .eval("[innerWidth, innerHeight, devicePixelRatio].join(' x ')")
        .await?;
    let note = format!(
        "viewport setting {}; page sees width x height x pixel ratio = {}",
        t.viewport(),
        s.as_str().unwrap_or_default()
    );
    t.annotate(&note);
    Ok(note)
}

/// Every OCR box for the word lands, in CSS page coordinates, on one of the two copies the
/// page drew: the mapping from screenshot pixels holds at any pixel ratio and zoom.
async fn twins_boxes_are_in_page_coordinates(t: TestContext) -> Result<()> {
    let page = t.goto("/shifter/?level=1&seed=5&every=0&twins=1").await?;
    let note = screen_note(&t, &page).await?;
    for _ in 0..3 {
        let (word, _) = twin_goal(&page).await?;
        let read = page.ocr(Some("#stage")).await?;
        let found = read.find(&query_for(&word)?);
        ensure!(
            found.len() == 2,
            "{note}: read {} copies of {word:?}, expected 2 (read: {:?})",
            found.len(),
            read.text()
        );
        let mut ids = Vec::new();
        for m in &found {
            let (x, y) = m.center();
            // stage-relative, the way the page's own click handler measures
            let id = page
                .eval(&format!(
                    "(() => {{ const st = document.querySelector('#stage'), r = st.getBoundingClientRect();
                       return Shifter.hitTest(__shifter.layout, {x} - r.left - st.clientLeft, {y} - r.top - st.clientTop); }})()"
                ))
                .await?;
            ids.push(id.as_str().unwrap_or("nothing").to_string());
        }
        ids.sort();
        let goal = page.eval("window.__shifter.goal.id").await?;
        let mut want = vec![goal.as_str().unwrap_or_default().to_string(), "w0".into()];
        want.sort();
        ensure!(
            ids == want,
            "{note}: OCR boxes for {word:?} land on {ids:?}, expected {want:?}"
        );
        page.eval("window.__shifter.next()").await?;
    }
    Ok(())
}

/// `near="<caption>"` picks the right copy every time; a click on the other copy would be
/// judged `twin`.
async fn twins_click_by_caption(t: TestContext) -> Result<()> {
    let page = t.goto("/shifter/?level=2&seed=9&every=0&twins=1").await?;
    let note = screen_note(&t, &page).await?;
    for _ in 0..4 {
        let (word, caption) = twin_goal(&page).await?;
        let before = page.eval("window.__shifter.hits.length").await?;
        page.click(&format!(
            "#stage >> ocr=/\\b{}\\b/i >> near=\"{caption}\"",
            regex_escape(&word)
        ))
        .await
        .with_context(|| format!("{note}: clicking {word:?} under {caption:?}"))?;
        let kind = page
            .eval(&format!(
                "(window.__shifter.hits[{before}] || {{}}).kind || null"
            ))
            .await?;
        ensure!(
            kind == "ok",
            "{note}: clicking {word:?} under {caption:?} landed as {kind}"
        );
    }
    Ok(())
}

/// Without an anchor the word is on screen twice: the click fails with both copies listed,
/// and nothing is clicked.
async fn twins_without_anchor_refuse_to_guess(t: TestContext) -> Result<()> {
    let page = t.goto("/shifter/?level=1&seed=3&every=0&twins=1").await?;
    let note = screen_note(&t, &page).await?;
    let (word, _) = twin_goal(&page).await?;
    let before = page.eval("window.__shifter.hits.length").await?;
    let err = match page
        .click(&format!("#stage >> ocr=/\\b{}\\b/i", regex_escape(&word)))
        .await
    {
        Ok(()) => anyhow::bail!("{note}: clicked {word:?} although it is on screen twice"),
        Err(e) => e,
    };
    let amb = err
        .chain()
        .find_map(|c| c.downcast_ref::<OcrAmbiguous>())
        .with_context(|| format!("{note}: expected an ambiguous-match error, got: {err:#}"))?;
    ensure!(
        amb.candidates.len() == 2,
        "{note}: the error lists {} candidates: {amb}",
        amb.candidates.len()
    );
    ensure!(
        page.eval("window.__shifter.hits.length").await? == before,
        "{note}: something was clicked"
    );
    t.annotate(&format!("{amb}"));
    Ok(())
}

/// The twins tests, once per screen in [`TWIN_SCREENS`].
fn twin_tests() -> Vec<Test> {
    let mut out = Vec::new();
    for v in TWIN_SCREENS {
        let add = |name: &str, f: fn(TestContext) -> pneumatic_test::TestFuture| {
            Test::from_fn(&format!("{name} [{v}]"), f)
                .source(file!())
                .tag("ocr")
                .viewport(v)
        };
        out.push(add("twins_boxes_are_in_page_coordinates", |t| {
            Box::pin(twins_boxes_are_in_page_coordinates(t))
        }));
        out.push(add("twins_click_by_caption", |t| {
            Box::pin(twins_click_by_caption(t))
        }));
        out.push(add("twins_without_anchor_refuse_to_guess", |t| {
            Box::pin(twins_without_anchor_refuse_to_guess(t))
        }));
    }
    out
}

#[derive(Serialize)]
struct Pass {
    fast: bool,
    levels: Vec<LevelSummary>,
    engine: OcrStats,
    seconds: f64,
}

/// The same seeded screens with the faster reading off, then on. Writes the comparison; the
/// gates apply to the fast pass.
async fn ocr_before_and_after(t: TestContext) -> Result<()> {
    let n = rounds_per_level();
    let mut passes = Vec::new();
    for fast in [false, true] {
        ocr::set_fast(fast);
        ocr::reset_stats();
        let start = Instant::now();
        let mut rounds = Vec::new();
        for (level, seed) in [(1u8, 101u64), (2, 202), (3, 303)] {
            rounds.extend(run_level(&t, level, seed, n).await?);
        }
        passes.push(Pass {
            fast,
            levels: summarize(&rounds),
            engine: ocr::stats(),
            seconds: start.elapsed().as_secs_f64(),
        });
    }
    ocr::set_fast(true);
    let md = comparison(&passes);
    std::fs::write(t.output_path("ocr-shifter-report.md")?, &md)?;
    std::fs::write(
        t.output_path("ocr-shifter-report.json")?,
        serde_json::to_string_pretty(&passes)?,
    )?;
    t.annotate(&md);
    println!("{md}");
    let gates = Gates::default().check(&passes[1].levels);
    ensure!(gates.is_empty(), "fast pass: {}", gates.join("; "));
    Ok(())
}

/// Found, missed and found in the wrong place, for one group of words.
#[derive(Default, Clone, Copy, Serialize)]
struct Tally {
    words: u32,
    /// found by the plain read
    read: u32,
    /// found, by the plain read or the second look
    found: u32,
    /// a match where no target with that word is: would click the wrong thing
    wrong_place: u32,
}

impl Tally {
    fn pct(n: u32, of: u32) -> f64 {
        100.0 * n as f64 / of.max(1) as f64
    }
}

/// Seeded screens for the word survey: (level, seed). Levels 2 and 3 are the hard ones.
const SURVEY: [(u8, u64); 6] = [(2, 202), (2, 7), (2, 31), (3, 303), (3, 9), (3, 44)];

/// The survey's floors, in percent of words found where they are. Measured on 2026-12-22 on
/// these screens (10 looks each): other fonts 99.6% (483 words), Impact 93% (53 of 57; the
/// plain read alone 50-70%), nothing in the wrong place. The floors leave a few words of margin
/// for a machine whose fonts render a little differently; any word found in the wrong place
/// fails. `PNEUMATIC_SURVEY_LOOKS` runs more looks of each seed.
const SURVEY_MIN_OTHER: f64 = 98.0;
const SURVEY_MIN_IMPACT: f64 = 80.0;

fn survey_looks() -> u64 {
    std::env::var("PNEUMATIC_SURVEY_LOOKS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(10)
}

/// Accuracy alone, with no clock in it: fixed seeded screens with no timers, transitions or
/// load delay, and on each one every target word looked for (exact whole word, any case) by
/// the same call an `ocr=` click makes, plain read and then the second look. A word counts as
/// found only where its target is. Scored by font, because Impact is the one Windows' engine
/// skips. The same screens give the same numbers on every machine, so a change in them is a
/// change in the reading, not in the runner's speed. Writes `ocr-word-survey.md`.
async fn ocr_word_survey(t: TestContext) -> Result<()> {
    // [level 2, level 3] x [Impact, other fonts]
    let mut tally = [[Tally::default(); 2]; 2];
    let mut second_ms = Vec::new();
    let mut wrong = Vec::new();
    let mut missed = Vec::new();
    let opts = OcrOptions::default();
    for (level, seed) in SURVEY {
        let page = t
            .goto(&format!(
                "/shifter/?level={level}&seed={seed}&every=0&load=0&transition=0"
            ))
            .await?;
        expect(&page, "#stage").to_be_visible().await?;
        for k in 0..survey_looks() {
            while look(&page).await? < k {
                page.eval("window.__shifter.next()").await?;
            }
            // level 3's pop-overs last up to 0.8 s; level 2 has none
            if level == 3 {
                tokio::time::sleep(Duration::from_millis(1000)).await;
            }
            // the whole stage in view, so its box is where the reads' boxes are measured
            let stage = page
                .eval(
                    "(() => { const s = document.getElementById('stage'); s.scrollIntoView(); \
                     const r = s.getBoundingClientRect(); return [r.left, r.top]; })()",
                )
                .await?;
            let (sx, sy) = (
                stage[0].as_f64().unwrap_or(0.0),
                stage[1].as_f64().unwrap_or(0.0),
            );
            let lay = page.eval("window.__shifter.layout").await?;
            let targets = lay["targets"].as_array().cloned().unwrap_or_default();
            // a point is "at" a target when it is in the target's box, with some room for tilt
            let at = |o: &Value, (x, y): (f64, f64)| {
                let f = |key: &str| o[key].as_f64().unwrap_or(0.0);
                let pad = 10.0;
                x >= sx + f("x") - pad
                    && x <= sx + f("x") + f("w") + pad
                    && y >= sy + f("y") - pad
                    && y <= sy + f("y") + f("h") + pad
            };
            for target in &targets {
                let word = target["text"].as_str().unwrap_or_default();
                let font = target["font"].as_str().unwrap_or_default();
                let tl = &mut tally[usize::from(level == 3)][usize::from(font != "Impact")];
                tl.words += 1;
                let started = Instant::now();
                let found = page
                    .ocr_find_with(Some("#stage"), &query_for(word)?, &opts)
                    .await?;
                if !found.rescued.is_empty() || found.matches.is_empty() {
                    second_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                }
                let same_word = |o: &&Value| {
                    o["text"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(word))
                };
                let mut hit = false;
                for m in &found.matches {
                    if at(target, m.center()) {
                        hit = true;
                    } else if !targets.iter().filter(same_word).any(|o| at(o, m.center())) {
                        tl.wrong_place += 1;
                        let (x, y) = m.center();
                        wrong.push(format!(
                            "level {level} seed {seed} look {k}: {word:?} ({font}) matched at ({x:.0}, {y:.0}) on line {:?}",
                            m.line
                        ));
                    }
                }
                tl.found += u32::from(hit);
                tl.read += u32::from(hit && found.rescued.is_empty());
                if !hit {
                    let f = |key: &str| target[key].clone();
                    missed.push(format!(
                        "level {level} seed {seed} look {k}: {word:?} {font} {}px weight {} {} \
                         {} on {} turned {}° ({}, theme {}){}",
                        f("size"),
                        f("weight"),
                        if f("italic") == true {
                            "italic"
                        } else {
                            "upright"
                        },
                        f("fg").as_str().unwrap_or("?"),
                        f("bg").as_str().unwrap_or("?"),
                        f("rotate"),
                        f("render").as_str().unwrap_or("?"),
                        lay["theme"].as_str().unwrap_or("?"),
                        if found.matches.is_empty() {
                            ""
                        } else {
                            "; matched elsewhere only"
                        }
                    ));
                }
            }
        }
    }
    second_ms.sort_by(f64::total_cmp);
    let pc = |q: f64| {
        second_ms
            .get(((second_ms.len() as f64 - 1.0) * q).round() as usize)
            .copied()
            .unwrap_or(0.0)
    };
    let mut md = format!(
        "# OCR word survey on the shape-shifter page\n\n{} seeded screens ({} looks of each of {:?}), \
         every target word looked for by exact whole word.\n\n\
         | Level | Font | Words | Plain read | With second look | Wrong place |\n|---|---|---|---|---|---|\n",
        SURVEY.len() as u64 * survey_looks(),
        survey_looks(),
        SURVEY
    );
    for (li, row) in tally.iter().enumerate() {
        for (fi, tl) in row.iter().enumerate() {
            md += &format!(
                "| {} | {} | {} | {:.0}% | {:.0}% | {} |\n",
                li + 2,
                ["Impact", "other fonts"][fi],
                tl.words,
                Tally::pct(tl.read, tl.words),
                Tally::pct(tl.found, tl.words),
                tl.wrong_place
            );
        }
    }
    md += &format!(
        "\nSecond looks: {}, median {:.0} ms, p95 {:.0} ms.\n",
        second_ms.len(),
        pc(0.5),
        pc(0.95)
    );
    for w in &wrong {
        md += &format!("\n- wrong place: {w}");
    }
    if !missed.is_empty() {
        md += "\n\nMissed:\n";
        for m in &missed {
            md += &format!("\n- {m}");
        }
    }
    std::fs::write(t.output_path("ocr-word-survey.md")?, &md)?;
    t.annotate(&md);
    println!("{md}");

    let sum = |font: usize| {
        let (a, b) = (tally[0][font], tally[1][font]);
        (
            a.found + b.found,
            a.words + b.words,
            a.wrong_place + b.wrong_place,
        )
    };
    let (impact, impact_n, impact_wrong) = sum(0);
    let (other, other_n, other_wrong) = sum(1);
    let mut fails = Vec::new();
    if impact_wrong + other_wrong > 0 {
        fails.push(format!(
            "{} match(es) in the wrong place",
            impact_wrong + other_wrong
        ));
    }
    if Tally::pct(other, other_n) < SURVEY_MIN_OTHER {
        fails.push(format!(
            "other fonts found {:.1}% < {SURVEY_MIN_OTHER}%",
            Tally::pct(other, other_n)
        ));
    }
    if Tally::pct(impact, impact_n) < SURVEY_MIN_IMPACT {
        fails.push(format!(
            "Impact found {:.1}% < {SURVEY_MIN_IMPACT}%",
            Tally::pct(impact, impact_n)
        ));
    }
    ensure!(fails.is_empty(), "{}", fails.join("; "));
    Ok(())
}

fn comparison(passes: &[Pass]) -> String {
    let mut s = String::from(
        "# OCR on the shape-shifter page: before and after\n\n\
         | Level | Reading | Hit rate | Read median | Read p95 | Find median | Find p95 | Wrong clicks | Not found |\n\
         |---|---|---|---|---|---|---|---|---|\n",
    );
    let name = |f: bool| if f { "fast" } else { "before" };
    let levels = passes.first().map(|p| p.levels.len()).unwrap_or(0);
    for i in 0..levels {
        for p in passes {
            let Some(l) = p.levels.get(i) else { continue };
            s += &format!(
                "| {} | {} | {:.0}% | {:.0} ms | {:.0} ms | {:.0} ms | {:.0} ms | {} | {} |\n",
                l.level,
                name(p.fast),
                l.hit_rate * 100.0,
                l.read_ms.median,
                l.read_ms.p95,
                l.find_ms.median,
                l.find_ms.p95,
                l.wrong_clicks(),
                l.count(Outcome::NotFound),
            );
        }
    }
    s += "\n| Reading | Full reads | Partial reads | Reused (no OCR) | Pixels read | Engine time | Whole pass |\n\
          |---|---|---|---|---|---|---|\n";
    for p in passes {
        let e = &p.engine;
        s += &format!(
            "| {} | {} | {} | {} | {:.1} M | {:.1} s | {:.1} s |\n",
            name(p.fast),
            e.full_reads,
            e.partial_reads,
            e.reused,
            e.pixels_read as f64 / 1e6,
            e.engine_ms as f64 / 1000.0,
            p.seconds,
        );
    }
    for p in passes {
        s += &format!("\n## {} pass\n\n{}", name(p.fast), to_markdown(&p.levels));
    }
    s
}

fn main() {
    let list = tests![
        ocr_calm_screens @ocr,
        ocr_shifting_screens @ocr,
        ocr_selector_clicks_the_word @ocr,
        ocr_before_and_after @ocr,
        ocr_word_survey @ocr,
    ];
    // two passes over three levels: the runner's default 30 s fits only a few rounds
    let budget = ROUND_DEADLINE * (2 * 3 * rounds_per_level() as u32) + Duration::from_secs(60);
    let mut list: Vec<Test> = list
        .into_iter()
        .map(|t| {
            if t.name == "ocr_before_and_after" {
                t.timeout(budget)
            } else if t.name == "ocr_word_survey" {
                // a second per screen to let pop-overs go, then about ten finds
                t.timeout(Duration::from_secs(5) * (SURVEY.len() as u32 * survey_looks() as u32))
            } else {
                t
            }
        })
        .collect();
    list.extend(twin_tests());
    let list = match ocr::check_available(None) {
        Ok(()) => list,
        Err(e) => {
            let why = format!("OCR cannot run here: {e}");
            list.into_iter().map(|t| t.skip(&why)).collect()
        }
    };
    Runner::new(list).exit()
}
