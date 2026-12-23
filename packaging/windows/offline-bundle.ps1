<#
.SYNOPSIS
    Builds a self-contained zip of Pneumatic for machines with no internet access, and
    optionally a source zip that builds offline.

.DESCRIPTION
    The binary bundle (pneumatic-<version>-windows-x64-offline.zip) holds:
      bin\        pneumatic-mcp, pneumatic-codegen, pneumatic-monitor, pneumatic-webdriver,
                  pneumatic-watch, pneumatic-drill and pneumatic-doctor (.exe, static CRT)
      docs\       README.md, SECURITY.md, docs\*.md, packaging\windows\README.md
      licenses\   LICENSE-MIT, LICENSE-APACHE, axe-core's MPL-2.0 licence, THIRD-PARTY-NOTICES.txt
      sbom\       CycloneDX SBOMs (JSON), one per binary
      examples\   checks.example.yaml for pneumatic-monitor
      install.ps1, uninstall.ps1, SHA256SUMS.txt
    and a .sha256 file next to the zip.

    Nothing in it downloads at run time: axe-core is compiled into the binaries, and
    Pneumatic uses the Chrome or Edge already installed (or a Playwright browser folder you
    copy over yourself). See docs\locked-down-machines.md.

    With -Source it also writes pneumatic-<version>-source-offline.zip: the source of HEAD
    (git archive) plus every crate it depends on (cargo vendor) and a .cargo\config.toml that
    points cargo at them, so `cargo build --release --offline --locked` works with no network.

    Runs on a machine with internet access (or a warm cargo cache). Needs Rust, and
    cargo-cyclonedx for the SBOM: cargo install cargo-cyclonedx --locked.

.PARAMETER Version
    Version for the file names (default: the version in Cargo.toml).

.PARAMETER OutDir
    Where the zips go (default target\offline).

.PARAMETER SkipBuild
    Use the binaries already in target\release (or $env:CARGO_TARGET_DIR\release).

.PARAMETER Source
    Also write the source bundle (cargo vendor). Several hundred MB.

.PARAMETER NoSbom
    Leave the SBOM out instead of failing when cargo-cyclonedx is missing.

.PARAMETER Sign
    Sign the executables with sign.ps1 first (needs SIGN_PFX_BASE64; see README.md).

.EXAMPLE
    .\packaging\windows\offline-bundle.ps1
    .\packaging\windows\offline-bundle.ps1 -Source -OutDir D:\transfer
#>
[CmdletBinding()]
param(
    [string] $Version,
    [string] $OutDir,
    [switch] $SkipBuild,
    [switch] $Source,
    [switch] $NoSbom,
    [switch] $Sign
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Push-Location $repo
try {
    if (-not $Version) {
        $m = Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
        if (-not $m) { throw 'No version in Cargo.toml; pass -Version' }
        $Version = $m.Matches[0].Groups[1].Value
    }
    if (-not $OutDir) { $OutDir = Join-Path $repo 'target\offline' }
    New-Item -ItemType Directory -Force $OutDir | Out-Null
    $OutDir = (Resolve-Path $OutDir).Path
    $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'target' }
    $release = Join-Path $targetDir 'release'

    $bins = @('pneumatic-mcp', 'pneumatic-codegen', 'pneumatic-monitor', 'pneumatic-webdriver',
        'pneumatic-watch', 'pneumatic-drill', 'pneumatic-doctor')
    # monitor: pneumatic-monitor; mssql: SQL checks in the monitor and the drills
    $features = 'monitor,mssql'

    # --- build --------------------------------------------------------------------------
    if (-not $SkipBuild) {
        $old = $env:RUSTFLAGS
        # static C runtime: no Visual C++ Redistributable needed on the target machine
        $env:RUSTFLAGS = '-C target-feature=+crt-static'
        try {
            $binArgs = foreach ($b in $bins) { '--bin'; $b }
            & cargo build --release --locked --features $features @binArgs
            if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
        } finally { $env:RUSTFLAGS = $old }
    }

    # --- stage --------------------------------------------------------------------------
    $name = "pneumatic-$Version-windows-x64-offline"
    $stage = Join-Path $OutDir $name
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    foreach ($d in 'bin', 'docs', 'licenses', 'sbom', 'examples') {
        New-Item -ItemType Directory -Force (Join-Path $stage $d) | Out-Null
    }
    foreach ($b in $bins) {
        $exe = Join-Path $release "$b.exe"
        if (-not (Test-Path $exe)) { throw "$exe is missing (build it, or drop -SkipBuild)" }
        Copy-Item $exe (Join-Path $stage 'bin')
    }
    if ($Sign) {
        & (Join-Path $PSScriptRoot 'sign.ps1') -Description 'Pneumatic' (Get-ChildItem (Join-Path $stage 'bin\*.exe')).FullName
    }
    Copy-Item README.md, SECURITY.md (Join-Path $stage 'docs')
    Copy-Item docs\*.md (Join-Path $stage 'docs')
    Copy-Item packaging\windows\README.md (Join-Path $stage 'docs\packaging-windows.md')
    Copy-Item LICENSE-MIT, LICENSE-APACHE, THIRD-PARTY-NOTICES.txt (Join-Path $stage 'licenses')
    Copy-Item vendor\axe-core-LICENSE (Join-Path $stage 'licenses\axe-core-LICENSE-MPL-2.0')
    Copy-Item examples\monitor\checks.yaml (Join-Path $stage 'examples\checks.example.yaml')
    Copy-Item (Join-Path $PSScriptRoot 'offline-install.ps1') (Join-Path $stage 'install.ps1')
    Copy-Item (Join-Path $PSScriptRoot 'offline-uninstall.ps1') (Join-Path $stage 'uninstall.ps1')

    # --- SBOM ---------------------------------------------------------------------------
    $haveCyclone = $null -ne (Get-Command cargo-cyclonedx -ErrorAction SilentlyContinue)
    if ($haveCyclone) {
        & cargo cyclonedx --format json --describe binaries --features $features `
            --target x86_64-pc-windows-msvc --spec-version 1.5 --no-build-deps
        if ($LASTEXITCODE -ne 0) { throw "cargo cyclonedx failed ($LASTEXITCODE)" }
        # written next to each Cargo.toml (the workspace's two); keep the bundled binaries' ones
        $made = Get-ChildItem -File -Filter '*.cdx.json' -Path $repo, (Join-Path $repo 'pneumatic_test')
        foreach ($f in $made) {
            $keep = $bins | Where-Object { $f.Name -like "$_*" }
            if ($keep) { Move-Item -Force $f.FullName (Join-Path $stage 'sbom') }
            else { Remove-Item -Force $f.FullName }
        }
        if (-not (Get-ChildItem (Join-Path $stage 'sbom') -Filter '*.cdx.json')) {
            throw 'cargo cyclonedx wrote no SBOM for the bundled binaries'
        }
    } elseif ($NoSbom) {
        Write-Warning 'cargo-cyclonedx not found: the bundle has no SBOM (-NoSbom)'
    } else {
        throw 'cargo-cyclonedx not found. Install it (cargo install cargo-cyclonedx --locked) or pass -NoSbom.'
    }

    # --- version file and checksums ------------------------------------------------------
    $commit = (& git rev-parse HEAD 2>$null)
    @(
        "Pneumatic $Version (Windows x64, offline bundle)"
        "commit: $commit"
        "built: $((Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ'))"
        "rustc: $(& rustc --version)"
    ) | Set-Content -Encoding ascii (Join-Path $stage 'VERSION.txt')

    Push-Location $stage
    try {
        # sha256sum format ("<hash>  <path>"), paths with forward slashes
        Get-ChildItem -Recurse -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } |
            Sort-Object FullName | ForEach-Object {
                $rel = $_.FullName.Substring($stage.Length + 1) -replace '\\', '/'
                '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 $_.FullName).Hash.ToLowerInvariant(), $rel
            } | Set-Content -Encoding ascii SHA256SUMS.txt
    } finally { Pop-Location }

    $zip = Join-Path $OutDir "$name.zip"
    if (Test-Path $zip) { Remove-Item -Force $zip }
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip
    $h = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
    "$h  $name.zip" | Set-Content -Encoding ascii "$zip.sha256"
    Write-Host "wrote $zip"
    Write-Host "sha256 $h"

    # --- source bundle --------------------------------------------------------------------
    if ($Source) {
        $srcName = "pneumatic-$Version-source-offline"
        $src = Join-Path $OutDir $srcName
        if (Test-Path $src) { Remove-Item -Recurse -Force $src }
        New-Item -ItemType Directory -Force $src | Out-Null
        $tar = Join-Path $OutDir "$srcName.tar"
        & git archive --format=tar -o $tar HEAD
        if ($LASTEXITCODE -ne 0) { throw 'git archive failed' }
        & tar -xf $tar -C $src
        if ($LASTEXITCODE -ne 0) { throw 'tar failed' }
        Remove-Item -Force $tar
        Push-Location $src
        try {
            # every crate for every platform, so the bundle builds on Windows and Linux
            $config = & cargo vendor --locked --versioned-dirs vendor-crates
            if ($LASTEXITCODE -ne 0) { throw "cargo vendor failed ($LASTEXITCODE)" }
            New-Item -ItemType Directory -Force .cargo | Out-Null
            $config | Set-Content -Encoding utf8 .cargo\config.toml
            @(
                'Building without network access:'
                ''
                '    cargo build --release --offline --locked --features monitor,mssql'
                ''
                '.cargo\config.toml points cargo at vendor-crates\ instead of crates.io.'
                'Rust itself (rustup, the toolchain) must already be installed on the build machine.'
            ) | Set-Content -Encoding ascii BUILD-OFFLINE.txt
        } finally { Pop-Location }
        $srcZip = Join-Path $OutDir "$srcName.zip"
        if (Test-Path $srcZip) { Remove-Item -Force $srcZip }
        Compress-Archive -Path (Join-Path $src '*') -DestinationPath $srcZip
        $sh = (Get-FileHash -Algorithm SHA256 $srcZip).Hash.ToLowerInvariant()
        "$sh  $srcName.zip" | Set-Content -Encoding ascii "$srcZip.sha256"
        Remove-Item -Recurse -Force $src
        Write-Host "wrote $srcZip"
    }
} finally {
    Pop-Location
}
