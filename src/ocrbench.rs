//! Scoring for screen-reading (OCR) runs against a page whose look keeps changing (the
//! shape-shifter demo page, `demo-sites/shifter/`): how long each read takes, how long it
//! takes to find and click the right word after the screen changes, and every miss by kind.
//!
//! A run is a list of [`Round`]s, one per word the test was asked to click. [`summarize`]
//! groups them by level, [`Gates::check`] says which numbers are out of bounds, and
//! [`to_markdown`] writes the table.
//!
//! ```
//! use pneumatic::ocrbench::{Gates, Outcome, Round, summarize};
//! let rounds = vec![Round {
//!     level: 1, look: 0, word: "Save".into(), reads_ms: vec![140.0, 150.0],
//!     find_ms: Some(300.0), since_change_ms: Some(320.0), outcome: Outcome::Hit,
//! }];
//! let levels = summarize(&rounds);
//! assert!(Gates::default().check(&levels).is_empty());
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// How one round ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// clicked the word asked for
    Hit,
    /// clicked another target
    Wrong,
    /// clicked a near miss of the word (`Saved` for `Save`)
    Decoy,
    /// clicked the other copy of the same word (twins mode: the right word, the wrong place)
    Twin,
    /// clicked where the word was just before the screen changed
    Stale,
    /// clicked nothing
    Empty,
    /// the click landed on a pop-over covering the stage
    Blocked,
    /// the word was never read in time, so nothing was clicked
    NotFound,
}

impl Outcome {
    /// The page's name for a click (`ok`, `wrong`, `decoy`, `twin`, `stale`, `empty`, `blocked`).
    pub fn from_kind(kind: &str) -> Option<Self> {
        Some(match kind {
            "ok" => Outcome::Hit,
            "wrong" => Outcome::Wrong,
            "decoy" => Outcome::Decoy,
            "twin" => Outcome::Twin,
            "stale" => Outcome::Stale,
            "empty" => Outcome::Empty,
            "blocked" => Outcome::Blocked,
            "not_found" => Outcome::NotFound,
            _ => return None,
        })
    }

    /// A click that did something the test did not ask for, on a target that was really
    /// there: the dangerous kind of miss.
    pub fn is_wrong_click(self) -> bool {
        matches!(self, Outcome::Wrong | Outcome::Decoy | Outcome::Twin)
    }

    fn label(self) -> &'static str {
        match self {
            Outcome::Hit => "right",
            Outcome::Wrong => "wrong target",
            Outcome::Decoy => "near miss",
            Outcome::Twin => "other copy of the word",
            Outcome::Stale => "just missed a change",
            Outcome::Empty => "clicked nothing",
            Outcome::Blocked => "hit a pop-over",
            Outcome::NotFound => "not found",
        }
    }
}

/// One word the test was asked to click.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Round {
    pub level: u8,
    /// which look of the screen the word was asked on
    pub look: u64,
    pub word: String,
    /// how long each screen read took, in order
    pub reads_ms: Vec<f64>,
    /// from asking to clicking, test side (`None` when nothing was clicked)
    pub find_ms: Option<f64>,
    /// from the screen changing to the click, page side
    pub since_change_ms: Option<f64>,
    pub outcome: Outcome,
}

/// Count, spread and middle of a set of times.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub count: usize,
    pub min: f64,
    pub median: f64,
    pub p95: f64,
    pub max: f64,
    pub mean: f64,
}

impl Stats {
    pub fn of(values: &[f64]) -> Self {
        let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
        if v.is_empty() {
            return Stats::default();
        }
        v.sort_by(|a, b| a.total_cmp(b));
        Stats {
            count: v.len(),
            min: v[0],
            median: percentile(&v, 50.0),
            p95: percentile(&v, 95.0),
            max: v[v.len() - 1],
            mean: v.iter().sum::<f64>() / v.len() as f64,
        }
    }
}

/// The `p`th percentile of sorted values, nearest rank.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// One level's numbers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LevelSummary {
    pub level: u8,
    pub rounds: usize,
    pub hits: usize,
    /// rounds by outcome
    pub outcomes: BTreeMap<Outcome, usize>,
    /// hits / rounds
    pub hit_rate: f64,
    /// every screen read
    pub read_ms: Stats,
    /// asking to clicking, for the hits
    pub find_ms: Stats,
    /// the screen changing to the click, for the hits
    pub since_change_ms: Stats,
    /// reads it took per hit, on average
    pub reads_per_hit: f64,
    /// the words that were missed, with how
    pub misses: Vec<String>,
}

impl LevelSummary {
    pub fn count(&self, o: Outcome) -> usize {
        self.outcomes.get(&o).copied().unwrap_or(0)
    }
    pub fn wrong_clicks(&self) -> usize {
        self.count(Outcome::Wrong) + self.count(Outcome::Decoy) + self.count(Outcome::Twin)
    }
}

/// Group rounds by level, lowest first.
pub fn summarize(rounds: &[Round]) -> Vec<LevelSummary> {
    let mut by: BTreeMap<u8, Vec<&Round>> = BTreeMap::new();
    for r in rounds {
        by.entry(r.level).or_default().push(r);
    }
    by.into_iter()
        .map(|(level, rs)| {
            let mut outcomes = BTreeMap::new();
            for r in &rs {
                *outcomes.entry(r.outcome).or_insert(0) += 1;
            }
            let hits: Vec<&&Round> = rs.iter().filter(|r| r.outcome == Outcome::Hit).collect();
            let reads: Vec<f64> = rs.iter().flat_map(|r| r.reads_ms.iter().copied()).collect();
            let find: Vec<f64> = hits.iter().filter_map(|r| r.find_ms).collect();
            let since: Vec<f64> = hits.iter().filter_map(|r| r.since_change_ms).collect();
            let hit_reads: usize = hits.iter().map(|r| r.reads_ms.len()).sum();
            let misses = rs
                .iter()
                .filter(|r| r.outcome != Outcome::Hit)
                .map(|r| format!("{} (look {}): {}", r.word, r.look, r.outcome.label()))
                .collect();
            LevelSummary {
                level,
                rounds: rs.len(),
                hits: hits.len(),
                hit_rate: if rs.is_empty() {
                    0.0
                } else {
                    hits.len() as f64 / rs.len() as f64
                },
                outcomes,
                read_ms: Stats::of(&reads),
                find_ms: Stats::of(&find),
                since_change_ms: Stats::of(&since),
                reads_per_hit: if hits.is_empty() {
                    0.0
                } else {
                    hit_reads as f64 / hits.len() as f64
                },
                misses,
            }
        })
        .collect()
}

/// What counts as good enough, per level. A level with no entry is only reported.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Gates {
    /// the least share of rounds that must hit
    pub min_hit_rate: BTreeMap<u8, f64>,
    /// the most clicks on a wrong target or a near miss (they would do the wrong thing in a
    /// real app); `None` allows any
    pub max_wrong_clicks: BTreeMap<u8, usize>,
    /// the slowest 95th-percentile time from asking to clicking, for hits
    pub p95_find_ms: BTreeMap<u8, f64>,
}

impl Default for Gates {
    /// Level 1 (calm) must hit every time; level 2 (shifting) nine in ten; no level may
    /// click a wrong target; levels 1 and 2 find within 2 s at the 95th percentile. Level 3
    /// (chaos) is reported, apart from wrong clicks.
    fn default() -> Self {
        Gates {
            min_hit_rate: BTreeMap::from([(1, 1.0), (2, 0.9)]),
            max_wrong_clicks: BTreeMap::from([(1, 0), (2, 0), (3, 0)]),
            p95_find_ms: BTreeMap::from([(1, 2000.0), (2, 2000.0)]),
        }
    }
}

impl Gates {
    /// Report only: no level fails.
    pub fn none() -> Self {
        Gates {
            min_hit_rate: BTreeMap::new(),
            max_wrong_clicks: BTreeMap::new(),
            p95_find_ms: BTreeMap::new(),
        }
    }

    /// Every number out of bounds, as sentences; empty when all is well.
    pub fn check(&self, levels: &[LevelSummary]) -> Vec<String> {
        let mut out = Vec::new();
        for s in levels {
            if let Some(&min) = self.min_hit_rate.get(&s.level)
                && s.hit_rate + 1e-9 < min
            {
                out.push(format!(
                    "level {}: {} of {} rounds hit ({:.0}%), under {:.0}%",
                    s.level,
                    s.hits,
                    s.rounds,
                    s.hit_rate * 100.0,
                    min * 100.0
                ));
            }
            if let Some(&max) = self.max_wrong_clicks.get(&s.level)
                && s.wrong_clicks() > max
            {
                out.push(format!(
                    "level {}: {} click(s) on the wrong target ({} near miss), at most {} allowed",
                    s.level,
                    s.wrong_clicks(),
                    s.count(Outcome::Decoy),
                    max
                ));
            }
            if let Some(&max) = self.p95_find_ms.get(&s.level)
                && s.find_ms.count > 0
                && s.find_ms.p95 > max
            {
                out.push(format!(
                    "level {}: finding a word took {:.0} ms at the 95th percentile, over {:.0} ms",
                    s.level, s.find_ms.p95, max
                ));
            }
        }
        out
    }
}

/// The run as a Markdown table plus the misses.
pub fn to_markdown(levels: &[LevelSummary]) -> String {
    let mut s = String::from(
        "| Level | Rounds | Right | Wrong target | Near miss | Missed a change | Clicked nothing | Pop-over | Not found | Read ms (median / p95) | Find ms (median / p95) | Reads per hit |\n\
         |---|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for l in levels {
        let _ = writeln!(
            s,
            "| {} | {} | {} ({:.0}%) | {} | {} | {} | {} | {} | {} | {:.0} / {:.0} | {:.0} / {:.0} | {:.1} |",
            l.level,
            l.rounds,
            l.hits,
            l.hit_rate * 100.0,
            l.count(Outcome::Wrong) + l.count(Outcome::Twin),
            l.count(Outcome::Decoy),
            l.count(Outcome::Stale),
            l.count(Outcome::Empty),
            l.count(Outcome::Blocked),
            l.count(Outcome::NotFound),
            l.read_ms.median,
            l.read_ms.p95,
            l.find_ms.median,
            l.find_ms.p95,
            l.reads_per_hit,
        );
    }
    let missed: Vec<&LevelSummary> = levels.iter().filter(|l| !l.misses.is_empty()).collect();
    if !missed.is_empty() {
        s.push_str("\nMisses:\n\n");
        for l in missed {
            for m in &l.misses {
                let _ = writeln!(s, "- level {}: {m}", l.level);
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(level: u8, outcome: Outcome, reads: &[f64], find: Option<f64>) -> Round {
        Round {
            level,
            look: 0,
            word: "Save".into(),
            reads_ms: reads.to_vec(),
            find_ms: find,
            since_change_ms: find.map(|f| f + 10.0),
            outcome,
        }
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let v: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(percentile(&v, 50.0), 10.0);
        assert_eq!(percentile(&v, 95.0), 19.0);
        assert_eq!(percentile(&v, 100.0), 20.0);
        assert_eq!(percentile(&[7.0], 95.0), 7.0);
        assert_eq!(Stats::of(&[]).count, 0);
        let s = Stats::of(&[3.0, 1.0, 2.0, f64::NAN]);
        assert_eq!(
            (s.count, s.min, s.median, s.max, s.mean),
            (3, 1.0, 2.0, 3.0, 2.0)
        );
    }

    #[test]
    fn page_kinds_map_to_outcomes() {
        for (k, o) in [
            ("ok", Outcome::Hit),
            ("wrong", Outcome::Wrong),
            ("decoy", Outcome::Decoy),
            ("twin", Outcome::Twin),
            ("stale", Outcome::Stale),
            ("empty", Outcome::Empty),
            ("blocked", Outcome::Blocked),
            ("not_found", Outcome::NotFound),
        ] {
            assert_eq!(Outcome::from_kind(k), Some(o));
        }
        assert_eq!(Outcome::from_kind("other"), None);
        assert!(Outcome::Decoy.is_wrong_click() && Outcome::Wrong.is_wrong_click());
        assert!(Outcome::Twin.is_wrong_click());
        assert!(!Outcome::Stale.is_wrong_click());
    }

    #[test]
    fn levels_are_summed_apart() {
        let rounds = vec![
            round(1, Outcome::Hit, &[100.0, 120.0], Some(250.0)),
            round(1, Outcome::Hit, &[110.0], Some(130.0)),
            round(2, Outcome::Hit, &[200.0, 210.0, 220.0], Some(700.0)),
            round(2, Outcome::Stale, &[230.0], Some(240.0)),
            round(2, Outcome::NotFound, &[200.0; 4], None),
        ];
        let l = summarize(&rounds);
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].level, l[0].rounds, l[0].hits), (1, 2, 2));
        assert_eq!(l[0].read_ms.count, 3);
        assert_eq!(l[0].reads_per_hit, 1.5);
        assert_eq!(l[1].hits, 1);
        assert!((l[1].hit_rate - 1.0 / 3.0).abs() < 1e-9);
        // only hits count toward the find time
        assert_eq!(l[1].find_ms.count, 1);
        assert_eq!(l[1].find_ms.max, 700.0);
        assert_eq!(l[1].count(Outcome::NotFound), 1);
        assert_eq!(l[1].misses.len(), 2);
        assert!(l[1].misses[0].contains("just missed a change"));
    }

    #[test]
    fn gates_name_what_is_out_of_bounds() {
        let ok = summarize(&[
            round(1, Outcome::Hit, &[90.0], Some(100.0)),
            round(3, Outcome::Stale, &[90.0], Some(100.0)),
            round(3, Outcome::NotFound, &[90.0], None),
        ]);
        // level 3 misses are only reported
        assert!(Gates::default().check(&ok).is_empty());

        let bad = summarize(&[
            round(1, Outcome::Hit, &[90.0], Some(2500.0)),
            round(1, Outcome::Empty, &[90.0], Some(100.0)),
            round(3, Outcome::Decoy, &[90.0], Some(100.0)),
        ]);
        let f = Gates::default().check(&bad);
        assert_eq!(f.len(), 3, "{f:?}");
        assert!(f[0].contains("level 1: 1 of 2 rounds hit"));
        assert!(f[1].contains("2500 ms"));
        assert!(f[2].contains("level 3: 1 click(s) on the wrong target (1 near miss)"));
        assert!(Gates::none().check(&bad).is_empty());
    }

    #[test]
    fn markdown_has_a_row_per_level_and_the_misses() {
        let md = to_markdown(&summarize(&[
            round(1, Outcome::Hit, &[100.0], Some(150.0)),
            round(2, Outcome::Blocked, &[100.0], Some(150.0)),
        ]));
        assert!(md.contains("| 1 | 1 | 1 (100%) |"));
        assert!(md.contains("| 2 | 1 | 0 (0%) | 0 | 0 | 0 | 0 | 1 | 0 |"));
        assert!(md.contains("- level 2: Save (look 0): hit a pop-over"));
        let back: Vec<Round> = serde_json::from_str(
            &serde_json::to_string(&[round(1, Outcome::Decoy, &[], None)]).unwrap(),
        )
        .unwrap();
        assert_eq!(back[0].outcome, Outcome::Decoy);
    }
}
