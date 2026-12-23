//! Seeded made-up data for the coverage pages: 5,000 records for the big grid, monthly sales for
//! the charts. The same seed gives the same rows on every machine, so a check can ask the
//! server for the source of truth (`/api/records?all=1`, `/api/sales`) and compare the page
//! with it.

use serde::Serialize;
use serde_json::{Value, json};

/// Rows behind `/api/records`.
pub const RECORD_TOTAL: usize = 5000;

pub const REGIONS: [&str; 5] = ["North", "South", "East", "West", "Central"];
pub const STATUSES: [&str; 4] = ["Open", "Shipped", "Closed", "Returned"];
const FIRST: [&str; 16] = [
    "Avery", "Blake", "Casey", "Drew", "Emery", "Finley", "Gray", "Harper", "Indy", "Jules", "Kai",
    "Lane", "Morgan", "Noel", "Oakley", "Parker",
];
const LAST: [&str; 12] = [
    "Example",
    "Sample",
    "Testwell",
    "Demo",
    "Mockley",
    "Placeholder",
    "Fixture",
    "Stub",
    "Dummy",
    "Synth",
    "Trial",
    "Pilot",
];

/// One made-up record.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Record {
    pub id: String,
    pub name: String,
    pub region: &'static str,
    /// in cents, so sums are exact
    #[serde(skip)]
    pub cents: i64,
    /// `1234.50`
    pub amount: String,
    /// `2026-03-07`
    pub date: String,
    pub status: &'static str,
}

/// A small fixed-seed generator (SplitMix64): the same numbers everywhere.
pub struct Seeded(u64);

impl Seeded {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// Days since 1970-01-01 to `YYYY-MM-DD` (proleptic Gregorian).
pub fn ymd(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

/// `123450` cents to `1234.50`.
pub fn money(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// All the records, in id order.
pub fn records() -> Vec<Record> {
    let mut rng = Seeded::new(20_261_218);
    // 2026-01-01
    let start = 20_454;
    (0..RECORD_TOTAL)
        .map(|i| {
            let cents = 500 + rng.below(250_000) as i64;
            let first = FIRST[rng.below(FIRST.len() as u64) as usize];
            let last = LAST[rng.below(LAST.len() as u64) as usize];
            Record {
                id: format!("R-{:05}", i + 1),
                name: format!("{first} {last}"),
                region: REGIONS[rng.below(REGIONS.len() as u64) as usize],
                cents,
                amount: money(cents),
                date: ymd(start + rng.below(365) as i64),
                status: STATUSES[rng.below(STATUSES.len() as u64) as usize],
            }
        })
        .collect()
}

/// What `/api/records` was asked for.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecordQuery {
    pub page: usize,
    pub size: usize,
    pub sort: String,
    pub desc: bool,
    pub q: String,
    pub region: String,
    pub status: String,
    /// every matching row, no paging (the source of truth for a check)
    pub all: bool,
}

impl RecordQuery {
    pub fn parse(q: &str) -> Self {
        let get = |k: &str| {
            q.split('&')
                .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
                .map(|v| super::percent_decode(&v.replace('+', " ")))
                .unwrap_or_default()
        };
        Self {
            page: get("page").parse().unwrap_or(0),
            size: get("size").parse().unwrap_or(25).clamp(1, 500),
            sort: get("sort"),
            desc: get("dir") == "desc",
            q: get("q").trim().to_lowercase(),
            region: get("region"),
            status: get("status"),
            all: get("all") == "1",
        }
    }
}

/// Filter, sort and page the records. Returns (rows of this page, rows matching).
pub fn query(all: &[Record], q: &RecordQuery) -> (Vec<Record>, usize) {
    let mut rows: Vec<Record> = all
        .iter()
        .filter(|r| q.region.is_empty() || r.region == q.region)
        .filter(|r| q.status.is_empty() || r.status == q.status)
        .filter(|r| {
            q.q.is_empty()
                || r.name.to_lowercase().contains(&q.q)
                || r.id.to_lowercase().contains(&q.q)
        })
        .cloned()
        .collect();
    match q.sort.as_str() {
        "name" => rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id))),
        "region" => rows.sort_by(|a, b| a.region.cmp(b.region).then(a.id.cmp(&b.id))),
        "amount" => rows.sort_by(|a, b| a.cents.cmp(&b.cents).then(a.id.cmp(&b.id))),
        "date" => rows.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id))),
        "status" => rows.sort_by(|a, b| a.status.cmp(b.status).then(a.id.cmp(&b.id))),
        _ => {}
    }
    if q.desc {
        rows.reverse();
    }
    let matched = rows.len();
    if q.all {
        return (rows, matched);
    }
    let start = q.page.saturating_mul(q.size).min(matched);
    let end = (start + q.size).min(matched);
    (rows[start..end].to_vec(), matched)
}

/// The `/api/records` answer: rows, how many matched, the page's amount total.
pub fn records_json(q: &RecordQuery) -> Value {
    let all = records();
    let (rows, matched) = query(&all, q);
    let page_total: i64 = rows.iter().map(|r| r.cents).sum();
    json!({
        "rows": rows,
        "matched": matched,
        "total": RECORD_TOTAL,
        "page": q.page,
        "size": if q.all { matched } else { q.size },
        "page_amount": money(page_total),
    })
}

pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Monthly made-up sales in two channels, whole numbers: `{months, series: [{name, values}]}`.
pub fn sales() -> Value {
    let mut rng = Seeded::new(7_331);
    let series: Vec<Value> = ["Online", "Store"]
        .iter()
        .map(|name| {
            let values: Vec<u64> = (0..12).map(|_| 20 + rng.below(80)).collect();
            json!({ "name": name, "values": values })
        })
        .collect();
    json!({ "months": MONTHS, "series": series, "unit": "orders" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_money() {
        assert_eq!(ymd(0), "1970-01-01");
        assert_eq!(ymd(20_454), "2026-01-01");
        assert_eq!(ymd(20_454 + 364), "2026-12-31");
        assert_eq!(money(123_405), "1234.05");
    }

    #[test]
    fn records_are_the_same_every_time() {
        let a = records();
        assert_eq!(a.len(), RECORD_TOTAL);
        assert_eq!(a, records());
        assert_eq!(a[0].id, "R-00001");
        assert!(a.iter().all(|r| r.date.starts_with("2026-")));
    }

    #[test]
    fn filter_sort_and_page() {
        let all = records();
        let q = RecordQuery::parse("region=West&sort=amount&dir=desc&page=1&size=10");
        let (rows, matched) = query(&all, &q);
        assert_eq!(rows.len(), 10);
        assert!(rows.iter().all(|r| r.region == "West"));
        assert!(rows.windows(2).all(|w| w[0].cents >= w[1].cents));
        assert_eq!(matched, all.iter().filter(|r| r.region == "West").count());
        let q = RecordQuery::parse("q=r-0001&all=1");
        let (rows, matched) = query(&all, &q);
        assert_eq!(matched, 10, "R-00010..R-00019");
        assert_eq!(rows.len(), 10);
        let v = records_json(&RecordQuery::parse("size=3"));
        assert_eq!(v["rows"].as_array().unwrap().len(), 3);
        assert_eq!(v["matched"], RECORD_TOTAL);
    }

    #[test]
    fn sales_have_twelve_months() {
        let s = sales();
        assert_eq!(s["series"][0]["values"].as_array().unwrap().len(), 12);
        assert_eq!(s, sales());
    }
}
