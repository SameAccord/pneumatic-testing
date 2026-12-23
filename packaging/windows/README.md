# Windows packaging for pneumatic-monitor

This folder builds an MSI and a zip of `pneumatic-monitor.exe`, so a site can install
pneumatic-monitor without Rust. Both are signed when a certificate is set up
([Signing](#signing)). The release workflow is
[`.github/workflows/release-monitor.yml`](../../.github/workflows/release-monitor.yml). The
winget manifests are in [`../winget`](../winget).

| File | What it is |
|---|---|
| `pneumatic-monitor.wxs` | The MSI source (WiX Toolset v5) |
| `build-msi.ps1` | Builds the MSI from a built `pneumatic-monitor.exe` |
| `sign.ps1` | Signs a file with a PFX certificate, or checks a signature |
| `offline-bundle.ps1` | Builds the offline zip of all binaries (and optionally a vendored source zip) |
| `offline-install.ps1`, `offline-uninstall.ps1` | `install.ps1` and `uninstall.ps1` inside that zip |
| `../winget/*.yaml` | winget manifest templates |
| `../winget/new-manifest.ps1` | Fills in the templates for one release |

## What the MSI does

- Installs `pneumatic-monitor.exe` and its licence files (`LICENSE-MIT`, `LICENSE-APACHE`,
  axe-core's licence and `THIRD-PARTY-NOTICES.txt`) to
  `C:\Program Files\pneumatic-monitor\`.
- Adds that folder to the system `PATH`.
- Creates `C:\ProgramData\pneumatic-monitor\` and puts `checks.example.yaml` there.
- Installs for the whole machine (x64 only), and needs an administrator.
- A newer MSI replaces an older one. An older MSI installs over a newer one too: that is the
  rollback. Both keep the scheduled task, its account and the checks file.

## What the MSI does not do

- It does not create the scheduled task or the account it runs as. Run `pneumatic-monitor install`
  afterwards (see below).
- It does not create `checks.yaml`. Copy `checks.example.yaml` to `checks.yaml` and edit the
  copy. The MSI never changes or deletes `checks.yaml`.
- It does not create `C:\ProgramData\pneumatic-monitor\inbox` or `\state`. `pneumatic-monitor install`
  creates them, readable only by the task's account and administrators.
- It does not hide `checks.yaml`. Only administrators may change files in
  `C:\ProgramData\pneumatic-monitor\`, but local users can read them until `pneumatic-monitor install`
  limits the folder to administrators and the task's account (an upgrade lets users read again).
  Keep secrets out of the file: use `${cred:NAME}` (Windows Credential Manager).
- Uninstall deletes the scheduled task named `pneumatic-monitor` (it runs
  `pneumatic-monitor uninstall --quiet`; if that fails, the uninstall still goes on). It does not
  delete a task with another name, or the local account. See "Uninstall" below.
- Uninstall removes only the files the MSI installed. `checks.yaml`, `inbox`, `state` and
  any other files stay, and so does the folder that holds them.

## Install at a site

Run as administrator:

```
msiexec /i pneumatic-monitor-0.1.0-x64.msi /qn /l*v pneumatic-monitor-install.log
```

Or with winget, once the package is in the winget repository:

```
winget install --id Pneumatic.PneumaticMonitor --exact --scope machine
```

Then, in a new elevated console (so it sees the new `PATH`), set up the checks, the task and
the secrets:

```
cd C:\ProgramData\pneumatic-monitor
copy checks.example.yaml checks.yaml
notepad checks.yaml
pneumatic-monitor validate C:\ProgramData\pneumatic-monitor\checks.yaml
pneumatic-monitor install --checks C:\ProgramData\pneumatic-monitor\checks.yaml --zabbix-server zabbix.example.test
pneumatic-monitor credential set NAME --for-task
```

`install` creates a local account named `pneumatic-monitor` for the task. To use a group managed
service account instead, add `--account DOMAIN\gmsa$`. Run `credential set` once for each
`${cred:NAME}` in the checks file. `pneumatic-monitor --help` lists every option.

Keep the default folder unless you have to change it. `INSTALLFOLDER="D:\Tools\pneumatic-monitor\"`
on the `msiexec` command installs elsewhere; the MSI then lets only administrators change that
folder, but check that they alone control the folders above it (`icacls D:\Tools`): the
scheduled task runs the program in it.

**Upgrade:** run the new MSI the same way. The scheduled task stays. If the task is running
pneumatic-monitor at that moment, Windows may need a restart to replace the file, and `msiexec`
returns 3010. Install between runs to avoid this.

**Rollback:** run the previous MSI the same way. The package allows downgrades, and like an
upgrade a downgrade keeps the scheduled task, its account, the checks file and the stored
credentials. Keep the previous MSI on your deployment share. Rings and checks-file versions:
[docs/monitor.md](../../docs/monitor.md#upgrades-and-rollback-across-many-sites).

**Uninstall:** as administrator:

```
msiexec /x pneumatic-monitor-0.1.0-x64.msi /qn
```

This deletes the task named `pneumatic-monitor`. If you gave the task another name, or want the
local account gone too, run this first:

```
pneumatic-monitor uninstall --task-name NAME --delete-account pneumatic-monitor
```

A task left behind fails every run, and Zabbix reports "no data".

**Without the MSI:** the zip holds the same files. Unzip it to
`C:\Program Files\pneumatic-monitor\`, copy `checks.example.yaml` to
`C:\ProgramData\pneumatic-monitor\checks.yaml`, and continue with `validate`. Without the MSI,
remove the task yourself with `pneumatic-monitor uninstall` before deleting the files.

## Check the signature

```powershell
Get-AuthenticodeSignature .\pneumatic-monitor-0.1.0-x64.msi | Format-List Status, SignerCertificate, TimeStamperCertificate
Get-AuthenticodeSignature 'C:\Program Files\pneumatic-monitor\pneumatic-monitor.exe' | Format-List Status, SignerCertificate
```

`Status` must be `Valid`. Also compare the download with `SHA256SUMS.txt` from the release:

```powershell
(Get-FileHash .\pneumatic-monitor-0.1.0-x64.msi -Algorithm SHA256).Hash
```

## Offline bundle (no internet on the target machine)

`offline-bundle.ps1` builds one zip with everything a machine without internet access needs:
the seven binaries (pneumatic-mcp, pneumatic-codegen, pneumatic-monitor, pneumatic-webdriver,
pneumatic-watch, pneumatic-drill, pneumatic-doctor), docs, licences, CycloneDX SBOMs,
`install.ps1`, `uninstall.ps1` and `SHA256SUMS.txt`.

```powershell
cargo install cargo-cyclonedx --locked       # once, for the SBOMs (or pass -NoSbom)
.\packaging\windows\offline-bundle.ps1       # writes target\offline\pneumatic-<version>-windows-x64-offline.zip
.\packaging\windows\offline-bundle.ps1 -Source -Sign
```

| Option | What it does |
|---|---|
| `-Source` | also `pneumatic-<version>-source-offline.zip`: the source plus every crate (`cargo vendor`), builds with `cargo build --release --offline --locked` |
| `-Sign` | signs the executables with `sign.ps1` before hashing (needs `SIGN_PFX_BASE64`) |
| `-SkipBuild` | uses the binaries already in `target\release` |
| `-NoSbom` | leaves the SBOM out when cargo-cyclonedx is not installed |
| `-OutDir`, `-Version` | where the zips go, and the version in their names |

On the target machine, check the zip against its `.sha256` file, unzip it, and run
`install.ps1` (per user, no admin: `%LOCALAPPDATA%\Programs\Pneumatic` and the user `PATH`) or
`install.ps1 -AllUsers` (elevated: `%ProgramFiles%\Pneumatic` and the machine `PATH`). It
refuses a bundle whose files do not match `SHA256SUMS.txt`. Then run `pneumatic-doctor`.
`uninstall.ps1` in the install folder takes it out again. The run-by-hand workflow
[`.github/workflows/offline-bundle.yml`](../../.github/workflows/offline-bundle.yml) builds the
same zips in CI. The Linux version is [`../linux/offline-bundle.sh`](../linux/offline-bundle.sh).
More, including browser policies and sign-in on managed machines:
[docs/locked-down-machines.md](../../docs/locked-down-machines.md).

## Build the MSI locally

You need the .NET SDK (6 or later) for the WiX tool, and the Windows SDK only for signing.

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'   # no Visual C++ runtime needed on the server
cargo build --release --locked --features monitor,mssql --bin pneumatic-monitor
.\packaging\windows\build-msi.ps1 -Exe target\release\pneumatic-monitor.exe -Version 0.1.0
```

The MSI is written to `target\msi\`. The script installs WiX 5.0.2 as a dotnet tool in your
temp folder the first time. It does not install anything system-wide.

To look inside an MSI without installing it:

```powershell
wix msi decompile target\msi\pneumatic-monitor-0.1.0-x64.msi -o pneumatic-monitor.decompiled.wxs
msiexec /a target\msi\pneumatic-monitor-0.1.0-x64.msi /qn TARGETDIR=C:\Temp\pneumatic-monitor-msi
```

WiX stays on 5.0.2 on purpose. WiX 6 and later ship under the Open Source Maintenance Fee
EULA. Read those terms before you move to a newer version.

Do not change the `UpgradeCode` in `pneumatic-monitor.wxs`
(`C3C6E4BA-B37B-4004-8E95-84BCA913E17A`). Upgrades depend on it.

## Signing

The release workflow signs `pneumatic-monitor.exe` first, then builds the MSI from the signed exe,
then signs the MSI. Both use SHA-256 and an RFC 3161 timestamp. It picks the first of these
that is configured (Settings > Secrets and variables > Actions):

**1. Azure Artifact Signing (formerly Trusted Signing).** Recommended: the key never leaves
Azure.

| Name | Kind | Value |
|---|---|---|
| `AZURE_TENANT_ID` | secret | the Entra ID tenant |
| `AZURE_CLIENT_ID` | secret | an app registration with the Certificate Profile Signer role on the signing account |
| `AZURE_CLIENT_SECRET` | secret | a client secret of that app registration |
| `ARTIFACT_SIGNING_ENDPOINT` | variable | the account's region endpoint, such as `https://eus.codesigning.azure.net/` |
| `ARTIFACT_SIGNING_ACCOUNT` | variable | the signing account name |
| `ARTIFACT_SIGNING_PROFILE` | variable | the certificate profile name |

**2. A PFX certificate.** For a certificate whose private key you may export, such as one from
your own certificate authority. The release workflow checks the signature, so the runner has to
trust that authority: import its root certificate in a step before signing.

| Name | Kind | Value |
|---|---|---|
| `SIGN_PFX_BASE64` | secret | the `.pfx` file, base64: `[Convert]::ToBase64String([IO.File]::ReadAllBytes('codesign.pfx'))` |
| `SIGN_PFX_PASSWORD` | secret | its password |
| `SIGN_TIMESTAMP_URL` | (optional, environment) | default `http://timestamp.digicert.com` |

Public certificate authorities no longer issue code-signing certificates as exportable PFX
files (the private key must stay in hardware), so option 1 is the usual one for public
releases.

**3. Neither.** The workflow still builds everything and marks the run with an "Unsigned
build" warning. The release notes say the files are not signed, and nothing goes to winget.

To sign by hand with a PFX:

```powershell
$env:SIGN_PFX_BASE64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes('codesign.pfx'))
$env:SIGN_PFX_PASSWORD = Read-Host 'PFX password'
.\packaging\windows\sign.ps1 target\release\pneumatic-monitor.exe
# build the MSI, then:
.\packaging\windows\sign.ps1 target\msi\pneumatic-monitor-0.1.0-x64.msi
```

`sign.ps1` writes the PFX to a temporary file and deletes it when it is done. After signing it
runs `signtool verify /pa`, which fails for a certificate that this computer does not trust.

## Cut a release

1. Set `version` in `Cargo.toml` to the new version and merge that to `main`. The workflow
   refuses a tag that does not match the version `pneumatic-monitor version` prints.
2. Tag and push:

   ```
   git tag monitor-v0.2.0
   git push origin monitor-v0.2.0
   ```

3. The workflow builds, signs, and creates the GitHub Release `monitor-v0.2.0` with the MSI,
   the zip and `SHA256SUMS.txt`. A version with a suffix (`monitor-v0.2.0-rc.1`) becomes a
   pre-release, and its MSI version is `0.2.0`.

To build without releasing, run the workflow by hand (Actions > Release pneumatic-monitor > Run
workflow). The files are attached to the run as an artifact.

## winget

The package id is `Pneumatic.PneumaticMonitor`. The templates in [`../winget`](../winget) have
placeholders for the version, URL, SHA-256 and ProductCode.

**First submission (by hand).** Every workflow run puts filled-in manifests in its artifact,
under `winget\`. Or make them yourself from the published MSI:

```powershell
.\packaging\winget\new-manifest.ps1 -Version 0.1.0 -Msi pneumatic-monitor-0.1.0-x64.msi
winget validate --manifest target\winget\0.1.0
wingetcreate submit --token <token> target\winget\0.1.0
```

**Later releases (automatic).** When the `WINGET_TOKEN` secret exists, the workflow runs
`wingetcreate update Pneumatic.PneumaticMonitor --submit` after the release, which opens a pull
request to `microsoft/winget-pkgs`. `WINGET_TOKEN` is a classic personal access token with the
`public_repo` scope. Without that secret, nothing is submitted. Unsigned builds and
pre-releases are never submitted.
