# Allow-listing pneumatic-monitor: code signing, WDAC and AppLocker

Hospital servers often run only software on an allow list: Windows Defender Application
Control (WDAC, also called App Control for Business) or AppLocker. This page is for the
hospital's IT security team and for whoever cuts pneumatic-monitor releases. It covers what
runs, how it is signed, and rules that allow it without allowing more than it needs.

## What runs on the server

| File | Where | Started by | Signed by |
|---|---|---|---|
| `pneumatic-monitor.exe` | `C:\Program Files\pneumatic-monitor\` (MSI) | the scheduled task, every few minutes | the release's code-signing certificate (see below) |
| the MSI | your deployment share | an administrator, once per version | the same certificate |
| the browser, for `browser` checks only | Chrome or Edge as installed, or a headless shell you deploy | `pneumatic-monitor.exe`, for the length of one check | Google or Microsoft for installed Chrome and Edge; the headless shell is not signed (below) |

Nothing else is written or run: no services, no drivers, no DLLs dropped next to other
programs, no scripts. Browser checks create a throwaway profile folder in the monitoring
account's temp folder and delete it after the check. Checks that need no browser (`http`,
`tls`, `security`, `sql`...) start nothing at all.

## Code signing (for whoever cuts releases)

The release workflow (`.github/workflows/release-monitor.yml`) already signs
`pneumatic-monitor.exe` and the MSI with SHA-256 and an RFC 3161 timestamp, so signatures stay
valid after the certificate expires. **What is missing is the certificate itself**: until one
is configured, release builds are unsigned and say so. A hospital that allow-lists by publisher
cannot use an unsigned build, so get one before the first site:

1. **Azure Artifact Signing** (formerly Trusted Signing) is the recommended route: the private
   key stays in Azure's hardware, and the certificate is publicly trusted. It needs an Azure
   subscription and an identity validation of the organisation (or, where offered, the
   individual developer) that publishes the releases. Set up the account, a certificate
   profile and an app registration, then add the secrets and variables listed in
   [packaging/windows/README.md](../packaging/windows/README.md#signing).
2. **A certificate from the hospital's own certificate authority**, for builds a hospital makes
   for itself: export it as PFX and use `SIGN_PFX_BASE64` / `SIGN_PFX_PASSWORD`. It is trusted
   only where that CA is trusted, which may be exactly what the hospital wants.

Sign every release with the **same publisher name**: WDAC and AppLocker publisher rules match
on it, so a new version is allowed without a new rule. Check a download before it goes
anywhere:

```powershell
Get-AuthenticodeSignature .\pneumatic-monitor-0.2.0-x64.msi | Format-List Status, SignerCertificate, TimeStamperCertificate
```

`Status` must be `Valid` and the signer the publisher you expect.

## WDAC (App Control for Business)

Allow the publisher with a version floor, scoped to the one file name, rather than the whole
certificate. This works because the exe carries a version resource (original file name, product
and version, written by `build.rs`). With the ConfigCI module, from a machine where the signed file is installed:

```powershell
$rules = New-CIPolicyRule -Level FilePublisher -DriverFilePath 'C:\Program Files\pneumatic-monitor\pneumatic-monitor.exe' -Fallback Hash
New-CIPolicy -FilePath .\pneumatic-monitor-allow.xml -Rules $rules -UserPEs
```

Then add it to the hospital's policy. How depends on the Windows Server version:

- **Windows Server 2016 and 2019** hold one policy at a time, so merge the rules into it:

  ```powershell
  Merge-CIPolicy -PolicyPaths .\hospital-policy.xml, .\pneumatic-monitor-allow.xml -OutputFilePath .\merged.xml
  ```

- **Windows Server 2022 and later** can take a supplemental policy, if the base policy allows
  them (option 17, "Enabled:Allow Supplemental Policies"):

  ```powershell
  Set-CIPolicyIdInfo -FilePath .\pneumatic-monitor-allow.xml -SupplementsBasePolicyID '<base policy GUID>'
  ```

These commands follow Microsoft's documentation; they have not been run against a real
hospital policy. Try them on a test server first.

`FilePublisher` allows that file name from that publisher at that version **or newer**, so
upgrades need no new rule. A rollback to an older version needs the floor lowered to it. The
`Hash` fallback covers an unsigned build, but a hash rule must be replaced at every release:
another reason to sign.

**Try it in audit mode first.** Deploy the policy with audit mode on, run the scheduled task
(`schtasks /Run /TN pneumatic-monitor`) including at least one `browser` check, then look for
blocks that would have happened:

```powershell
Get-WinEvent -LogName 'Microsoft-Windows-CodeIntegrity/Operational' -MaxEvents 50 |
  Where-Object Id -in 3076, 3077 | Format-List TimeCreated, Id, Message
```

Event 3076 (audit) or 3077 (enforced) names any file that would be or was blocked.

## AppLocker

An executable rule for the publisher, scoped to the product and file, version floor included:

```powershell
Get-AppLockerFileInformation -Path 'C:\Program Files\pneumatic-monitor\pneumatic-monitor.exe' |
  New-AppLockerPolicy -RuleType Publisher -User 'pneumatic-monitor' -Optimize -Xml > pneumatic-monitor-applocker.xml
```

Scope the rule to the monitoring account (the `-User` above: the local `pneumatic-monitor`
account `install` creates, or your gMSA) so nobody else gains anything from it. Add a Windows
Installer rule for the MSI's publisher so administrators can install and roll back. Start in
audit-only mode and read `Microsoft-Windows-AppLocker/EXE and DLL` for events 8003 (would be
blocked) and 8004 (blocked).

## The browser

A `browser` check starts a browser, so the browser must be allowed for the monitoring account:

- **Chrome or Edge as installed**: signed by Google LLC or Microsoft Corporation. Most allow
  lists already allow them; if yours allows them only for interactive users, add the
  monitoring account.
- **A headless shell you deploy yourself** (recommended on servers: lightest, and not
  updated behind your back; see [docs/monitor.md](monitor.md#pinned-browser-versions)). It is
  **not signed** (checked on the build Playwright installs, December 2026), so a publisher rule
  cannot match it: allow its files by hash, and replace the rules whenever you deploy a new
  version. If hash rules are more upkeep than the hospital wants, use its installed Edge.

The browser loads only the hospital's application: pneumatic-monitor blocks images, fonts and
media by default and installs no extensions.

## Antivirus and EDR

Endpoint protection sometimes flags a program that starts a headless browser and talks to it
over a local DevTools port. If that happens, exclude by **signed publisher and path**, not
by folder alone, and do not exclude the temp folder. Both stay inside the monitoring account:
the DevTools port listens on 127.0.0.1 only, and the browser profile lives in that account's
temp folder.

## Checklist for the hospital's security team

- [ ] The MSI and `pneumatic-monitor.exe` show `Status: Valid` with the expected publisher.
- [ ] A WDAC or AppLocker publisher rule for `pneumatic-monitor.exe`, version floor, scoped to
      the monitoring account where the tool allows.
- [ ] The browser the checks use is allowed for the monitoring account.
- [ ] Audit mode showed no blocks over a day of scheduled runs (3076/3077 or 8003/8004).
- [ ] The rule is documented with the release it was made for, and the plan for the next
      release (publisher rules carry over; hash rules do not).
