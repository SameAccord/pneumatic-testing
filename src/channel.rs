//! Which browser to drive. Every channel here speaks the Chrome DevTools Protocol, so Google
//! Chrome, Microsoft Edge, Playwright's Chromium and the slim `chrome-headless-shell` all go
//! through the same code path.
//!
//! Names follow Playwright's `channel` option: `chrome`, `chrome-beta`, `chrome-dev`,
//! `chrome-canary`, `msedge`, `msedge-beta`, `msedge-dev`, `msedge-canary`, plus `chromium`
//! (Playwright's downloaded Chromium) and `chromium-headless-shell`.
//!
//! `lightpanda` is a trial channel: the Lightpanda headless browser
//! (<https://github.com/lightpanda-io/browser>), a separate engine with its own DOM and no
//! rendering, reached over CDP. It is never picked automatically; see docs/low-memory.md for
//! what works with it.
//!
//! Firefox speaks WebDriver BiDi instead and has its own launcher, [`crate::firefox`]. WebKit
//! is not supported yet; see the README's "Browsers" section.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    /// Playwright's downloaded Chromium (`ms-playwright/chromium-*`).
    Chromium,
    /// Playwright's downloaded `chrome-headless-shell`: smallest and fastest, headless only.
    HeadlessShell,
    Chrome,
    ChromeBeta,
    ChromeDev,
    ChromeCanary,
    Msedge,
    MsedgeBeta,
    MsedgeDev,
    MsedgeCanary,
    /// Lightpanda (trial): a headless engine with no rendering, started as a CDP server.
    /// Never chosen automatically. Found through `PNEUMATIC_LIGHTPANDA` or `PATH`.
    Lightpanda,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Mac,
    Linux,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Linux
        }
    }
}

impl Channel {
    pub const ALL: [Channel; 11] = [
        Channel::Chromium,
        Channel::HeadlessShell,
        Channel::Chrome,
        Channel::ChromeBeta,
        Channel::ChromeDev,
        Channel::ChromeCanary,
        Channel::Msedge,
        Channel::MsedgeBeta,
        Channel::MsedgeDev,
        Channel::MsedgeCanary,
        Channel::Lightpanda,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Channel::Chromium => "chromium",
            Channel::HeadlessShell => "chromium-headless-shell",
            Channel::Chrome => "chrome",
            Channel::ChromeBeta => "chrome-beta",
            Channel::ChromeDev => "chrome-dev",
            Channel::ChromeCanary => "chrome-canary",
            Channel::Msedge => "msedge",
            Channel::MsedgeBeta => "msedge-beta",
            Channel::MsedgeDev => "msedge-dev",
            Channel::MsedgeCanary => "msedge-canary",
            Channel::Lightpanda => "lightpanda",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim().to_ascii_lowercase();
        let alias = match s.as_str() {
            "edge" | "microsoft-edge" => "msedge",
            "edge-beta" => "msedge-beta",
            "edge-dev" => "msedge-dev",
            "edge-canary" => "msedge-canary",
            "headless-shell" | "chrome-headless-shell" | "shell" => "chromium-headless-shell",
            "google-chrome" | "chrome-stable" => "chrome",
            other => other,
        };
        for c in Channel::ALL {
            if c.name() == alias {
                return Ok(c);
            }
        }
        let names: Vec<&str> = Channel::ALL.iter().map(|c| c.name()).collect();
        bail!(
            "unknown browser channel `{s}` (use one of: {})",
            names.join(", ")
        )
    }

    /// The headless shell and Lightpanda cannot open a window.
    pub fn supports_headed(self) -> bool {
        !matches!(self, Channel::HeadlessShell | Channel::Lightpanda)
    }

    /// A Chromium build (every channel but Lightpanda): screenshots, PDFs, tracing and the
    /// rest of the Chrome DevTools Protocol are there.
    pub fn is_chromium(self) -> bool {
        self != Channel::Lightpanda
    }

    pub fn is_edge(self) -> bool {
        matches!(
            self,
            Channel::Msedge | Channel::MsedgeBeta | Channel::MsedgeDev | Channel::MsedgeCanary
        )
    }

    /// Where this channel is usually installed on `os`. `env` reads environment variables
    /// (injected so the lists can be tested on any machine). Playwright's own downloads are
    /// handled separately by [`playwright_browsers`].
    pub fn install_paths(self, os: Os, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if self == Channel::Lightpanda {
            return lightpanda_paths(os, env);
        }
        match os {
            Os::Windows => {
                let pf = env("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
                let pf86 =
                    env("ProgramFiles(x86)").unwrap_or_else(|| r"C:\Program Files (x86)".into());
                let local = env("LOCALAPPDATA");
                let (vendor, dir, exe) = match self {
                    Channel::Chrome => ("Google", "Chrome", "chrome.exe"),
                    Channel::ChromeBeta => ("Google", "Chrome Beta", "chrome.exe"),
                    Channel::ChromeDev => ("Google", "Chrome Dev", "chrome.exe"),
                    Channel::ChromeCanary => ("Google", "Chrome SxS", "chrome.exe"),
                    Channel::Msedge => ("Microsoft", "Edge", "msedge.exe"),
                    Channel::MsedgeBeta => ("Microsoft", "Edge Beta", "msedge.exe"),
                    Channel::MsedgeDev => ("Microsoft", "Edge Dev", "msedge.exe"),
                    Channel::MsedgeCanary => ("Microsoft", "Edge SxS", "msedge.exe"),
                    Channel::Chromium | Channel::HeadlessShell | Channel::Lightpanda => return out,
                };
                let rel = Path::new(vendor).join(dir).join("Application").join(exe);
                // Canary builds install per user only; the rest can be in any of the three.
                if let Some(l) = &local {
                    out.push(Path::new(l).join(&rel));
                }
                if !matches!(self, Channel::ChromeCanary | Channel::MsedgeCanary) {
                    out.push(Path::new(&pf).join(&rel));
                    out.push(Path::new(&pf86).join(&rel));
                }
            }
            Os::Mac => {
                let app = match self {
                    Channel::Chrome => "Google Chrome",
                    Channel::ChromeBeta => "Google Chrome Beta",
                    Channel::ChromeDev => "Google Chrome Dev",
                    Channel::ChromeCanary => "Google Chrome Canary",
                    Channel::Msedge => "Microsoft Edge",
                    Channel::MsedgeBeta => "Microsoft Edge Beta",
                    Channel::MsedgeDev => "Microsoft Edge Dev",
                    Channel::MsedgeCanary => "Microsoft Edge Canary",
                    Channel::Chromium | Channel::HeadlessShell | Channel::Lightpanda => return out,
                };
                let rel = format!("{app}.app/Contents/MacOS/{app}");
                out.push(Path::new("/Applications").join(&rel));
                if let Some(h) = env("HOME") {
                    out.push(Path::new(&h).join("Applications").join(&rel));
                }
            }
            Os::Linux => {
                let paths: &[&str] = match self {
                    Channel::Chrome => &[
                        "/opt/google/chrome/chrome",
                        "/usr/bin/google-chrome-stable",
                        "/usr/bin/google-chrome",
                    ],
                    Channel::ChromeBeta => &[
                        "/opt/google/chrome-beta/chrome",
                        "/usr/bin/google-chrome-beta",
                    ],
                    Channel::ChromeDev => &[
                        "/opt/google/chrome-unstable/chrome",
                        "/usr/bin/google-chrome-unstable",
                    ],
                    Channel::ChromeCanary => &["/opt/google/chrome-canary/chrome"],
                    Channel::Msedge => &[
                        "/opt/microsoft/msedge/msedge",
                        "/usr/bin/microsoft-edge-stable",
                        "/usr/bin/microsoft-edge",
                    ],
                    Channel::MsedgeBeta => &[
                        "/opt/microsoft/msedge-beta/msedge",
                        "/usr/bin/microsoft-edge-beta",
                    ],
                    Channel::MsedgeDev => &[
                        "/opt/microsoft/msedge-dev/msedge",
                        "/usr/bin/microsoft-edge-dev",
                    ],
                    Channel::MsedgeCanary => &["/opt/microsoft/msedge-canary/msedge"],
                    // a distro Chromium counts as "chromium" when Playwright's is missing
                    Channel::Chromium => &[
                        "/usr/bin/chromium",
                        "/usr/bin/chromium-browser",
                        "/snap/bin/chromium",
                    ],
                    Channel::HeadlessShell | Channel::Lightpanda => &[],
                };
                out.extend(paths.iter().map(PathBuf::from));
            }
        }
        out
    }
}

/// Where to look for Lightpanda: `PNEUMATIC_LIGHTPANDA`, then each `PATH` folder, then
/// `~/.local/bin`. Lightpanda publishes Linux and macOS builds only.
fn lightpanda_paths(os: Os, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = env("PNEUMATIC_LIGHTPANDA") {
        out.push(PathBuf::from(p));
    }
    let exe = if os == Os::Windows {
        "lightpanda.exe"
    } else {
        "lightpanda"
    };
    let sep = if os == Os::Windows { ';' } else { ':' };
    if let Some(path) = env("PATH") {
        out.extend(
            path.split(sep)
                .filter(|d| !d.is_empty())
                .map(|d| Path::new(d).join(exe)),
        );
    }
    if let Some(h) = env("HOME") {
        out.push(Path::new(&h).join(".local/bin").join(exe));
    }
    out
}

impl std::fmt::Display for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Folders where Playwright keeps downloaded browsers, in the order Playwright itself checks.
pub fn playwright_roots(env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(p) = env("PLAYWRIGHT_BROWSERS_PATH").filter(|p| p != "0") {
        roots.push(PathBuf::from(p));
    }
    if let Some(p) = env("LOCALAPPDATA") {
        roots.push(Path::new(&p).join("ms-playwright"));
    }
    if let Some(p) = env("HOME") {
        roots.push(Path::new(&p).join(".cache/ms-playwright"));
        roots.push(Path::new(&p).join("Library/Caches/ms-playwright"));
    }
    roots
}

/// Executables inside Playwright's download folders for `Chromium` or `HeadlessShell`, newest
/// revision first. Other channels return nothing.
pub fn playwright_browsers(
    channel: Channel,
    roots: &[PathBuf],
    list_dir: &dyn Fn(&Path) -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    let (prefix, rels): (&str, &[&str]) = match channel {
        Channel::HeadlessShell => (
            "chromium_headless_shell-",
            &[
                "chrome-headless-shell-linux64/chrome-headless-shell",
                "chrome-headless-shell-win64/chrome-headless-shell.exe",
                "chrome-headless-shell-mac-arm64/chrome-headless-shell",
                "chrome-headless-shell-mac-x64/chrome-headless-shell",
                "chrome-linux/headless_shell",
            ],
        ),
        Channel::Chromium => (
            "chromium-",
            &[
                "chrome-linux64/chrome",
                "chrome-linux/chrome",
                "chrome-win64/chrome.exe",
                "chrome-win/chrome.exe",
                "chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium",
                "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
            ],
        ),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for root in roots {
        let mut dirs: Vec<(u64, PathBuf)> = list_dir(root)
            .into_iter()
            .filter_map(|p| {
                let n = p.file_name()?.to_str()?.to_string();
                let rev = n.strip_prefix(prefix)?.parse::<u64>().ok()?;
                Some((rev, p))
            })
            .collect();
        // numeric sort, so revision 1200 beats 999
        dirs.sort_by_key(|d| std::cmp::Reverse(d.0));
        for (_, d) in dirs {
            for rel in rels {
                out.push(d.join(rel));
            }
        }
    }
    out
}

/// Every candidate for `channel`, in the order they are tried.
pub fn candidates(
    channel: Channel,
    os: Os,
    env: &dyn Fn(&str) -> Option<String>,
    list_dir: &dyn Fn(&Path) -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    let mut out = playwright_browsers(channel, &playwright_roots(env), list_dir);
    out.extend(channel.install_paths(os, env));
    out
}

/// The order used when no channel is given: the slim headless shell when headless (smallest
/// memory), then Playwright's Chromium, then installed Chrome, then installed Edge (always
/// present on Windows 10/11), then pre-release builds.
pub fn auto_order(headless: bool) -> Vec<Channel> {
    let mut v = Vec::new();
    if headless {
        v.push(Channel::HeadlessShell);
    }
    v.extend([
        Channel::Chromium,
        Channel::Chrome,
        Channel::Msedge,
        Channel::ChromeBeta,
        Channel::MsedgeBeta,
        Channel::ChromeDev,
        Channel::MsedgeDev,
        Channel::ChromeCanary,
        Channel::MsedgeCanary,
    ]);
    v
}

fn real_env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn real_list(p: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(p)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// Find the binary for one channel on this machine.
pub fn find(channel: Channel) -> Option<PathBuf> {
    candidates(channel, Os::current(), &real_env, &real_list)
        .into_iter()
        .find(|p| p.is_file())
}

/// A browser to launch: the binary and the channel it came from (`None` when the path was
/// given directly and does not look like a known channel).
#[derive(Debug, Clone)]
pub struct Resolved {
    pub path: PathBuf,
    pub channel: Option<Channel>,
}

/// Pick the browser: an explicit executable wins, then `PNEUMATIC_CHROME`, then the channel
/// (argument or `PNEUMATIC_CHANNEL`), then [`auto_order`].
pub fn resolve(
    executable: Option<&Path>,
    channel: Option<Channel>,
    headless: bool,
) -> Result<Resolved> {
    if let Some(p) = executable {
        return Ok(Resolved {
            path: p.to_path_buf(),
            channel: guess_channel(p),
        });
    }
    if let Some(p) = real_env("PNEUMATIC_CHROME") {
        let p = PathBuf::from(p);
        if p.is_file() {
            let channel = guess_channel(&p);
            return Ok(Resolved { path: p, channel });
        }
        bail!(
            "PNEUMATIC_CHROME points to {}, which does not exist",
            p.display()
        );
    }
    let channel = match channel {
        Some(c) => Some(c),
        None => real_env("PNEUMATIC_CHANNEL")
            .map(|s| Channel::parse(&s))
            .transpose()?,
    };
    if let Some(c) = channel {
        if !headless && !c.supports_headed() {
            bail!("{c} is headless only; pick chromium, chrome or msedge for a visible window");
        }
        return match find(c) {
            Some(path) => Ok(Resolved {
                path,
                channel: Some(c),
            }),
            None => bail!(
                "{c} is not installed in any usual location. Install it, or set PNEUMATIC_CHROME \
                 to the browser binary. Tried: {}",
                candidates(c, Os::current(), &real_env, &real_list)
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
    }
    for c in auto_order(headless) {
        if let Some(path) = find(c) {
            return Ok(Resolved {
                path,
                channel: Some(c),
            });
        }
    }
    bail!(
        "no Chrome, Edge or Chromium found. Install Chrome or Edge, run \
         `playwright install chromium`, or set PNEUMATIC_CHROME to the browser binary"
    )
}

/// Best guess at the channel of a binary given by path (used for messages and headless mode).
pub fn guess_channel(p: &Path) -> Option<Channel> {
    let s = p
        .display()
        .to_string()
        .to_ascii_lowercase()
        .replace('\\', "/");
    let file = s.rsplit('/').next().unwrap_or("");
    if file.contains("lightpanda") {
        return Some(Channel::Lightpanda);
    }
    if file.contains("headless") {
        return Some(Channel::HeadlessShell);
    }
    let edge =
        file.contains("msedge") || s.contains("microsoft edge") || file.contains("microsoft-edge");
    let tier = |base: [Channel; 4]| {
        if s.contains("canary") || s.contains(" sxs") {
            base[3]
        } else if s.contains("dev") || s.contains("unstable") {
            base[2]
        } else if s.contains("beta") {
            base[1]
        } else {
            base[0]
        }
    };
    if edge {
        return Some(tier([
            Channel::Msedge,
            Channel::MsedgeBeta,
            Channel::MsedgeDev,
            Channel::MsedgeCanary,
        ]));
    }
    if s.contains("ms-playwright") || file.starts_with("chromium") {
        return Some(Channel::Chromium);
    }
    if file.starts_with("chrome")
        || file.starts_with("google-chrome")
        || s.contains("google chrome")
    {
        return Some(tier([
            Channel::Chrome,
            Channel::ChromeBeta,
            Channel::ChromeDev,
            Channel::ChromeCanary,
        ]));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| m.get(k).cloned()
    }

    #[test]
    fn parse_names_and_aliases() {
        for c in Channel::ALL {
            assert_eq!(Channel::parse(c.name()).unwrap(), c);
        }
        assert_eq!(Channel::parse("Edge").unwrap(), Channel::Msedge);
        assert_eq!(Channel::parse("edge-dev").unwrap(), Channel::MsedgeDev);
        assert_eq!(
            Channel::parse("chrome-headless-shell").unwrap(),
            Channel::HeadlessShell
        );
        let e = Channel::parse("firefox").unwrap_err().to_string();
        assert!(e.contains("msedge") && e.contains("chrome"), "{e}");
    }

    #[test]
    fn windows_paths_cover_machine_and_user_installs() {
        let env = env_of(&[
            ("ProgramFiles", r"C:\PF"),
            ("ProgramFiles(x86)", r"C:\PF86"),
            ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
        ]);
        let edge: Vec<String> = Channel::Msedge
            .install_paths(Os::Windows, &env)
            .iter()
            .map(|p| p.display().to_string().replace('\\', "/"))
            .collect();
        assert!(edge.contains(&"C:/PF86/Microsoft/Edge/Application/msedge.exe".to_string()));
        assert!(edge.contains(&"C:/PF/Microsoft/Edge/Application/msedge.exe".to_string()));
        let canary = Channel::ChromeCanary.install_paths(Os::Windows, &env);
        assert_eq!(canary.len(), 1, "canary is per-user only");
        assert!(canary[0].display().to_string().contains("Chrome SxS"));
    }

    #[test]
    fn mac_and_linux_paths() {
        let env = env_of(&[("HOME", "/Users/u")]);
        let mac = Channel::MsedgeBeta.install_paths(Os::Mac, &env);
        assert_eq!(
            mac[0],
            PathBuf::from(
                "/Applications/Microsoft Edge Beta.app/Contents/MacOS/Microsoft Edge Beta"
            )
        );
        let lin = Channel::Msedge.install_paths(Os::Linux, &env);
        assert_eq!(lin[0], PathBuf::from("/opt/microsoft/msedge/msedge"));
        let lin = Channel::Chrome.install_paths(Os::Linux, &env);
        assert_eq!(lin[0], PathBuf::from("/opt/google/chrome/chrome"));
        assert!(
            Channel::HeadlessShell
                .install_paths(Os::Linux, &env)
                .is_empty()
        );
    }

    #[test]
    fn playwright_revisions_sort_numerically() {
        let roots = vec![PathBuf::from("/pw")];
        let list = |p: &Path| -> Vec<PathBuf> {
            if p == Path::new("/pw") {
                [
                    "chromium-999",
                    "chromium-1200",
                    "chromium_headless_shell-1200",
                    "junk",
                ]
                .iter()
                .map(|n| p.join(n))
                .collect()
            } else {
                vec![]
            }
        };
        let c = playwright_browsers(Channel::Chromium, &roots, &list);
        assert!(c[0].starts_with("/pw/chromium-1200"), "{:?}", c[0]);
        let s = playwright_browsers(Channel::HeadlessShell, &roots, &list);
        assert!(
            s.iter()
                .all(|p| p.starts_with("/pw/chromium_headless_shell-1200"))
        );
        assert!(playwright_browsers(Channel::Chrome, &roots, &list).is_empty());
    }

    #[test]
    fn playwright_roots_skip_path_zero() {
        let env = env_of(&[("PLAYWRIGHT_BROWSERS_PATH", "0"), ("HOME", "/h")]);
        let r = playwright_roots(&env);
        assert_eq!(r[0], PathBuf::from("/h/.cache/ms-playwright"));
    }

    #[test]
    fn auto_order_prefers_shell_only_when_headless() {
        assert_eq!(auto_order(true)[0], Channel::HeadlessShell);
        assert!(!auto_order(false).contains(&Channel::HeadlessShell));
        let o = auto_order(false);
        let chrome = o.iter().position(|c| *c == Channel::Chrome).unwrap();
        let edge = o.iter().position(|c| *c == Channel::Msedge).unwrap();
        assert!(chrome < edge);
        // the trial channel is only ever used when asked for
        assert!(!auto_order(true).contains(&Channel::Lightpanda));
    }

    #[test]
    fn lightpanda_is_found_by_env_and_path() {
        let env = |k: &str| -> Option<String> {
            match k {
                "PNEUMATIC_LIGHTPANDA" => Some("/opt/lp/lightpanda".into()),
                "PATH" => Some("/usr/local/bin:/usr/bin".into()),
                "HOME" => Some("/home/u".into()),
                _ => None,
            }
        };
        let p = Channel::Lightpanda.install_paths(Os::Linux, &env);
        assert_eq!(
            p,
            vec![
                PathBuf::from("/opt/lp/lightpanda"),
                PathBuf::from("/usr/local/bin/lightpanda"),
                PathBuf::from("/usr/bin/lightpanda"),
                PathBuf::from("/home/u/.local/bin/lightpanda"),
            ]
        );
        assert_eq!(Channel::parse("Lightpanda").unwrap(), Channel::Lightpanda);
        assert_eq!(
            guess_channel(Path::new("/x/lightpanda-x86_64-linux")),
            Some(Channel::Lightpanda)
        );
        assert!(!Channel::Lightpanda.supports_headed());
        assert!(!Channel::Lightpanda.is_chromium());
    }

    #[test]
    fn guesses_channel_from_path() {
        let g = |s: &str| guess_channel(Path::new(s));
        assert_eq!(
            g(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
            Some(Channel::Msedge)
        );
        assert_eq!(
            g(r"C:\Users\u\AppData\Local\Microsoft\Edge SxS\Application\msedge.exe"),
            Some(Channel::MsedgeCanary)
        );
        assert_eq!(
            g("/opt/google/chrome-beta/chrome"),
            Some(Channel::ChromeBeta)
        );
        assert_eq!(
            g(
                "/h/.cache/ms-playwright/chromium_headless_shell-1200/chrome-headless-shell-linux64/chrome-headless-shell"
            ),
            Some(Channel::HeadlessShell)
        );
        assert_eq!(
            g("/h/.cache/ms-playwright/chromium-1200/chrome-linux64/chrome"),
            Some(Channel::Chromium)
        );
        assert_eq!(g("/usr/bin/firefox"), None);
    }

    #[test]
    fn explicit_executable_wins() {
        let r = resolve(Some(Path::new("/x/msedge")), Some(Channel::Chrome), true).unwrap();
        assert_eq!(r.path, PathBuf::from("/x/msedge"));
        assert_eq!(r.channel, Some(Channel::Msedge));
    }

    #[test]
    fn headless_shell_refuses_headed() {
        // only meaningful when PNEUMATIC_CHROME is unset, which is true in CI
        if std::env::var_os("PNEUMATIC_CHROME").is_none() {
            let e = resolve(None, Some(Channel::HeadlessShell), false).unwrap_err();
            assert!(e.to_string().contains("headless only"));
        }
    }
}
