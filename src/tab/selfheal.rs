//! Self-healing on a tab: see [`crate::selfheal`].

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use super::Tab;
use crate::features::{FeatureMap, Verdict, capture, diff_page};
use crate::selfheal::{Drift, NoPick, SelfHealing, heals, mask_fingerprint, pick_heal};

/// Marks an inventory note that names a rename (`RENAMED_TO` + new name + \x1f + why).
const RENAMED_TO: &str = "\u{1e}renamed:";

impl Tab {
    /// Turn self-healing on (or change it): see [`crate::selfheal`]. Off by default.
    pub fn set_self_healing(&self, policy: SelfHealing) {
        *self.heal.policy.lock().unwrap_or_else(|e| e.into_inner()) = Some(policy);
    }

    /// Turn self-healing off. Selectors already healed on this tab stay healed.
    pub fn clear_self_healing(&self) {
        *self.heal.policy.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn self_healing(&self) -> Option<SelfHealing> {
        self.heal
            .policy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Every heal on this tab so far.
    pub fn drift(&self) -> Vec<Drift> {
        self.heal
            .drift
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Fingerprints of elements actions found by their own selector (with
    /// [`SelfHealing::learn`]), masked; merge them into a file with
    /// [`crate::selfheal::merge_fingerprints`] for the next run.
    pub fn learned_fingerprints(&self) -> BTreeMap<String, Value> {
        self.heal
            .learned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The selector a heal put in place of `selector` on this tab, if any.
    pub fn healed_selector(&self, selector: &str) -> Option<String> {
        self.heal.redirect(selector)
    }

    /// Whether a wait that has seen nothing for `elapsed` (of `timeout`) should try to heal.
    pub(crate) fn heal_due(&self, selector: &str, elapsed: Duration, timeout: Duration) -> bool {
        let p = self.heal.policy.lock().unwrap_or_else(|e| e.into_inner());
        let Some(p) = p.as_ref() else {
            return false;
        };
        heals(selector)
            && self.heal.redirect(selector).is_none()
            && elapsed >= p.after.min(timeout / 2)
    }

    /// Try to heal `selector`: on a confident pick, later calls for it use the healed selector
    /// and a [`Drift`] is recorded (`Ok(true)`). Otherwise the reason (for the failure
    /// message).
    pub(crate) async fn try_self_heal(
        &self,
        selector: &str,
        action: &str,
    ) -> std::result::Result<bool, String> {
        let Some(policy) = self.self_healing() else {
            return Ok(false);
        };
        let learned = self
            .heal
            .learned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(selector)
            .cloned();
        let (fp, source) = match (policy.fingerprints.get(selector), learned) {
            (Some(f), _) => (Some(f.clone()), "saved"),
            (None, Some(f)) => (Some(f), "learned"),
            (None, None) => (None, "selector"),
        };
        let answer =
            match tokio::time::timeout(Duration::from_secs(5), self.heal(selector, fp.as_ref(), 5))
                .await
            {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => return Err(format!("self-healing could not read the page: {e}")),
                Err(_) => return Err("self-healing timed out reading the page".into()),
            };
        // it matches again (the page caught up): nothing to heal
        if answer["count"].as_i64().unwrap_or(0) > 0 {
            return Ok(false);
        }
        // the feature inventory first: a missing feature is never healed
        let inventory = match &policy.features {
            Some(map) => match self.inventory_check(map, &answer).await {
                Ok(note) => note,
                Err(n) => return Err(n.reason()),
            },
            None => String::new(),
        };
        // a rename the feature inventory found may be proposed below the floor (see pick_heal);
        // that it is the element the inventory names is checked below
        let renamed = inventory.starts_with(RENAMED_TO);
        match pick_heal(&answer, policy.min_score, policy.min_margin, renamed) {
            Ok(p) => {
                if let Some(to) = inventory.strip_prefix(RENAMED_TO) {
                    let (to, _) = to.split_once('\u{1f}').unwrap_or((to, ""));
                    let name = p.name.as_str();
                    if crate::features::similarity(to, name) < 0.8 {
                        return Err(NoPick::NotTheRename {
                            best: p.selector,
                            renamed_to: format!("\"{to}\""),
                        }
                        .reason());
                    }
                }
                let inventory = match inventory.strip_prefix(RENAMED_TO) {
                    Some(rest) => {
                        let (to, why) = rest.split_once('\u{1f}').unwrap_or((rest, ""));
                        format!("renamed to \"{to}\" in the feature inventory ({why})")
                    }
                    None => inventory,
                };
                // a person's earlier decision, else the score decides
                let Some(approval) = policy.approval_for(selector, &p.selector, p.score) else {
                    return Err(format!(
                        "a person rejected healing `{selector}` to `{}` earlier (heal approvals \
                         file); fix the selector instead",
                        p.selector
                    ));
                };
                let url = self.url().await.unwrap_or_default();
                let url = crate::trace::mask_url(crate::sensitive::Scanner::default_ref(), &url);
                let d = Drift {
                    selector: selector.to_string(),
                    healed_to: p.selector.clone(),
                    kind: p.kind,
                    score: p.score,
                    runner_up: p.runner_up,
                    why: p.why,
                    action: action.to_string(),
                    url,
                    source: source.to_string(),
                    test: String::new(),
                    inventory,
                    approval,
                };
                tracing::warn!("{}", d.line());
                self.heal
                    .redirects
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(selector.to_string(), p.selector);
                self.heal
                    .drift
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(d);
                Ok(true)
            }
            Err(NoPick::NoCandidates) if fp.is_none() => Err(format!(
                "{}; no fingerprint was saved for this selector (record the test, pass its \
                 locators file, or run once green with learning on)",
                NoPick::NoCandidates.reason()
            )),
            Err(n) => Err(n.reason()),
        }
    }

    /// Compare the page with its baseline in `map` and say what that means for the element a
    /// heal answer's `hints` describe: `Err` when it must not be healed, else a note for the
    /// drift.
    async fn inventory_check(&self, map: &FeatureMap, answer: &Value) -> Result<String, NoPick> {
        let hints = &answer["hints"];
        let Ok(Ok(now)) = tokio::time::timeout(Duration::from_secs(5), capture(self)).await else {
            // without a reading of the page, do not guess: no heal
            return Err(NoPick::Missing {
                feature: "the element".into(),
                page: "this page (the inventory could not read it)".into(),
            });
        };
        let Some(base) = map.pages.get(&now.path) else {
            return Ok(format!(
                "no baseline for `{}` in the feature inventory",
                now.path
            ));
        };
        let d = diff_page(base, &now);
        match d.verdict(hints, Some(&now.path)) {
            Verdict::Missing(m) => Err(NoPick::Missing {
                feature: m.feature.describe(),
                page: now.path,
            }),
            Verdict::Moved(m) => Err(NoPick::Missing {
                feature: m.feature.describe(),
                page: m.from,
            }),
            Verdict::Renamed(r) => Ok(format!("{RENAMED_TO}{}\u{1f}{}", r.after.title(), r.why)),
            Verdict::Unknown | Verdict::Present => Ok(
                if base.features.iter().any(|f| f.matches_fingerprint(hints)) {
                    "still in the feature inventory for this page".into()
                } else {
                    "not in the feature inventory for this page".into()
                },
            ),
        }
    }

    /// Why self-healing last declined to act on this tab, with the selector, if it did: for a
    /// test that times out while its action is still waiting (the action's own message, which
    /// would say this, is then never seen).
    pub fn last_heal_refusal(&self) -> Option<String> {
        self.heal
            .last_refusal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Record the features of every page this tab acts on, for a feature inventory: each page
    /// the first time an action is about to act on it. Without this an inventory holds only
    /// the page a test ends on, so a button added to a page the test passes through (an order's
    /// own page, opened and left with Back) is never seen. Read them with
    /// [`Tab::recorded_pages`].
    pub fn record_pages(&self) {
        let mut p = self.heal.pages.lock().unwrap_or_else(|e| e.into_inner());
        if p.is_none() {
            *p = Some(BTreeMap::new());
        }
    }

    /// The pages [`Tab::record_pages`] recorded so far, in the order of their URLs.
    pub fn recorded_pages(&self) -> Vec<crate::features::PageFeatures> {
        self.heal
            .pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Before an action: record this page's features if [`Tab::record_pages`] is on and this
    /// page (its URL without query or fragment) was not recorded yet. Best effort: a page that
    /// cannot be read in 2 s is left out, and the action goes on.
    pub(crate) async fn note_page(&self) {
        if self
            .heal
            .pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
        {
            return;
        }
        let Ok(url) = self.url().await else { return };
        let key = page_key(&url);
        if key.is_empty()
            || self
                .heal
                .pages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|m| m.contains_key(&key))
        {
            return;
        }
        if let Ok(Ok(f)) =
            tokio::time::timeout(Duration::from_secs(2), crate::features::capture(self)).await
            && let Some(m) = self
                .heal
                .pages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
        {
            m.insert(key, f);
        }
    }

    /// After an action found its element by its own selector: keep that element's
    /// fingerprint, once per selector, when learning is on.
    pub(crate) async fn learn_selector(&self, selector: &str) {
        let learn = self
            .heal
            .policy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|p| p.learn && !p.fingerprints.contains_key(selector));
        if !learn || !heals(selector) || self.heal.redirect(selector).is_some() {
            return;
        }
        if self
            .heal
            .learned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(selector)
        {
            return;
        }
        let Ok(Ok(v)) =
            tokio::time::timeout(Duration::from_secs(2), self.describe(selector, false)).await
        else {
            return;
        };
        // one element, and not a secret field (its fingerprint never holds a value anyway)
        if v["count"].as_u64() != Some(1) {
            return;
        }
        if let Some(fp) = v.get("fingerprint").filter(|f| f.is_object()) {
            self.heal
                .learned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(selector.to_string(), mask_fingerprint(fp));
        }
    }
}

/// A page's URL without its query or fragment: one entry per page, whichever record it shows.
fn page_key(url: &str) -> String {
    if url.starts_with("about:") || url.starts_with("data:") {
        return String::new();
    }
    url.split(['?', '#']).next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::page_key;

    #[test]
    fn one_key_per_page_whatever_record_it_shows() {
        assert_eq!(
            page_key("http://h/desk/order.html?id=ORD-1002#lines"),
            "http://h/desk/order.html"
        );
        assert_eq!(page_key("http://h/desk/"), "http://h/desk/");
        assert_eq!(page_key("about:blank"), "");
        assert_eq!(page_key("data:text/html,<p>x"), "");
    }
}
