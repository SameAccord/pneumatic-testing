//! pneumatic: drive headless Chromium from Rust over the Chrome DevTools Protocol, with
//! Playwright-style auto-waiting actions, passive security checks, axe-core accessibility scans,
//! optional SQL Server lookups (feature `mssql`) and an MCP server for Claude Code (`pneumatic-mcp`).
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use pneumatic::{Driver, LaunchOptions};
//! let driver = Driver::launch(LaunchOptions::default()).await?;
//! let tab = driver.new_tab().await?;
//! tab.goto("https://example.com").await?;
//! tab.click("text=More information").await?;
//! driver.close().await?;
//! # Ok(()) }
//! ```

pub mod a11y;
pub mod access;
pub mod any_page;
pub mod aria;
pub mod auditlog;
pub mod baseline;
pub mod blazor;
pub mod changecheck;
pub mod channel;
pub mod clock;
pub mod codegen;
pub mod command;
pub mod csrf;
pub mod dbcheck;
pub mod demo;
pub mod desktop;
pub mod diagnose;
pub mod doctor;
pub mod domxss;
pub mod download;
pub mod driver;
pub mod emulation;
pub mod error;
pub mod events;
#[cfg(feature = "evidence")]
pub mod evidence;
pub mod expect;
pub mod features;
pub mod files;
pub mod firefox;
pub mod fixture;
pub mod format;
pub mod frames;
pub mod frozen;
pub mod fuzzing;
pub mod grid;
pub mod guard;
pub mod har;
pub mod har_replay;
pub mod idor;
pub mod inputfuzz;
pub mod inventory;
pub mod known_issues;
pub mod layout;
pub mod leaks;
pub mod liveness;
pub mod load;
pub mod locator;
pub mod lockout;
#[cfg(feature = "mail")]
pub mod mail;
pub mod memory;
pub mod memprofile;
#[cfg(feature = "monitor")]
pub mod monitor;
pub mod mouse;
pub mod netevents;
pub mod observe;
pub mod ocr;
pub mod ocrbench;
#[cfg(feature = "office")]
pub mod office;
pub mod overshare;
pub mod patient;
#[cfg(feature = "pdf")]
pub mod pdf;
#[cfg(feature = "pdf")]
mod pdfform;
#[cfg(feature = "pdf")]
pub mod pdfimages;
pub mod permgrid;
pub mod persistence;
pub mod policy;
pub mod qa;
pub mod readonly;
pub mod recorded;
pub mod redirect;
pub mod report;
pub mod resilience;
pub mod route;
pub mod sarif;
pub mod scans;
pub mod security;
pub mod selfheal;
pub mod sensitive;
pub mod session;
pub mod signalr;
pub mod signin;
pub mod sorting;
pub mod sql;
pub mod sqlsteps;
pub mod storage_state;
pub mod tab;
pub mod thirdparty;
#[cfg(feature = "tickets")]
pub mod tickets;
pub mod trace;
pub mod triage;
pub mod video;
pub mod viewport;
pub mod visual;
pub mod watch;
pub mod watchdog;
pub mod webdriver;
pub mod webkit;
pub mod websocket;
/// Zabbix trapper sender: pneumatic-monitor's reports and the test runner's heartbeat. Kept
/// with the monitor's code, built without the `monitor` feature (it needs only tokio).
#[path = "monitor/zabbix.rs"]
pub mod zabbix;

pub use a11y::{A11yOptions, A11yReport, Impact};
pub use access::{AccessCheck, AccessReport, AccessRule, AccessSpec, Identity};
pub use any_page::AnyPage;
pub use aria::{AriaSnapshotOptions, AriaTree};
pub use blazor::{BlazorState, BlazorWait};
pub use channel::Channel;
/// The DevTools client underneath, for raw CDP calls on [`Tab::page`] and [`Driver::browser`]
/// with the same version pneumatic uses.
pub use chromiumoxide;
pub use clock::{ClockOptions, ClockState, ClockTime};
pub use desktop::{AppOptions, DesktopApp};
pub use diagnose::{CauseKind, Diagnosis, TimeoutError, diagnosis_of};
pub use driver::{BlockOptions, BrowserContext, Driver, LaunchOptions, PageInfo, find_chrome};
pub use emulation::{ColorScheme, Device, Emulation, Geolocation, NetworkConditions};
pub use error::{Error, ErrorExt, ErrorKind};
pub use events::{DialogAnswer, DialogSeen, WindowOpened};
#[cfg(feature = "pdf")]
pub use expect::expect_pdf;
pub use expect::{TextMatch, expect, expect_column, expect_page};
pub use har_replay::{HarOptions, HarReplay};
pub use liveness::Gone;
pub use locator::{by_label, by_placeholder, by_role, by_test_id, by_text};
pub use memory::{MemoryLimits, SystemMemory, plan_workers, system_memory};
pub use mouse::{ClickOptions, DragOptions, MouseButton, Position};
pub use netevents::{Listener, NetworkEvent, NetworkEvents};
pub use ocr::{OcrFound, OcrMatch, OcrOptions, OcrResult, by_ocr, by_ocr_exact};
pub use route::{Route, RouteAction};
pub use scans::{ScanFinding, ScanKind, ScanOptions};
pub use security::{SecurityReport, Severity};
pub use selfheal::{Drift, DriftKind, SelfHealing};
pub use tab::{Activity, FilePayload, FrameInfo, InputFile, State, Tab, frame_selector};
pub use video::{VideoMode, VideoOptions};
pub use viewport::{Screen, ViewportSetting};
pub use visual::ScreenshotOptions;
pub use websocket::{WebSocketRoute, WebSocketServer, WsMessage};

impl Tab {
    /// Passive security checks on everything this tab has seen; see [`security`].
    pub async fn security_scan(&self) -> anyhow::Result<SecurityReport> {
        security::scan(self).await
    }

    /// axe-core accessibility scan of the current page; see [`a11y`].
    pub async fn accessibility_scan(&self, opts: &A11yOptions) -> anyhow::Result<A11yReport> {
        a11y::scan(self, opts).await
    }
}
