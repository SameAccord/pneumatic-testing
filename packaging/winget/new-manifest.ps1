<#
.SYNOPSIS
    Fills in the winget manifest templates for one release.

.DESCRIPTION
    Reads the MSI's SHA-256 and ProductCode and writes the three manifest files (version,
    installer, en-US locale) to <OutDir>. Then runs `winget validate` on them if winget is
    installed.

    Use the result for the first submission to microsoft/winget-pkgs (wingetcreate submit, or
    a pull request by hand). Later releases use `wingetcreate update` in the release workflow,
    which reads the previous manifest from winget-pkgs instead of these templates.

.EXAMPLE
    .\packaging\winget\new-manifest.ps1 -Version 0.1.0 -Msi target\msi\pneumatic-monitor-0.1.0-x64.msi
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)] [string] $Version,
    # The MSI as published (signed): its hash must match the download.
    [Parameter(Mandatory = $true)] [string] $Msi,
    # Download URL. Default: the GitHub release asset for this version.
    [string] $Url,
    # Default: target\winget\<Version> in the repository.
    [string] $OutDir
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Version = $Version.Trim() -replace '^(monitor-)?v', ''
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$msiPath = (Resolve-Path $Msi).Path
if (-not $Url) {
    $Url = "https://github.com/SameAccord/pneumatic-testing/releases/download/monitor-v$Version/" + (Split-Path $msiPath -Leaf)
}
if (-not $OutDir) { $OutDir = Join-Path $repoRoot "target\winget\$Version" }

$sha256 = (Get-FileHash -Algorithm SHA256 $msiPath).Hash.ToUpperInvariant()

# ProductCode from the MSI's Property table (Windows Installer COM API; reads, installs nothing)
$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.GetType().InvokeMember('OpenDatabase', 'InvokeMethod', $null, $installer, @($msiPath, 0))
$view = $db.GetType().InvokeMember('OpenView', 'InvokeMethod', $null, $db, @("SELECT ``Value`` FROM ``Property`` WHERE ``Property`` = 'ProductCode'"))
$view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null) | Out-Null
$record = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
$productCode = $record.GetType().InvokeMember('StringData', 'GetProperty', $null, $record, 1)
$view.GetType().InvokeMember('Close', 'InvokeMethod', $null, $view, $null) | Out-Null
[void][Runtime.InteropServices.Marshal]::ReleaseComObject($view)
[void][Runtime.InteropServices.Marshal]::ReleaseComObject($db)
if (-not $productCode) { throw "No ProductCode in $msiPath" }

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$utf8 = New-Object System.Text.UTF8Encoding($false)
Get-ChildItem $PSScriptRoot -Filter 'Pneumatic.PneumaticMonitor*.yaml' | ForEach-Object {
    $text = [IO.File]::ReadAllText($_.FullName)
    # lines starting with ## are notes about the template; drop them
    $text = (($text -replace "`r", '') -split "`n" | Where-Object { $_ -notmatch '^##' }) -join "`n"
    $text = $text.Replace('{{VERSION}}', $Version).
        Replace('{{MSI_URL}}', $Url).
        Replace('{{MSI_SHA256}}', $sha256).
        Replace('{{PRODUCT_CODE}}', $productCode)
    if ($text -match '\{\{') { throw "A placeholder is left in $($_.Name)" }
    [IO.File]::WriteAllText((Join-Path $OutDir $_.Name), $text.TrimStart("`n"), $utf8)
}

Write-Host "Manifests for $Version in $OutDir"
Write-Host "  InstallerUrl     $Url"
Write-Host "  InstallerSha256  $sha256"
Write-Host "  ProductCode      $productCode"

if (Get-Command winget -ErrorAction SilentlyContinue) {
    & winget validate --manifest $OutDir | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "winget validate failed ($LASTEXITCODE)" }
}
Write-Output $OutDir
