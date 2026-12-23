//! The Firefox profile pneumatic starts with: preferences written to a fresh profile's
//! `user.js`. Firefox reads them before anything else starts, so services that are switched off
//! here never run.

use anyhow::{Result, anyhow, bail};

use crate::driver::LaunchOptions;

/// A preference value as `user.js` writes it.
#[derive(Debug, Clone, PartialEq)]
pub enum Pref {
    Bool(bool),
    Int(i64),
    Str(String),
}

impl Pref {
    fn js(&self) -> String {
        match self {
            Pref::Bool(b) => b.to_string(),
            Pref::Int(i) => i.to_string(),
            Pref::Str(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
        }
    }
}

use Pref::{Bool, Int};

fn s(v: &str) -> Pref {
    Pref::Str(v.into())
}

/// Always set: what a remote-controlled browser needs (no first-run pages, no default-browser
/// question, no crash-restore prompt, no modal "slow script" dialog, the last tab may close).
fn base() -> Vec<(&'static str, Pref)> {
    vec![
        ("browser.shell.checkDefaultBrowser", Bool(false)),
        ("browser.startup.homepage_override.mstone", s("ignore")),
        ("browser.startup.page", Int(0)),
        ("browser.startup.homepage", s("about:blank")),
        ("startup.homepage_welcome_url", s("")),
        ("startup.homepage_welcome_url.additional", s("")),
        ("browser.aboutwelcome.enabled", Bool(false)),
        ("trailhead.firstrun.didSeeAboutWelcome", Bool(true)),
        ("datareporting.policy.firstRunURL", s("")),
        ("browser.sessionstore.resume_from_crash", Bool(false)),
        ("toolkit.startup.max_resumed_crashes", Int(-1)),
        ("browser.tabs.closeWindowWithLastTab", Bool(false)),
        ("browser.tabs.warnOnClose", Bool(false)),
        ("dom.max_script_run_time", Int(0)),
        ("dom.max_chrome_script_run_time", Int(0)),
        ("dom.disable_open_during_load", Bool(false)),
        ("signon.rememberSignons", Bool(false)),
        ("signon.autofillForms", Bool(false)),
        // WebDriver BiDi only; Firefox removed its CDP endpoint in 129
        ("remote.active-protocols", Int(1)),
        ("remote.prefs.recommended", Bool(true)),
    ]
}

/// [`LaunchOptions::lean`]: services a test run never uses, none of which changes what a page
/// sees: updates, telemetry and studies, Safe Browsing lists, Pocket, sync, captive-portal and
/// connectivity probes, prefetching, translations and the AI chat sidebar, remote settings.
fn lean() -> Vec<(&'static str, Pref)> {
    vec![
        ("app.update.disabledForTesting", Bool(true)),
        ("app.update.enabled", Bool(false)),
        ("app.normandy.enabled", Bool(false)),
        ("app.shield.optoutstudies.enabled", Bool(false)),
        ("browser.newtabpage.enabled", Bool(false)),
        ("browser.newtab.preload", Bool(false)),
        (
            "browser.newtabpage.activity-stream.feeds.system.topstories",
            Bool(false),
        ),
        (
            "browser.newtabpage.activity-stream.feeds.telemetry",
            Bool(false),
        ),
        ("browser.safebrowsing.malware.enabled", Bool(false)),
        ("browser.safebrowsing.phishing.enabled", Bool(false)),
        ("browser.safebrowsing.downloads.enabled", Bool(false)),
        ("browser.safebrowsing.blockedURIs.enabled", Bool(false)),
        ("browser.safebrowsing.update.enabled", Bool(false)),
        ("browser.ping-centre.telemetry", Bool(false)),
        ("browser.search.update", Bool(false)),
        ("browser.search.geoip.url", s("")),
        ("browser.region.network.url", s("")),
        ("browser.region.update.enabled", Bool(false)),
        ("browser.uitour.enabled", Bool(false)),
        ("browser.discovery.enabled", Bool(false)),
        ("browser.pocket.enabled", Bool(false)),
        ("extensions.pocket.enabled", Bool(false)),
        ("extensions.update.enabled", Bool(false)),
        ("extensions.getAddons.cache.enabled", Bool(false)),
        ("extensions.blocklist.enabled", Bool(false)),
        ("extensions.formautofill.addresses.enabled", Bool(false)),
        ("extensions.formautofill.creditCards.enabled", Bool(false)),
        ("extensions.screenshots.disabled", Bool(true)),
        ("datareporting.healthreport.uploadEnabled", Bool(false)),
        ("datareporting.policy.dataSubmissionEnabled", Bool(false)),
        ("toolkit.telemetry.enabled", Bool(false)),
        ("toolkit.telemetry.unified", Bool(false)),
        ("toolkit.telemetry.server", s("")),
        ("services.sync.engine.addons", Bool(false)),
        ("identity.fxaccounts.enabled", Bool(false)),
        ("network.captive-portal-service.enabled", Bool(false)),
        ("network.connectivity-service.enabled", Bool(false)),
        ("network.dns.disablePrefetch", Bool(true)),
        ("network.prefetch-next", Bool(false)),
        ("network.predictor.enabled", Bool(false)),
        ("network.http.speculative-parallel-limit", Int(0)),
        ("geo.provider.network.url", s("")),
        ("media.gmp-manager.updateEnabled", Bool(false)),
        ("media.gmp-gmpopenh264.enabled", Bool(false)),
        (
            "security.remote_settings.crlite_filters.enabled",
            Bool(false),
        ),
        ("services.settings.server", s("")),
        ("browser.translations.enable", Bool(false)),
        ("browser.ml.enable", Bool(false)),
        ("browser.ml.chat.enabled", Bool(false)),
        ("dom.push.enabled", Bool(false)),
    ]
}

/// [`LaunchOptions::memory_saver`]: as few processes as Firefox allows. One content process for
/// every site (site isolation, "Fission", off: fine for your own app, not for browsing
/// untrusted sites), nothing started ahead of time or kept alive spare, no separate GPU, media
/// or socket processes, no back-forward cache, no disk cache.
fn memory_saver() -> Vec<(&'static str, Pref)> {
    vec![
        ("fission.autostart", Bool(false)),
        ("fission.webContentIsolationStrategy", Int(0)),
        ("dom.ipc.processCount", Int(1)),
        ("dom.ipc.processCount.webIsolated", Int(1)),
        ("dom.ipc.processPrelaunch.enabled", Bool(false)),
        ("dom.ipc.keepProcessesAlive.web", Int(0)),
        (
            "browser.tabs.remote.separatePrivilegedContentProcess",
            Bool(false),
        ),
        (
            "browser.tabs.remote.separatePrivilegedMozillaWebContentProcess",
            Bool(false),
        ),
        ("browser.tabs.remote.separateFileUriProcess", Bool(false)),
        ("extensions.webextensions.remote", Bool(false)),
        ("layers.gpu-process.enabled", Bool(false)),
        ("media.rdd-process.enabled", Bool(false)),
        ("media.utility-process.enabled", Bool(false)),
        ("network.process.enabled", Bool(false)),
        ("browser.sessionhistory.max_total_viewers", Int(0)),
        ("browser.cache.disk.enable", Bool(false)),
        ("browser.cache.memory.capacity", Int(16384)),
    ]
}

/// Every preference for these options, in the order `user.js` gets them (later wins).
pub fn for_options(o: &LaunchOptions) -> Result<Vec<(String, Pref)>> {
    let mut p: Vec<(&str, Pref)> = base();
    if o.lean {
        p.extend(lean());
    }
    if o.memory_saver || o.single_process {
        p.extend(memory_saver());
    }
    if o.block.images {
        p.push(("permissions.default.image", Int(2)));
    }
    if o.block.fonts {
        p.push(("gfx.downloadable_fonts.enabled", Bool(false)));
        p.push(("browser.display.use_document_fonts", Int(0)));
    }
    if o.block.media {
        // nothing plays and nothing is fetched ahead: <video>/<audio> download only on play
        p.push(("media.autoplay.default", Int(5)));
        p.push(("media.autoplay.blocking_policy", Int(2)));
        p.push(("media.preload.default", Int(0)));
        p.push(("media.preload.auto", Int(0)));
    }
    if o.block.stylesheets {
        bail!(
            "Firefox: blocking stylesheets is not supported (images, fonts and media are); \
             use Chrome or Edge for that"
        );
    }
    let mut out: Vec<(String, Pref)> = p.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    out.extend(proxy(o.proxy.as_deref(), &o.proxy_bypass)?);
    out.extend(integrated_auth(&o.auth_server_allowlist));
    Ok(out)
}

/// Windows sign-in (Kerberos and NTLM) for [`LaunchOptions::auth_server_allowlist`]. Firefox
/// takes domain suffixes, so Chrome's `*.corp.example` becomes `.corp.example`.
pub fn integrated_auth(allowlist: &[String]) -> Vec<(String, Pref)> {
    let hosts: Vec<String> = allowlist
        .iter()
        .flat_map(|h| h.split(','))
        .map(|h| h.trim().trim_start_matches('*').to_string())
        .filter(|h| !h.is_empty())
        .collect();
    if hosts.is_empty() {
        return Vec::new();
    }
    let list = hosts.join(",");
    vec![
        ("network.negotiate-auth.trusted-uris".into(), s(&list)),
        ("network.automatic-ntlm-auth.trusted-uris".into(), s(&list)),
    ]
}

/// Proxy preferences: `None` reads `PNEUMATIC_PROXY`, empty means none. Firefox skips the proxy for
/// localhost unless told otherwise, so local apps are sent through it too (like Chrome's
/// `<-loopback>`).
pub fn proxy(proxy: Option<&str>, bypass: &[String]) -> Result<Vec<(String, Pref)>> {
    let env = std::env::var("PNEUMATIC_PROXY").ok();
    let Some(p) = proxy
        .or(env.as_deref())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return Ok(Vec::new());
    };
    let with_scheme = if p.contains("://") {
        p.to_string()
    } else {
        format!("http://{p}")
    };
    let u = url::Url::parse(&with_scheme).map_err(|e| anyhow!("proxy `{p}`: {e}"))?;
    let host = u
        .host_str()
        .ok_or_else(|| anyhow!("proxy `{p}`: no host"))?
        .to_string();
    let port = i64::from(
        u.port_or_known_default()
            .ok_or_else(|| anyhow!("proxy `{p}`: no port"))?,
    );
    if !u.username().is_empty() || u.password().is_some() {
        bail!("proxy `{p}`: give the address without a user name or password");
    }
    let mut out: Vec<(String, Pref)> = vec![
        ("network.proxy.type".into(), Int(1)),
        ("network.proxy.allow_hijacking_localhost".into(), Bool(true)),
        ("network.proxy.no_proxies_on".into(), s(&bypass.join(", "))),
    ];
    match u.scheme() {
        "http" | "https" => {
            for k in ["http", "ssl"] {
                out.push((format!("network.proxy.{k}"), s(&host)));
                out.push((format!("network.proxy.{k}_port"), Int(port)));
            }
        }
        "socks4" | "socks5" => {
            out.push(("network.proxy.socks".into(), s(&host)));
            out.push(("network.proxy.socks_port".into(), Int(port)));
            let v = if u.scheme() == "socks4" { 4 } else { 5 };
            out.push(("network.proxy.socks_version".into(), Int(v)));
            out.push(("network.proxy.socks_remote_dns".into(), Bool(true)));
        }
        _ => bail!("proxy `{p}`: give host:port, http://host:port or socks5://host:port"),
    }
    Ok(out)
}

/// The `user.js` text for these preferences.
pub fn user_js(prefs: &[(String, Pref)]) -> String {
    let mut s = String::from("// written by pneumatic for one run; deleted when it closes\n");
    for (k, v) in prefs {
        s.push_str(&format!(
            "user_pref({}, {});\n",
            serde_json::to_string(k).unwrap_or_default(),
            v.js()
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::BlockOptions;

    fn get<'a>(p: &'a [(String, Pref)], k: &str) -> Option<&'a Pref> {
        p.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v)
    }

    #[test]
    fn options_choose_the_preferences() {
        let o = LaunchOptions {
            proxy: Some(String::new()),
            ..Default::default()
        };
        let p = for_options(&o).unwrap();
        assert_eq!(get(&p, "toolkit.telemetry.enabled"), Some(&Bool(false)));
        assert_eq!(get(&p, "network.negotiate-auth.trusted-uris"), None);
        let auth = integrated_auth(&["*.corp.example, ehr.test".into()]);
        assert_eq!(auth[0].1, s(".corp.example,ehr.test"));
        assert_eq!(auth[1].0, "network.automatic-ntlm-auth.trusted-uris");
        assert_eq!(get(&p, "dom.ipc.processCount"), None);
        assert_eq!(get(&p, "network.proxy.type"), None);

        let o = LaunchOptions {
            lean: false,
            memory_saver: true,
            block: BlockOptions {
                images: true,
                ..Default::default()
            },
            proxy: Some("127.0.0.1:8080".into()),
            proxy_bypass: vec!["*.internal".into()],
            ..Default::default()
        };
        let p = for_options(&o).unwrap();
        assert_eq!(get(&p, "toolkit.telemetry.enabled"), None);
        assert_eq!(get(&p, "dom.ipc.processCount"), Some(&Int(1)));
        assert_eq!(get(&p, "permissions.default.image"), Some(&Int(2)));
        assert_eq!(get(&p, "network.proxy.ssl"), Some(&s("127.0.0.1")));
        assert_eq!(get(&p, "network.proxy.ssl_port"), Some(&Int(8080)));
        assert_eq!(
            get(&p, "network.proxy.allow_hijacking_localhost"),
            Some(&Bool(true))
        );
        assert_eq!(
            get(&p, "network.proxy.no_proxies_on"),
            Some(&s("*.internal"))
        );

        let o = LaunchOptions {
            block: BlockOptions {
                media: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let p = for_options(&o).unwrap();
        assert_eq!(get(&p, "media.autoplay.default"), Some(&Int(5)));

        let o = LaunchOptions {
            block: BlockOptions {
                stylesheets: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(for_options(&o).is_err());
    }

    #[test]
    fn socks_and_bad_proxies() {
        let p = proxy(Some("socks5://10.0.0.1:1080"), &[]).unwrap();
        assert_eq!(get(&p, "network.proxy.socks_version"), Some(&Int(5)));
        assert_eq!(get(&p, "network.proxy.socks_port"), Some(&Int(1080)));
        assert!(proxy(Some("ftp://x:1"), &[]).is_err());
        assert!(proxy(Some("http://u:pw@x:1"), &[]).is_err());
    }

    #[test]
    fn user_js_quotes_strings() {
        let js = user_js(&[
            ("a.b".into(), Bool(true)),
            ("c".into(), Int(-1)),
            ("d".into(), s("say \"hi\"")),
        ]);
        assert!(js.contains("user_pref(\"a.b\", true);"));
        assert!(js.contains("user_pref(\"c\", -1);"));
        assert!(js.contains(r#"user_pref("d", "say \"hi\"");"#));
    }
}
