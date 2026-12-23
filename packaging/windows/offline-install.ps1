<#
.SYNOPSIS
    Installs Pneumatic from the offline bundle (this folder), with no network access.

.DESCRIPTION
    Checks every file against SHA256SUMS.txt (a file the list does not have stops the install
    too), copies bin\, docs\, licenses\, sbom\ and
    examples\ to the install folder, and adds its bin folder to PATH.

    Without administrator rights (the default): installs to
    %LOCALAPPDATA%\Programs\Pneumatic and adds it to this user's PATH.
    With -AllUsers (run as administrator): installs to %ProgramFiles%\Pneumatic and adds it
    to the machine PATH.

    Open a new console afterwards so it sees the new PATH, then run `pneumatic-doctor`.

.PARAMETER Destination
    Install folder (overrides the default for the scope). With -AllUsers it must be under
    %ProgramFiles%.

.PARAMETER AllUsers
    Install for every user (needs an elevated console).

.PARAMETER NoPath
    Do not change PATH.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -AllUsers
#>
[CmdletBinding()]
param(
    [string] $Destination,
    [switch] $AllUsers,
    [switch] $NoPath
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$here = $PSScriptRoot

# --- check the files ---------------------------------------------------------------------
$sums = Join-Path $here 'SHA256SUMS.txt'
if (-not (Test-Path $sums)) { throw "SHA256SUMS.txt is missing from $here" }
$bad = @()
$listed = @{}
foreach ($line in Get-Content -LiteralPath $sums) {
    if (-not $line.Trim()) { continue }
    if ($line -notmatch '^([0-9a-f]{64})  (.+)$') { $bad += "not a checksum: $line"; continue }
    $hash = $Matches[1]
    $rel = $Matches[2] -replace '/', '\'
    $listed[$rel] = $true
    $file = Join-Path $here $rel
    if (-not (Test-Path -LiteralPath $file)) { $bad += "missing: $rel"; continue }
    $h = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant()
    if ($h -ne $hash) { $bad += "changed: $rel" }
}
if (-not $listed.Count) { $bad += 'SHA256SUMS.txt lists no files' }
# a file the list does not have would be copied with the rest: a DLL next to an .exe runs in it
$top = @('bin', 'docs', 'licenses', 'sbom', 'examples') | ForEach-Object { Join-Path $here $_ } |
    Where-Object { Test-Path -LiteralPath $_ }
foreach ($f in Get-ChildItem -LiteralPath $top -Recurse -File -Force) {
    $rel = $f.FullName.Substring($here.TrimEnd('\').Length + 1)
    if (-not $listed.ContainsKey($rel)) { $bad += "not listed: $rel" }
}
if ($bad) { throw "The bundle does not match SHA256SUMS.txt; do not install it:`n  $($bad -join "`n  ")" }
Write-Host 'Checksums match.'

# --- where -------------------------------------------------------------------------------
if ($AllUsers) {
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { throw '-AllUsers needs an elevated console (Run as administrator).' }
    if (-not $Destination) { $Destination = Join-Path $env:ProgramFiles 'Pneumatic' }
    # its bin folder goes on every user's PATH, and in most other places any user may replace files
    $root = $env:ProgramFiles.TrimEnd('\') + '\'
    if (-not [IO.Path]::GetFullPath($Destination).StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) {
        throw "-AllUsers installs under $root only: elsewhere, users without administrator rights could change the programs."
    }
} elseif (-not $Destination) {
    $Destination = Join-Path $env:LOCALAPPDATA 'Programs\Pneumatic'
}
New-Item -ItemType Directory -Force $Destination | Out-Null
$Destination = (Resolve-Path $Destination).Path

foreach ($d in 'bin', 'docs', 'licenses', 'sbom', 'examples') {
    $from = Join-Path $here $d
    if (Test-Path $from) { Copy-Item -Recurse -Force $from $Destination }
}
foreach ($f in 'VERSION.txt', 'SHA256SUMS.txt', 'uninstall.ps1') {
    $from = Join-Path $here $f
    if (Test-Path $from) { Copy-Item -Force $from $Destination }
}
# a zip copied from another machine carries the "downloaded from the internet" mark
Get-ChildItem -Recurse -File $Destination | Unblock-File -ErrorAction SilentlyContinue
Write-Host "Installed to $Destination"

# --- PATH --------------------------------------------------------------------------------
$bin = Join-Path $Destination 'bin'
if (-not $NoPath) {
    $scope = if ($AllUsers) { 'Machine' } else { 'User' }
    $current = [Environment]::GetEnvironmentVariable('Path', $scope)
    $parts = @($current -split ';' | Where-Object { $_ })
    if ($parts -notcontains $bin) {
        [Environment]::SetEnvironmentVariable('Path', (($parts + $bin) -join ';'), $scope)
        Write-Host "Added $bin to the $($scope.ToLower()) PATH. Open a new console to use it."
    } else {
        Write-Host "$bin is already on the $($scope.ToLower()) PATH."
    }
}
Write-Host "Next: pneumatic-doctor (checks browsers, policies, proxy and DevTools on this machine)."
