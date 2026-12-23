# Locked-down machines: hospitals and company desktops

Hospital and company Windows machines are managed. Group Policy or Intune sets browser policies,
the network has no internet, AppLocker decides which programs run, and the test account
signs in with Windows or Entra ID. This page covers what that means for Pneumatic:

- [Check the machine first: pneumatic-doctor](#check-the-machine-first-pneumatic-doctor)
- [Browser policies that stop automation](#browser-policies-that-stop-automation)
- [Windows sign-in (Kerberos and NTLM) and service accounts](#windows-sign-in-kerberos-and-ntlm-and-service-accounts)
- [Entra ID and ADFS: sign in once per role](#entra-id-and-adfs-sign-in-once-per-role)
- [Installing without internet access](#installing-without-internet-access)
- [Software bill of materials (SBOM) and licence checks](#software-bill-of-materials-sbom-and-licence-checks)
- [Code signing and application control](#code-signing-and-application-control)
- [What has been tested](#what-has-been-tested)

## Check the machine first: pneumatic-doctor

```
pneumatic-doctor --browser msedge --url https://ehr.test/
```

It prints:

- the browsers installed and their versions,
- the Chrome and Edge policies on this machine that affect automation, and what to set instead,
- whether the application's address is blocked by `URLBlocklist` / `URLAllowlist`,
- proxy settings (environment variables, Internet Options, a PAC script),
- whether the browser actually starts headless over DevTools and runs a page script,
- write access and free space in the output folder (`--out`, default `test-results`), and free
  space in the temp folder, where each browser gets a fresh profile,
- whether the Windows OCR engine is there (only `ocr=` selectors need it),
- the account the run uses (Windows sign-in signs in as that account).

The exit code is 1 when a check fails, so a pipeline can run it before the tests. Other
forms:

```
pneumatic-doctor --all-browsers         # start every browser found, not only the one tests use
pneumatic-doctor --no-launch            # do not start a browser
pneumatic-doctor --json                 # for a script
pneumatic-doctor policies               # policies only (no browser, no files written)
```

From Rust: `pneumatic::policy::check(Some(Channel::Msedge))` returns a `PolicyReport`
(`blocking(headless)`, `url_blocked(url)`, `render()`), and `pneumatic::doctor::run` the whole
report.

## Browser policies that stop automation

Pneumatic drives Chrome and Edge over the DevTools protocol (`--remote-debugging-pipe`), like
Playwright, Puppeteer and Selenium 4 do. A few policies switch that off. When a launch fails or
the browser never answers, `Driver::launch` reads the policies and says which one, its value,
where it is set and what to change. For example:

```
msedge.exe did not start for automation, and enterprise policy on this machine explains it:
  - RemoteDebuggingAllowed = 0 (HKLM\SOFTWARE\Policies\Microsoft\Edge, mandatory): Microsoft Edge
    ignores --remote-debugging-pipe/--remote-debugging-port, so Pneumatic (and Playwright,
    Puppeteer, Selenium 4) cannot connect. ...
    Fix: set RemoteDebuggingAllowed to Enabled (1) or Not configured for the test machines or the
    test account (Administrative Templates > Microsoft Edge > Allow remote debugging), run
    `gpupdate /force` and check edge://policy.
Run `pneumatic-doctor` for the full report.
The browser said: ...
```

If the browser says an administrator disallowed it but no matching policy is in the registry,
the policy comes from cloud management (Chrome Browser Cloud Management, the Edge management
service); open `chrome://policy` or `edge://policy` on that machine.

### The policies

| Policy (Chrome / Edge) | Value that matters | What it does to a test run | What to set for the test machines |
|---|---|---|---|
| `RemoteDebuggingAllowed` (both) | `0` / disabled | **Blocks.** The browser ignores `--remote-debugging-pipe` and `--remote-debugging-port`; no automation tool can connect. | `1` (Enabled) or Not configured |
| `DeveloperToolsAvailability` (both) | `2` (DeveloperToolsDisallowed) | **Blocks.** Both vendors apply this to DevTools protocol connections too: the browser starts, but pages cannot be inspected or driven. | `1` (allowed), or `0` (blocked only for force-installed extensions); or allow the app's URLs with `DeveloperToolsAvailabilityAllowlist` |
| `DeveloperToolsAvailabilityBlocklist` / `...Allowlist` (both) | any entries | May break: pages on the blocklist, or off the allowlist when only the allowlist is set, cannot be driven. | Keep the app under test off the blocklist / on the allowlist |
| `HeadlessMode` (Chrome) / `HeadlessModeEnabled` (Edge) | Chrome `2`, Edge `0` | **Blocks headless runs.** Headed runs (`--headed`, a visible window on a signed-in desktop) still work. | Chrome `1`, Edge `1` (Enabled) |
| `UserDataDir` (both) | set | May break: every launch shares that folder instead of a fresh profile, so parallel browsers hand over to each other and exit (code 21) and state leaks between tests. | Not configured for the test account, or `--workers 1` |
| `IncognitoModeAvailability` (Chrome) / `InPrivateModeAvailability` (Edge) | `1` (disabled) | May break: Pneumatic's isolated contexts are off-the-record profiles like private windows; creating them may fail. | `0` (available) |
| `BrowserSignin` (both) | `2` (force sign-in) | May break: a fresh profile may stop at the browser's own sign-in screen. | `0` or `1` for the test account |
| `URLBlocklist` / `URLAllowlist` (both) | `*` blocked, app not allowed | **Blocks** pages of the app (`pneumatic-doctor --url` checks the address). | Add the app's origin to `URLAllowlist` |
| `DownloadRestrictions` (both) | `3` (block all) | May break download and PDF-capture checks. `1`, `2`, `4` only block dangerous files. | `0`, `1`, `2` or `4` |
| `ProxyMode`, `ProxyServer`, `ProxyPacUrl`, `ProxySettings` (both) | set | May break proxy mode: a proxy policy wins over `--proxy-server`, so `PNEUMATIC_PROXY` (OWASP ZAP, Burp) has no effect. Ordinary tests are fine. | Run proxy-mode scans on a machine without proxy policies |
| `InternetExplorerIntegrationLevel` (Edge) | `1` (IE mode) | May break: sites on the Enterprise Mode site list open in IE mode tabs, which DevTools cannot drive. | Keep the test host off the site list, or test the Chromium version of the site |
| `BrowserSwitcherEnabled` (Chrome) | `true` | May break: URLs on its list open in another browser and the tab closes. | Keep the app off the list |
| `DisableScreenshots` (both) | `true` | May break screenshots, traces, visual comparison and OCR (not tested under this policy). | `false` |
| `AuthServerAllowlist` (both) | set | Info: Windows sign-in is answered only for these hosts, and this wins over `LaunchOptions::auth_server_allowlist`. | Add the app's host if it should sign in silently |
| `AuthNegotiateDelegateAllowlist` (both) | set | Info: Kerberos delegation to these hosts. There is no command-line flag for it, so this policy is the only way. | Set it when the app calls other services as the user |
| `AuthSchemes` (both) | without `negotiate`/`ntlm` | May break Windows sign-in. | Include `negotiate,ntlm` |
| `AutoplayAllowed` (both) | `false` | Info: media does not start by itself. | Nothing, unless you test autoplay |

Policies not in the table (extension blocklists, sync, password manager...) do not affect
Pneumatic and are not reported.

Sources (read Dec 17, 2026): the Chrome policy list at
<https://chromeenterprise.google/policies/> and the policy definitions in Chromium
(`components/policy/resources/templates/policy_definitions/`, for example
`Miscellaneous/RemoteDebuggingAllowed.yaml`, `DeveloperToolsAvailability.yaml`,
`HeadlessMode.yaml`); Microsoft's Edge policy pages
<https://learn.microsoft.com/deployedge/microsoft-edge-browser-policies/remotedebuggingallowed>,
`.../developertoolsavailability`, `.../headlessmodeenabled`, `.../authserverallowlist`.

### Where policies are read

- **Windows:** `HKEY_LOCAL_MACHINE` and `HKEY_CURRENT_USER`, under
  `SOFTWARE\Policies\Google\Chrome`, `SOFTWARE\Policies\Microsoft\Edge` and
  `SOFTWARE\Policies\Chromium`, and their `Recommended` subkeys. A list policy is a subkey with
  values `1`, `2`, ... A machine (HKLM) policy wins over a user (HKCU) policy of the same name,
  and a mandatory one over a recommended one; the report shows the value that loses too. A
  per-user policy is changed in the User Configuration part of the GPO.
- **Linux:** the JSON files in `/etc/opt/chrome/policies/managed` and `.../recommended`,
  `/etc/opt/edge/policies/...` and `/etc/chromium/policies/...`.
- **macOS:** not read. Open `chrome://policy`.
- Playwright's Chromium and headless shell: both the Chromium and the Chrome keys are
  checked, because which one a build reads depends on its branding.

`chrome://policy` and `edge://policy` show every policy the browser applies and where it came
from (including cloud policies Pneumatic cannot see). They are the final word.

Pneumatic never writes policies. To try a change, the administrator sets it in a GPO or
Intune profile scoped to the test machines or the test account, then `gpupdate /force`.

Since Chrome 136, `--remote-debugging-port` and `--remote-debugging-pipe` are ignored for the
browser's default profile folder. Pneumatic always starts the browser with a fresh profile
folder in the temp folder, so this does not apply unless a `UserDataDir` policy forces the
default folder.

## Windows sign-in (Kerberos and NTLM) and service accounts

An intranet application that uses Windows sign-in ("integrated authentication") signs in
whoever runs the browser. Pneumatic never types a password for it: **run the tests as the test
account**, and the browser signs that account in.

Which hosts the browser answers:

- On Windows, with nothing set, Chrome and Edge answer sites in the Local intranet zone
  (Internet Options), the same rule Internet Explorer used.
- `LaunchOptions::auth_server_allowlist` adds Chrome's `--auth-server-allowlist` flag:

  ```rust
  let opts = LaunchOptions {
      auth_server_allowlist: vec!["*.corp.example".into(), "ehr.test".into()],
      ..Default::default()
  };
  ```

  `pneumatic-doctor signin --auth-server-allowlist "*.corp.example"` takes it too. In Firefox
  the same option sets `network.negotiate-auth.trusted-uris` and
  `network.automatic-ntlm-auth.trusted-uris`.
- An `AuthServerAllowlist` policy wins over the flag. `pneumatic-doctor` shows it.
- Kerberos delegation (the application calling SQL Server or another service as the signed-in
  user) is turned on only by the `AuthNegotiateDelegateAllowlist` policy. Chromium has no
  command-line flag for it (checked in `chrome/common/chrome_switches.h` and
  `chrome/browser/prefs/chrome_command_line_pref_store.cc`, Dec 17, 2026), so Pneumatic has no
  option for it either.
- Kerberos needs a service principal name for the site (`HTTP/ehr.corp.example`) registered on
  the application's account. Without it the browser falls back to NTLM, or to a password prompt
  that a test cannot answer.

Ways to run as the test account:

- **Interactive:** `runas /user:CORP\svc-ehr-test "pneumatic-doctor"` (or a shortcut with "Run
  as different user"). Headed runs work, because there is a desktop.
- **Scheduled task:** a task that runs as the test account, "Run whether user is logged on or
  not". There is no desktop then (session 0), so run headless. The account needs "Log on as a
  batch job" (`pneumatic-monitor install` sets this up for its own task; see
  [monitor.md](monitor.md)). A group managed service account (gMSA) works and has no password
  to look after.
- **Azure DevOps or GitHub self-hosted agent:** install the agent as a Windows service running
  as the test account (`config.cmd --runAsService --windowsLogonAccount CORP\svc-ehr-test`), or
  as a gMSA. Every pipeline on that agent then runs as that account, so give the agent its own
  machine or pool.
- **Never** put the test account's password in a test, a pipeline variable read by a test, or a
  config file Pneumatic reads. The password lives in the service or task definition (or nowhere,
  with a gMSA) and Windows handles it.

## Entra ID and ADFS: sign in once per role

Applications behind Entra ID (Azure AD), ADFS or another sign-on page: a person signs in once
per role, in a visible window, multi-factor authentication included, and Pneumatic saves the
cookies and storage. Tests start from that state instead of the sign-in page.

```
pneumatic-doctor signin --role nurse --url https://ehr.test/ --until-url https://ehr.test/home
pneumatic-doctor signin --role pharmacist --url https://ehr.test/ --until "role=heading[name=\"Dispensing\"]"
pneumatic-doctor signin --role admin --url https://ehr.test/        # press Enter when signed in
```

Each writes `auth/<role>.json` (`--dir` to change it). Pneumatic only watches for the signed-in
page (`--until-url` is a prefix of the application's own address; a sign-in page's address
often contains the application's address in its query, so the prefix is what counts). It never
types the user name or password.

In tests:

```rust
use pneumatic::signin;
let (_ctx, tab) = signin::open_as(&driver, "auth".as_ref(), "nurse").await?;
tab.goto("https://ehr.test/home").await?;

// before a run: sign in again when the state is old or its cookies have expired
match signin::freshness("auth/nurse.json".as_ref(), Duration::from_secs(8 * 3600), SystemTime::now()) {
    signin::Freshness::Fresh { .. } => {}
    other => panic!("sign in again as nurse: {other:?}"),
}
```

`signin::sign_in_and_save` is the library form of the command. The files use Playwright's
`storageState` layout ([saved login state](../README.md#saved-login-state)), so states saved by
Playwright work too.

What this does not get past:

- **Conditional Access that binds tokens to a device:** token protection, "require compliant or
  hybrid-joined device", sign-in through the Primary Refresh Token. A state copied to another
  machine, or loaded into another browser profile, may be refused. Sign in on the machine that
  runs the tests, as the account that runs them.
- **Session lifetime:** sign-in frequency policies, idle timeouts and token lifetimes end the
  session whatever the file says. Use `freshness`, and expect to sign in again on a schedule.
- **Treat the files as passwords.** Anyone with the file is signed in as that role until the
  session ends. `auth/` is in `.gitignore`; keep the files on the test machine, readable by the
  test account only, and use test accounts in a test tenant, never a clinician's account.

## Installing without internet access

`packaging/windows/offline-bundle.ps1` builds one zip on a machine that has internet access:

```
.\packaging\windows\offline-bundle.ps1                 # target\offline\pneumatic-<version>-windows-x64-offline.zip
.\packaging\windows\offline-bundle.ps1 -Source         # also a source zip that builds offline
.\packaging\windows\offline-bundle.ps1 -Sign           # sign the executables first (sign.ps1)
```

The zip holds `bin\` (pneumatic-mcp, pneumatic-codegen, pneumatic-monitor, pneumatic-webdriver,
pneumatic-watch, pneumatic-drill and pneumatic-doctor, built with the static C runtime so no
Visual C++ Redistributable is needed), `docs\`, `licenses\`, `sbom\` (CycloneDX, one per
binary), `examples\checks.example.yaml`, `install.ps1`, `uninstall.ps1`, `VERSION.txt` and
`SHA256SUMS.txt`; a `.sha256` file sits next to the zip. Copy both to the target machine, check
the hash, unzip, then:

```
powershell -ExecutionPolicy Bypass -File .\install.ps1              # %LOCALAPPDATA%\Programs\Pneumatic, user PATH, no admin
powershell -ExecutionPolicy Bypass -File .\install.ps1 -AllUsers    # %ProgramFiles%\Pneumatic, machine PATH (elevated)
```

`install.ps1` checks every file against `SHA256SUMS.txt` first and refuses a bundle that does
not match. If a Group Policy blocks PowerShell scripts outright, the install is only a copy:
unzip to the folder you want, add its `bin` folder to `PATH`, and run `pneumatic-doctor`.

Nothing downloads at run time: axe-core is compiled into the binaries, and Pneumatic uses the
Chrome or Edge already on the machine (Windows ships with Edge). To use Playwright's Chromium or
headless shell instead, copy a `ms-playwright` folder from another machine and set
`PLAYWRIGHT_BROWSERS_PATH`, or point `PNEUMATIC_CHROME` at the binary.

**Building offline.** `-Source` also writes `pneumatic-<version>-source-offline.zip`: the source
of `HEAD`, every crate it depends on (`cargo vendor` into `vendor-crates\`) and a
`.cargo\config.toml` that points cargo at them. On a machine with Rust installed:

```
cargo build --release --offline --locked --features monitor,mssql
```

Linux: `packaging/linux/offline-bundle.sh [--source]` makes the same bundle as a `.tar.gz` with
an `install.sh` (to `~/.local/share/pneumatic`, binaries linked into `~/.local/bin`).

## Software bill of materials (SBOM) and licence checks

- **SBOM:** CycloneDX 1.5 JSON from
  [cargo-cyclonedx](https://github.com/CycloneDX/cyclonedx-rust-cargo) (0.5.10): every crate in a
  binary with its version, licence, package URL and the SHA-256 of its source. The offline
  bundle carries one per binary in `sbom\`; the pneumatic-monitor release attaches
  `pneumatic-monitor-<version>.cdx.json` and puts it in the zip. To make one yourself:

  ```
  cargo install cargo-cyclonedx --locked
  cargo cyclonedx --format json --describe binaries --features monitor,mssql --target x86_64-pc-windows-msvc --spec-version 1.5
  ```

  The SBOM covers the Rust crates. axe-core (MPL-2.0) is bundled as a file
  (`vendor/axe.min.js`, version in `vendor/README.md`) and its licence is in `licenses\`. The
  browser is not part of Pneumatic.
- **Licence texts:** [`THIRD-PARTY-NOTICES.txt`](../THIRD-PARTY-NOTICES.txt) holds the copyright
  notices and licences of every crate in the binaries, axe-core and the Rust standard library.
  The MSI, the zip and the offline bundles carry it. After a change to `Cargo.lock`, write it
  again with `python packaging/third_party_notices.py`; CI fails when it is out of date.
- **Licences and advisories:** CI runs `cargo audit` (RustSec advisories) and `cargo deny check`
  with [`deny.toml`](../deny.toml): the licences allowed (MIT, Apache-2.0, BSD, ISC, Zlib,
  Unicode-3.0, CDLA-Permissive-2.0 and a few others, each one in use by a dependency today),
  advisories, yanked crates, and crates only from crates.io.

## Code signing and application control

AppLocker and Windows Defender Application Control (WDAC) often allow only programs in
`Program Files` or signed by trusted publishers. A per-user install in `%LOCALAPPDATA%` may then
be blocked: install with `-AllUsers`, or have the executables signed and allowed by publisher.

[`packaging/windows/sign.ps1`](../packaging/windows/sign.ps1) signs with a PFX certificate
(SHA-256, RFC 3161 timestamp) and checks the result; the pneumatic-monitor release also signs
with Azure Artifact Signing. See [packaging/windows/README.md](../packaging/windows/README.md#signing).
`offline-bundle.ps1 -Sign` signs the seven executables before they are hashed and zipped.

## What has been tested

As of Dec 17, 2026, on Windows 11 (no browser policies set on the machine):

- Policy rules, precedence (HKLM over HKCU, mandatory over recommended), Linux JSON files,
  registry value decoding, URL filters and the launch-failure message have unit tests with
  made-up policy values (`src/policy.rs`). No real policy was written to the registry: setting
  one, even under HKCU, changes the user's own browser.
- The launch-failure path was run end to end with a stand-in browser that prints Chromium's
  "DevTools remote debugging is disallowed by the system admin." and exits: the error named the
  cause and pointed at cloud management (no local policy).
- `pneumatic-doctor` ran on this machine: it found Chrome 159, Edge 159 and Playwright's
  Chromium 148 and headless shell, read the (empty) policy keys, started the headless shell and
  ran a page script.
- `offline-bundle.ps1 -SkipBuild` and `offline-bundle.sh --skip-build` built the bundle (with
  real SBOMs) and `install.ps1 -NoPath` installed it into a scratch folder, refused a bundle
  with a changed file, and `uninstall.ps1` removed it. The bundled executables were stand-ins
  except pneumatic-doctor: a full release build was not made for this test.
- `cargo deny check` passes with `deny.toml`; `cargo cyclonedx` writes the SBOMs.

Not tested yet: a machine where these policies are really set (by GPO or Intune); Kerberos or
NTLM sign-in against a real intranet site; `pneumatic-doctor signin` against Entra ID or ADFS;
`install.ps1` changing `PATH` and `-AllUsers`; `-Source` (cargo vendor) and building from it
offline; the Linux bundle on Linux; the new CI jobs and workflow (`deny`, the doctor step,
`offline-bundle.yml`, the SBOM step in the release) have not run on GitHub yet.
