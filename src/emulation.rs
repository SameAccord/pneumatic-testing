//! Device and environment settings for a tab, like Playwright's context options: screen size
//! and pixel ratio, mobile layout and touch, user agent, location, time zone, locale, light or
//! dark colour scheme, being offline, and a slow network ([`network`] presets such as `3g` or
//! `hospital-wifi`). Set them with [`crate::Tab::emulate`]; each field
//! left `None` is not changed.
//!
//! Permissions (geolocation, notifications, clipboard...) belong to the browser, not the tab:
//! grant them with [`crate::Driver::grant_permissions`].

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// A screen size and the user agent of a real device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// device pixels per CSS pixel
    pub scale: f64,
    /// mobile layout: the page's `<meta name="viewport">` applies and scrollbars overlay
    pub mobile: bool,
    pub touch: bool,
    pub user_agent: String,
}

const IPHONE_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
const IPAD_UA: &str = "Mozilla/5.0 (iPad; CPU OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
const PIXEL_UA: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
const GALAXY_TAB_UA: &str = "Mozilla/5.0 (Linux; Android 13; SM-X700) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// The built-in devices, by name: `iPhone 14`, `iPhone SE`, `iPad Mini`, `Pixel 7`,
/// `Galaxy Tab S9`, `Desktop 1080p`, `Desktop 1366`. Sizes are in CSS pixels, portrait.
/// Chromium renders every one of them: a device's user agent and size change how the site
/// behaves, not which browser engine runs it.
pub fn devices() -> Vec<Device> {
    let d = |name: &str, width, height, scale, mobile, ua: &str| Device {
        name: name.into(),
        width,
        height,
        scale,
        mobile,
        touch: mobile,
        user_agent: ua.into(),
    };
    vec![
        d("iPhone 14", 390, 844, 3.0, true, IPHONE_UA),
        d("iPhone SE", 375, 667, 2.0, true, IPHONE_UA),
        d("iPad Mini", 768, 1024, 2.0, true, IPAD_UA),
        d("Pixel 7", 412, 915, 2.625, true, PIXEL_UA),
        d("Galaxy Tab S9", 800, 1280, 2.0, true, GALAXY_TAB_UA),
        d("Desktop 1080p", 1920, 1080, 1.0, false, DESKTOP_UA),
        d("Desktop 1366", 1366, 768, 1.0, false, DESKTOP_UA),
    ]
}

/// A built-in device by name (case and spaces don't matter: `pixel7`, `iphone 14`).
pub fn device(name: &str) -> Result<Device> {
    let key = |s: &str| {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
            .collect::<String>()
            .to_lowercase()
    };
    let want = key(name);
    let all = devices();
    match all.iter().find(|d| key(&d.name) == want) {
        Some(d) => Ok(d.clone()),
        None => bail!(
            "unknown device `{name}` (built in: {})",
            all.iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `light`, `dark` or `no-preference`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorScheme {
    Light,
    Dark,
    NoPreference,
}

impl ColorScheme {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "light" => Self::Light,
            "dark" => Self::Dark,
            "no-preference" => Self::NoPreference,
            _ => bail!("unknown colour scheme `{s}` (light, dark, no-preference)"),
        })
    }
    pub fn css(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::NoPreference => "no-preference",
        }
    }
}

/// A place for `navigator.geolocation` to report.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geolocation {
    pub latitude: f64,
    pub longitude: f64,
    /// metres
    #[serde(default = "default_accuracy")]
    pub accuracy: f64,
}

fn default_accuracy() -> f64 {
    10.0
}

impl Geolocation {
    pub fn new(latitude: f64, longitude: f64) -> Result<Self> {
        if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
            bail!("latitude must be -90..90 and longitude -180..180 (got {latitude}, {longitude})");
        }
        Ok(Self {
            latitude,
            longitude,
            accuracy: default_accuracy(),
        })
    }
}

/// A slow or lossy connection: added delay and capped bandwidth for every request of the tab
/// (`Network.emulateNetworkConditions`). Read it from a preset with [`network`], or from JSON
/// as a preset name (`"hospital-wifi"`) or the fields.
///
/// Chrome applies the delay and caps per request, between the network service and the page:
/// a 2 s preset makes each request take at least 2 s, WebSockets and the Blazor circuit
/// included. Service workers and the browser's own traffic are not slowed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "NetworkRepr")]
pub struct NetworkConditions {
    /// a preset's name, or empty for custom values
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// no network at all (as [`Emulation::offline`])
    #[serde(default)]
    pub offline: bool,
    /// delay added before each response starts, ms
    #[serde(default)]
    pub latency_ms: f64,
    /// download cap, kilobits per second; `None` is no cap
    #[serde(default)]
    pub download_kbps: Option<f64>,
    /// upload cap, kilobits per second; `None` is no cap
    #[serde(default)]
    pub upload_kbps: Option<f64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NetworkRepr {
    Preset(String),
    Custom {
        #[serde(default)]
        name: String,
        #[serde(default)]
        offline: bool,
        #[serde(default)]
        latency_ms: f64,
        #[serde(default)]
        download_kbps: Option<f64>,
        #[serde(default)]
        upload_kbps: Option<f64>,
    },
}

impl TryFrom<NetworkRepr> for NetworkConditions {
    type Error = anyhow::Error;
    fn try_from(r: NetworkRepr) -> Result<Self> {
        match r {
            NetworkRepr::Preset(p) => network(&p),
            NetworkRepr::Custom {
                name,
                offline,
                latency_ms,
                download_kbps,
                upload_kbps,
            } => {
                let n = Self {
                    name,
                    offline,
                    latency_ms,
                    download_kbps,
                    upload_kbps,
                };
                n.check()?;
                Ok(n)
            }
        }
    }
}

impl NetworkConditions {
    /// Full speed: no delay, no caps, online.
    pub fn none() -> Self {
        Self {
            name: "none".into(),
            offline: false,
            latency_ms: 0.0,
            download_kbps: None,
            upload_kbps: None,
        }
    }

    /// Delay and caps as given (kilobits per second; 0 or less is no cap).
    pub fn custom(latency_ms: f64, download_kbps: f64, upload_kbps: f64) -> Result<Self> {
        let cap = |k: f64| (k > 0.0).then_some(k);
        let n = Self {
            name: String::new(),
            offline: false,
            latency_ms,
            download_kbps: cap(download_kbps),
            upload_kbps: cap(upload_kbps),
        };
        n.check()?;
        Ok(n)
    }

    fn check(&self) -> Result<()> {
        if !self.latency_ms.is_finite() || self.latency_ms < 0.0 {
            bail!("latency must be 0 ms or more");
        }
        for k in [self.download_kbps, self.upload_kbps].into_iter().flatten() {
            if !k.is_finite() || k <= 0.0 {
                bail!("a bandwidth cap must be above 0 kbit/s (leave it out for no cap)");
            }
        }
        Ok(())
    }

    /// Whether this slows anything down (or cuts the network).
    pub fn is_throttled(&self) -> bool {
        self.offline
            || self.latency_ms > 0.0
            || self.download_kbps.is_some()
            || self.upload_kbps.is_some()
    }

    /// Bytes per second for DevTools, which wants -1 for no cap.
    pub fn download_bytes_per_s(&self) -> f64 {
        self.download_kbps.map_or(-1.0, |k| k * 1000.0 / 8.0)
    }
    pub fn upload_bytes_per_s(&self) -> f64 {
        self.upload_kbps.map_or(-1.0, |k| k * 1000.0 / 8.0)
    }

    /// `hospital-wifi (150 ms, 2000/1000 kbit/s)`
    pub fn describe(&self) -> String {
        if self.offline {
            return "offline".into();
        }
        if !self.is_throttled() {
            return "full speed".into();
        }
        let kbps = |k: Option<f64>| k.map_or("no cap".to_string(), |k| format!("{k}"));
        let values = format!(
            "{} ms, {}/{} kbit/s",
            self.latency_ms,
            kbps(self.download_kbps),
            kbps(self.upload_kbps)
        );
        if self.name.is_empty() {
            values
        } else {
            format!("{} ({values})", self.name)
        }
    }
}

/// The built-in network presets: `(name, latency ms, download kbit/s, upload kbit/s, note)`.
/// The 3G and 4G ones are Chrome DevTools' own throttling presets, so numbers measured here
/// match what someone sees in DevTools.
pub const NETWORK_PRESETS: [(&str, f64, f64, f64, &str); 5] = [
    (
        "slow-3g",
        2000.0,
        400.0,
        400.0,
        "DevTools \"Slow 3G\": a weak phone signal",
    ),
    (
        "3g",
        562.5,
        1440.0,
        675.0,
        "DevTools \"3G\" (was \"Fast 3G\"); also `fast-3g`",
    ),
    ("4g", 165.0, 8100.0, 1350.0, "DevTools \"Fast 4G\""),
    (
        "hospital-wifi",
        150.0,
        2000.0,
        1000.0,
        "a busy shared access point at the edge of its range: a workstation on wheels in a \
         corridor, or a ward at shift change",
    ),
    (
        "vpn",
        80.0,
        10000.0,
        5000.0,
        "a remote clinic or home worker on a site-to-site or client VPN",
    ),
];

/// A network preset by name (case, spaces, `-` and `_` don't matter: `Hospital Wi-Fi`,
/// `3G`, `slow_3g`), or `offline` / `none` (full speed).
pub fn network(name: &str) -> Result<NetworkConditions> {
    let key = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    let want = key(name);
    match want.as_str() {
        "none" | "off" | "full" | "fullspeed" | "online" => return Ok(NetworkConditions::none()),
        "offline" => {
            return Ok(NetworkConditions {
                name: "offline".into(),
                offline: true,
                ..NetworkConditions::none()
            });
        }
        "fast3g" => return network("3g"),
        _ => {}
    }
    match NETWORK_PRESETS.iter().find(|p| key(p.0) == want) {
        Some(&(name, latency, down, up, _)) => Ok(NetworkConditions {
            name: name.into(),
            offline: false,
            latency_ms: latency,
            download_kbps: Some(down),
            upload_kbps: Some(up),
        }),
        None => bail!(
            "unknown network preset `{name}` (built in: {}, offline, none)",
            NETWORK_PRESETS
                .iter()
                .map(|p| p.0)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Settings for [`crate::Tab::emulate`]. Fields left `None` stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Emulation {
    /// width, height, pixel ratio, mobile layout, touch and user agent together
    pub device: Option<Device>,
    /// CSS pixels; overrides the device's size
    pub viewport: Option<(u32, u32)>,
    pub user_agent: Option<String>,
    pub geolocation: Option<Geolocation>,
    /// IANA name, e.g. `America/Chicago`
    pub timezone: Option<String>,
    /// e.g. `en-GB`; changes `Intl` formatting and `navigator.language`
    pub locale: Option<String>,
    pub color_scheme: Option<ColorScheme>,
    /// no network at all; `navigator.onLine` becomes false and requests fail
    pub offline: Option<bool>,
    /// a slow connection: a preset name (`"hospital-wifi"`, `"3g"`) or delay and caps; see
    /// [`network`]. `offline` above, when set, wins over this one's `offline`.
    pub network: Option<NetworkConditions>,
}

impl Emulation {
    pub fn device(name: &str) -> Result<Self> {
        Ok(Self {
            device: Some(device(name)?),
            ..Default::default()
        })
    }
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_found_loosely() {
        assert_eq!(device("pixel7").unwrap().width, 412);
        assert_eq!(device("iPhone 14").unwrap().scale, 3.0);
        assert!(!device("desktop-1080p").unwrap().mobile);
        let e = device("Nokia 3310").unwrap_err().to_string();
        assert!(e.contains("Pixel 7"), "{e}");
    }

    #[test]
    fn locations_must_be_on_earth() {
        assert!(Geolocation::new(41.88, -87.63).is_ok());
        assert!(Geolocation::new(91.0, 0.0).is_err());
        assert!(Geolocation::new(0.0, -181.0).is_err());
    }

    #[test]
    fn settings_read_from_json() {
        let e: Emulation = serde_json::from_str(
            r#"{"color_scheme": "dark", "offline": true, "geolocation": {"latitude": 1, "longitude": 2}}"#,
        )
        .unwrap();
        assert_eq!(e.color_scheme, Some(ColorScheme::Dark));
        assert_eq!(e.geolocation.unwrap().accuracy, 10.0);
        assert!(!e.is_empty());
        assert!(Emulation::default().is_empty());
    }

    #[test]
    fn network_presets_are_found_loosely() {
        let w = network("Hospital Wi-Fi").unwrap();
        assert_eq!(w.name, "hospital-wifi");
        assert_eq!(w.latency_ms, 150.0);
        // DevTools wants bytes per second
        assert_eq!(w.download_bytes_per_s(), 250_000.0);
        assert_eq!(network("3G").unwrap().latency_ms, 562.5);
        assert_eq!(network("fast-3g").unwrap(), network("3g").unwrap());
        assert!(network("offline").unwrap().offline);
        let none = network("none").unwrap();
        assert!(!none.is_throttled());
        assert_eq!(none.download_bytes_per_s(), -1.0);
        let e = network("dial-up").unwrap_err().to_string();
        assert!(e.contains("hospital-wifi"), "{e}");
    }

    #[test]
    fn network_reads_from_json_as_name_or_values() {
        let e: Emulation = serde_json::from_str(r#"{"network": "slow-3g"}"#).unwrap();
        assert_eq!(e.network.unwrap().latency_ms, 2000.0);
        let e: Emulation =
            serde_json::from_str(r#"{"network": {"latency_ms": 300, "download_kbps": 512}}"#)
                .unwrap();
        let n = e.network.unwrap();
        assert_eq!(n.upload_bytes_per_s(), -1.0);
        assert_eq!(n.describe(), "300 ms, 512/no cap kbit/s");
        assert!(serde_json::from_str::<Emulation>(r#"{"network": "nope"}"#).is_err());
        assert!(serde_json::from_str::<Emulation>(r#"{"network": {"latency_ms": -5}}"#).is_err());
        assert!(
            NetworkConditions::custom(100.0, 0.0, -1.0)
                .unwrap()
                .upload_kbps
                .is_none()
        );
    }
}
