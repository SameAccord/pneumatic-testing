//! Wrong-patient checks: switch between patients quickly and check that the banner, the data
//! on screen and (optionally) the printout always belong to the same patient.
//!
//! A recorder in the page (a `MutationObserver`) writes down every state the screen goes
//! through: the banner text, the text of each data region, and the patient ids on tagged
//! elements. So a state that lasts 80 ms while a Blazor component waits for its data is seen,
//! not only the state the screen settles in. Then each state is read:
//!
//! - `switch.banner-wrong` (high): after the switch settled, the banner is not the patient
//!   asked for (or is blank, or names two patients).
//! - `switch.wrong-patient` (high): after the switch settled, a data region shows another
//!   patient's name, MRN or marker, or a tagged element carries another patient's id.
//! - `switch.mixed` (high from 1 s, medium below): while the switch was under way, the banner
//!   named one patient over another patient's data. A blank or "Loading" region is fine;
//!   another patient's rows are not.
//! - `switch.not-settled` (medium): the screen never held still on the right patient within
//!   [`SwitchOptions::settle_ms`]. When the patients have markers, "right" includes showing
//!   one of this patient's markers, so a switch is not done while its table is still empty.
//! - `print.*`: with [`SwitchOptions::print`], the settled screen is printed and every page
//!   must carry this patient and no other ([`crate::patient::print`]).
//!
//! The sequence: settle on the first patient, then each switch in turn (first to last and
//! back), then rapid runs that do not wait between clicks (every patient in a row, then
//! "there and straight back"). Rapid runs catch the out-of-order bug: the answer for the
//! patient you left arrives after the answer for the one you chose, and wins.
//!
//! ```no_run
//! # async fn demo(tab: &pneumatic::Tab) -> anyhow::Result<()> {
//! use pneumatic::patient::Patient;
//! use pneumatic::patient::switch::{self, Screen, SwitchBy, SwitchOptions};
//! let patients = vec![
//!     Patient::new("Example, Alice", "MRN-1001").markers(&["Warfarin"]),
//!     Patient::new("Sample, Bruno", "MRN-1002").markers(&["Insulin glargine"]),
//! ];
//! let opts = SwitchOptions::new(
//!     Screen::new("#banner").region("medications", "#meds"),
//!     SwitchBy::Click("[data-mrn='{mrn}']".into()),
//! );
//! let report = switch::check(tab, &patients, &opts).await?;
//! assert!(report.ok(), "{}", report.summary(10));
//! # Ok(()) }
//! ```

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Patient, SafetyReport, clip, mentions};
use crate::security::Severity;
use crate::tab::Tab;

/// Where the patient shows on the screen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Screen {
    /// The patient banner: name, MRN, date of birth.
    pub banner: String,
    /// Parts of the screen that show this patient's data.
    pub regions: Vec<Region>,
    /// An attribute that holds the patient's MRN on data elements, when the application tags
    /// them (`data-patient-id`). Every visible element with it must carry the banner's MRN.
    pub id_attr: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub name: String,
    pub selector: String,
}

impl Screen {
    pub fn new(banner: &str) -> Self {
        Self {
            banner: banner.into(),
            ..Self::default()
        }
    }
    pub fn region(mut self, name: &str, selector: &str) -> Self {
        self.regions.push(Region {
            name: name.into(),
            selector: selector.into(),
        });
        self
    }
    pub fn id_attr(mut self, attr: &str) -> Self {
        self.id_attr = Some(attr.into());
        self
    }
}

/// How to open a patient. `{mrn}` and `{name}` are replaced with the patient's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwitchBy {
    /// Click an element: `[data-mrn='{mrn}']`, `text={name}`. Finds live-update bugs best:
    /// the page stays and only its components change, as when a nurse picks the next patient.
    Click(String),
    /// Go to an address: `http://app.test/chart/{mrn}`. A full page load each time, so fewer
    /// live-update bugs show; the recorder starts after the load.
    Url(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SwitchOptions {
    pub screen: Screen,
    pub by: SwitchBy,
    /// The longest a switch may take to show the right patient everywhere.
    pub settle_ms: u64,
    /// The screen must hold still this long to count as settled.
    pub quiet_ms: u64,
    /// Time between clicks in the rapid runs.
    pub rapid_gap_ms: u64,
    /// Rapid runs (every patient in a row; there and straight back). On by default.
    pub rapid: bool,
    /// Print each settled patient and check every page for this patient and no other.
    pub print: bool,
    /// Click this first to get the application's print view (its `window.print()` is caught,
    /// see [`crate::patient::print::print_via`]); otherwise the screen itself is printed.
    pub print_button: Option<String>,
}

impl Default for SwitchOptions {
    fn default() -> Self {
        Self {
            screen: Screen::default(),
            by: SwitchBy::Click(String::new()),
            settle_ms: 5000,
            quiet_ms: 300,
            rapid_gap_ms: 40,
            rapid: true,
            print: false,
            print_button: None,
        }
    }
}

impl SwitchOptions {
    pub fn new(screen: Screen, by: SwitchBy) -> Self {
        Self {
            screen,
            by,
            ..Self::default()
        }
    }
}

/// One state of the screen, as the recorder saw it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    /// milliseconds, page time (real, not the fake clock)
    pub t: f64,
    pub banner: String,
    /// text of each region, in [`Screen::regions`] order
    pub regions: Vec<String>,
    /// values of [`Screen::id_attr`] on visible elements
    pub ids: Vec<String>,
}

/// The states of one switch, for [`analyze`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SwitchRun {
    /// what was done ("Alice -> Bruno", "rapid: Alice, Bruno, Chandra")
    pub label: String,
    /// patient index shown before the switch
    pub from: Option<usize>,
    /// patient index asked for last
    pub to: usize,
    pub states: Vec<Snapshot>,
    /// the screen held still on the right patient in time
    pub settled: bool,
    /// milliseconds from the switch to the last state
    pub took_ms: f64,
    pub url: String,
}

const RECORDER: &str = r#"(cfg) => {
  const vis = e => !!(e.offsetWidth || e.offsetHeight || e.getClientRects().length);
  const text = sel => { try { return Array.from(document.querySelectorAll(sel)).filter(vis)
      .map(e => e.innerText || e.textContent || '').join('\n'); } catch (_) { return ''; } };
  const now = () => (document.timeline && document.timeline.currentTime != null)
      ? document.timeline.currentTime : performance.now();
  const snap = () => ({ t: now(), banner: text(cfg.banner), regions: cfg.regions.map(text),
      ids: cfg.idAttr ? Array.from(document.querySelectorAll('[' + cfg.idAttr + ']')).filter(vis)
        .map(e => e.getAttribute(cfg.idAttr)) : [] });
  if (window.__pneumaticPatientObs) window.__pneumaticPatientObs.disconnect();
  const st = window.__pneumaticPatient = { log: [], key: '', now };
  st.push = () => { const s = snap(); const k = JSON.stringify([s.banner, s.regions, s.ids]);
      if (k !== st.key) { st.key = k; st.log.push(s); } };
  const mo = new MutationObserver(() => st.push());
  mo.observe(document.documentElement, { subtree: true, childList: true, characterData: true, attributes: true });
  window.__pneumaticPatientObs = mo;
  st.push();
  return true;
}"#;

async fn install(tab: &Tab, screen: &Screen) -> Result<()> {
    let cfg = json!({
        "banner": screen.banner,
        "regions": screen.regions.iter().map(|r| r.selector.clone()).collect::<Vec<_>>(),
        "idAttr": screen.id_attr,
    });
    tab.eval(&format!("({RECORDER})({cfg})")).await?;
    Ok(())
}

/// Start a new run: keep only the current state in the log. Returns the page time.
async fn mark(tab: &Tab) -> Result<f64> {
    let v = tab
        .eval(
            "(() => { const st = window.__pneumaticPatient; if (!st) return null; st.push(); \
             st.log = st.log.slice(-1); return st.now(); })()",
        )
        .await?;
    Ok(v.as_f64().unwrap_or(0.0))
}

async fn states(tab: &Tab) -> Result<(Vec<Snapshot>, f64)> {
    let v = tab
        .eval(
            "(() => { const st = window.__pneumaticPatient; if (!st) return null; st.push(); \
             return { log: st.log, now: st.now() }; })()",
        )
        .await?;
    if v.is_null() {
        return Ok((Vec::new(), 0.0));
    }
    let log: Vec<Snapshot> = serde_json::from_value(v["log"].clone())?;
    Ok((log, v["now"].as_f64().unwrap_or(0.0)))
}

fn fill(template: &str, p: &Patient, for_url: bool) -> String {
    let enc = |s: &str| {
        if for_url {
            url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>()
        } else {
            s.to_string()
        }
    };
    template
        .replace("{mrn}", &enc(&p.mrn))
        .replace("{name}", &enc(&p.name))
}

async fn open(tab: &Tab, p: &Patient, o: &SwitchOptions) -> Result<()> {
    match &o.by {
        SwitchBy::Click(t) => tab.click(&fill(t, p, false)).await,
        SwitchBy::Url(t) => {
            tab.goto(&fill(t, p, true)).await?;
            install(tab, &o.screen).await
        }
    }
}

/// The patient the banner names, if exactly one.
fn banner_patient(s: &Snapshot, patients: &[Patient]) -> Option<usize> {
    let m = mentions(&s.banner, patients);
    (m.len() == 1).then(|| m[0].patient)
}

/// Is this state settled on `to`: the banner names `to` only and no region names anyone else.
fn right(s: &Snapshot, to: usize, patients: &[Patient]) -> bool {
    banner_patient(s, patients) == Some(to)
        && others_shown(s, to, patients).is_empty()
        && data_shown(s, to, patients)
}

/// When the patient has markers, the screen is not done until one region shows this
/// patient's data: an empty table is still loading, and an answer for the patient left
/// behind can still arrive.
fn data_shown(s: &Snapshot, to: usize, patients: &[Patient]) -> bool {
    patients[to].markers.is_empty()
        || s.regions.is_empty()
        || s.regions
            .iter()
            .any(|text| mentions(text, patients).iter().any(|m| m.patient == to))
}

/// Where another patient than `who` shows in the data: (region, patient, how).
fn others_shown(s: &Snapshot, who: usize, patients: &[Patient]) -> Vec<(String, usize, String)> {
    let mut out = Vec::new();
    for (i, text) in s.regions.iter().enumerate() {
        for m in mentions(text, patients) {
            if m.patient != who {
                out.push((format!("region {}", i + 1), m.patient, m.what.clone()));
            }
        }
    }
    let want = super::norm(&patients[who].mrn);
    for id in &s.ids {
        if super::norm(id) != want {
            let who = patients
                .iter()
                .position(|p| super::norm(&p.mrn) == super::norm(id))
                .unwrap_or(usize::MAX);
            out.push(("tagged element".into(), who, id.clone()));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Wait until the screen holds still on `to` for `quiet_ms`, or `settle_ms` passes.
async fn settle(
    tab: &Tab,
    to: usize,
    patients: &[Patient],
    o: &SwitchOptions,
    started: f64,
) -> Result<(Vec<Snapshot>, bool, f64)> {
    let deadline = Instant::now() + Duration::from_millis(o.settle_ms);
    loop {
        let (log, now) = states(tab).await?;
        let last = log.last();
        let still = last.is_some_and(|l| now - l.t >= o.quiet_ms as f64);
        if still && last.is_some_and(|l| right(l, to, patients)) {
            return Ok((log, true, now - started));
        }
        if Instant::now() >= deadline {
            return Ok((log, false, now - started));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// Read one run's states. `names` index the screen's regions for messages.
pub fn analyze(run: &SwitchRun, patients: &[Patient], screen: &Screen) -> SafetyReport {
    let mut r = SafetyReport::new("switch");
    r.checked.push(run.label.clone());
    let region_name = |label: &str| -> String {
        label
            .strip_prefix("region ")
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| screen.regions.get(n - 1))
            .map(|g| format!("\"{}\"", g.name))
            .unwrap_or_else(|| label.to_string())
    };
    let who = |i: usize| {
        patients
            .get(i)
            .map(|p| p.label())
            .unwrap_or_else(|| "a patient not in the test list".into())
    };
    let to = &patients[run.to];
    let Some(last) = run.states.last() else {
        r.add(
            "switch.no-screen",
            Severity::Medium,
            "nothing to read on the screen",
            "The banner and data regions were not found; check the selectors.",
            run.label.clone(),
            &run.url,
        );
        return r;
    };

    // the settled state
    let banner = mentions(&last.banner, patients);
    if banner.len() != 1 || banner[0].patient != run.to {
        let shows = if banner.is_empty() {
            format!("\"{}\"", clip(&last.banner, 80))
        } else {
            banner
                .iter()
                .map(|m| who(m.patient))
                .collect::<Vec<_>>()
                .join(" and ")
        };
        r.add(
            "switch.banner-wrong",
            Severity::High,
            format!("banner does not show {}", to.label()),
            "After the switch the patient banner must name the patient chosen, and only that \
             patient.",
            format!(
                "{}: asked for {}, banner shows {shows}",
                run.label,
                to.label()
            ),
            &run.url,
        );
    }
    let mut final_wrong = Vec::new();
    for (place, other, what) in others_shown(last, run.to, patients) {
        final_wrong.push(format!(
            "{} shows {} ({what})",
            region_name(&place),
            who(other)
        ));
    }
    if !final_wrong.is_empty() {
        r.add(
            "switch.wrong-patient",
            Severity::High,
            format!("another patient's data on {}'s screen", to.name),
            "After the switch settled, data belonging to another patient was on screen under \
             this patient's banner. Clinicians act on what the screen shows.",
            format!("{}: {}", run.label, final_wrong.join("; ")),
            &run.url,
        );
    }
    if !run.settled {
        r.add(
            "switch.not-settled",
            Severity::Medium,
            format!("screen did not settle on {}", to.label()),
            "The banner and the data did not hold still on the chosen patient in time.",
            format!("{} (gave up after {:.0} ms)", run.label, run.took_ms),
            &run.url,
        );
    }

    // the states on the way (the last one was judged above)
    let mut worst: Option<(f64, String)> = None;
    for (i, s) in run.states.iter().enumerate().take(run.states.len() - 1) {
        let Some(b) = banner_patient(s, patients) else {
            continue;
        };
        let others = others_shown(s, b, patients);
        if others.is_empty() {
            continue;
        }
        let lasted = run.states[i + 1].t - s.t;
        let what = others
            .iter()
            .map(|(place, o, what)| format!("{} showed {} ({what})", region_name(place), who(*o)))
            .collect::<Vec<_>>()
            .join("; ");
        let line = format!(
            "{}: banner {} while {what}, for {lasted:.0} ms",
            run.label,
            who(b)
        );
        if worst.as_ref().is_none_or(|(t, _)| lasted > *t) {
            worst = Some((lasted, line));
        }
    }
    if let Some((lasted, line)) = worst {
        r.add(
            "switch.mixed",
            if lasted >= 1000.0 {
                Severity::High
            } else {
                Severity::Medium
            },
            "one patient's banner over another patient's data while switching",
            "While the screen changed patient, the banner named one patient and a data region \
             still (or already) showed another's. Clear or hide the old data as soon as the \
             patient changes, and drop answers that arrive for a patient no longer shown.",
            line,
            &run.url,
        );
    }
    r
}

/// The order of the switches: settle on the first, then each patient in turn and back.
fn sequence(n: usize) -> Vec<usize> {
    let mut seq: Vec<usize> = (0..n).collect();
    seq.extend((0..n.saturating_sub(1)).rev());
    seq
}

/// Run the whole wrong-patient check; see the module notes.
pub async fn check(tab: &Tab, patients: &[Patient], o: &SwitchOptions) -> Result<SafetyReport> {
    if patients.len() < 2 {
        bail!("the wrong-patient check needs at least two test patients");
    }
    let mut report = SafetyReport::new("switch");
    let url = tab.url().await.unwrap_or_default();
    install(tab, &o.screen).await?;
    let mut current: Option<usize> = None;
    let run_one = async |label: String, steps: Vec<usize>, current: &mut Option<usize>| {
        let started = mark(tab).await?;
        for (k, &p) in steps.iter().enumerate() {
            if k > 0 {
                tokio::time::sleep(Duration::from_millis(o.rapid_gap_ms)).await;
            }
            open(tab, &patients[p], o).await?;
        }
        let to = *steps.last().unwrap();
        let (states, settled, took_ms) = settle(tab, to, patients, o, started).await?;
        let run = SwitchRun {
            label,
            from: *current,
            to,
            states,
            settled,
            took_ms,
            url: tab.url().await.unwrap_or_else(|_| url.clone()),
        };
        *current = Some(to);
        let mut r = analyze(&run, patients, &o.screen);
        if o.print {
            r.merge(print_now(tab, patients, to, o).await?);
        }
        anyhow::Ok(r)
    };
    let name = |i: usize| patients[i].name.clone();
    let mut last = None;
    for p in sequence(patients.len()) {
        let label = match last {
            None => format!("open {}", name(p)),
            Some(f) => format!("{} -> {}", name(f), name(p)),
        };
        report.merge(run_one(label, vec![p], &mut current).await?);
        last = Some(p);
    }
    if o.rapid {
        let all: Vec<usize> = (0..patients.len()).collect();
        let label = format!(
            "rapid: {}",
            all.iter().map(|&i| name(i)).collect::<Vec<_>>().join(", ")
        );
        report.merge(run_one(label, all, &mut current).await?);
        let here = current.unwrap_or(0);
        let there = (here + 1) % patients.len();
        let label = format!("rapid: {} -> {} -> {}", name(here), name(there), name(here));
        report.merge(run_one(label, vec![there, here], &mut current).await?);
    }
    Ok(report)
}

#[cfg(feature = "pdf")]
async fn print_now(
    tab: &Tab,
    patients: &[Patient],
    to: usize,
    o: &SwitchOptions,
) -> Result<SafetyReport> {
    use super::print::{self, PrintOptions, PrintRules};
    let bytes = match &o.print_button {
        Some(b) => print::print_via(tab, b, &PrintOptions::default()).await?,
        None => print::print_pdf(tab, &PrintOptions::default()).await?,
    };
    let pdf = crate::pdf::read(&bytes)?;
    let mut rules = PrintRules::for_patient(patients[to].clone());
    rules.others = patients
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != to)
        .map(|(_, p)| p.clone())
        .collect();
    rules.print_time = None;
    let mut r = print::check(&pdf, &rules);
    r.check = "switch".into();
    for f in &mut r.findings {
        f.evidence = format!(
            "printed after opening {}: {}",
            patients[to].name, f.evidence
        );
    }
    Ok(r)
}

#[cfg(not(feature = "pdf"))]
async fn print_now(
    _tab: &Tab,
    _patients: &[Patient],
    _to: usize,
    _o: &SwitchOptions,
) -> Result<SafetyReport> {
    bail!("printing needs the `pdf` feature")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps() -> Vec<Patient> {
        vec![
            Patient::new("Example, Alice", "MRN-1001").markers(&["Warfarin"]),
            Patient::new("Sample, Bruno", "MRN-1002").markers(&["Insulin glargine"]),
        ]
    }

    fn snap(t: f64, banner: &str, meds: &str) -> Snapshot {
        Snapshot {
            t,
            banner: banner.into(),
            regions: vec![meds.into()],
            ids: vec![],
        }
    }

    #[test]
    fn stale_rows_under_new_banner() {
        let screen = Screen::new("#b").region("medications", "#meds");
        let run = SwitchRun {
            label: "Alice -> Bruno".into(),
            from: Some(0),
            to: 1,
            states: vec![
                snap(0.0, "Example, Alice MRN-1001", "Warfarin 5 mg"),
                snap(10.0, "Sample, Bruno MRN-1002", "Warfarin 5 mg"),
                snap(
                    1500.0,
                    "Sample, Bruno MRN-1002",
                    "Insulin glargine 10 units",
                ),
            ],
            settled: true,
            took_ms: 1800.0,
            url: String::new(),
        };
        let r = analyze(&run, &ps(), &screen);
        assert_eq!(r.findings.len(), 1, "{}", r.summary(5));
        assert_eq!(r.findings[0].id, "switch.mixed");
        assert_eq!(r.findings[0].severity, Severity::High);
        assert!(r.findings[0].evidence.contains("\"medications\""));
    }

    #[test]
    fn loading_in_between_is_fine() {
        let screen = Screen::new("#b").region("medications", "#meds");
        let run = SwitchRun {
            label: "Alice -> Bruno".into(),
            to: 1,
            states: vec![
                snap(0.0, "Example, Alice MRN-1001", "Warfarin"),
                snap(5.0, "Sample, Bruno MRN-1002", "Loading..."),
                snap(400.0, "Sample, Bruno MRN-1002", "Insulin glargine"),
            ],
            settled: true,
            ..SwitchRun::default()
        };
        assert!(analyze(&run, &ps(), &screen).ok());
    }

    #[test]
    fn settled_on_the_wrong_rows() {
        let screen = Screen::new("#b").region("medications", "#meds");
        let run = SwitchRun {
            label: "rapid".into(),
            to: 0,
            states: vec![snap(0.0, "Example, Alice MRN-1001", "Insulin glargine")],
            settled: false,
            ..SwitchRun::default()
        };
        let r = analyze(&run, &ps(), &screen);
        let ids: Vec<&str> = r.findings.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["switch.wrong-patient", "switch.not-settled"]);
    }

    #[test]
    fn sequence_goes_there_and_back() {
        assert_eq!(sequence(3), vec![0, 1, 2, 1, 0]);
    }
}
