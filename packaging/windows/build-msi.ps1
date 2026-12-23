<#
.SYNOPSIS
    Builds the pneumatic-monitor MSI from an already-built pneumatic-monitor.exe.

.DESCRIPTION
    Installs the WiX Toolset `wix` dotnet tool (pinned version) into a private tool folder if
    it is not there yet, then runs `wix build` on pneumatic-monitor.wxs. Needs the .NET SDK (6 or
    later). Works in GitHub Actions on windows-latest and locally, in Windows PowerShell 5.1
    or PowerShell 7.

    Writes <OutDir>\pneumatic-monitor-<Version>-x64.msi and prints its full path.

.EXAMPLE
    cargo build --release --features monitor,mssql --bin pneumatic-monitor
    .\packaging\windows\build-msi.ps1 -Exe target\release\pneumatic-monitor.exe -Version 0.1.0
#>
[CmdletBinding()]
param(
    # pneumatic-monitor.exe to package. Sign it before this step for a release.
    [Parameter(Mandatory = $true)] [string] $Exe,
    # Version, such as 0.1.0 or v0.1.0. A pre-release suffix (0.2.0-rc.1) is kept in the file
    # name but dropped from the MSI version, which can only hold numbers.
    [Parameter(Mandatory = $true)] [string] $Version,
    # Where the MSI goes. Default: target\msi in the repository (ignored by git).
    [string] $OutDir,
    # WiX Toolset version. 5.0.2 is under MS-RL; 6.0 and later ship under the Open Source
    # Maintenance Fee EULA, so check its terms before moving up.
    [string] $WixVersion = '5.0.2',
    # Where the wix tool is installed. Default: a folder under the user's temp folder.
    [string] $ToolPath
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $OutDir) { $OutDir = Join-Path $repoRoot 'target\msi' }
if (-not $ToolPath) { $ToolPath = Join-Path ([IO.Path]::GetTempPath()) "pneumatic-monitor-wix-$WixVersion" }

# --- version ------------------------------------------------------------------------------
$fileVersion = $Version.Trim() -replace '^(monitor-)?v', ''
if ($fileVersion -notmatch '^(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?(?:[-+].*)?$') {
    throw "Version '$Version' is not like 1.2.3 (or 1.2.3-rc.1)."
}
$parts = @($Matches[1], $Matches[2], $Matches[3]) | ForEach-Object { [int]$_ }
if ($parts[0] -gt 255 -or $parts[1] -gt 255 -or $parts[2] -gt 65535) {
    throw "Version '$Version' is out of range for an MSI (at most 255.255.65535)."
}
$msiVersion = '{0}.{1}.{2}' -f $parts[0], $parts[1], $parts[2]
if ($fileVersion -ne $msiVersion) {
    Write-Warning "The MSI version is $msiVersion (an MSI version holds only numbers; '$fileVersion' stays in the file name)."
}

# --- inputs -------------------------------------------------------------------------------
$exePath = (Resolve-Path $Exe).Path
$wxs = Join-Path $PSScriptRoot 'pneumatic-monitor.wxs'
$example = Join-Path $repoRoot 'examples\monitor\checks.yaml'
$licenseMit = Join-Path $repoRoot 'LICENSE-MIT'
$licenseApache = Join-Path $repoRoot 'LICENSE-APACHE'
$licenseAxe = Join-Path $repoRoot 'vendor\axe-core-LICENSE'
$notices = Join-Path $repoRoot 'THIRD-PARTY-NOTICES.txt'
foreach ($f in @($wxs, $example, $licenseMit, $licenseApache, $licenseAxe, $notices)) {
    if (-not (Test-Path $f -PathType Leaf)) { throw "Missing $f" }
}

# --- wix tool -----------------------------------------------------------------------------
$wix = Join-Path $ToolPath 'wix.exe'
$haveVersion = $null
if (Test-Path $wix) { $haveVersion = (& $wix --version 2>$null | Select-Object -First 1) }
if (-not $haveVersion -or -not "$haveVersion".StartsWith($WixVersion)) {
    if (-not (Get-Command dotnet -ErrorAction SilentlyContinue)) {
        throw 'The .NET SDK is needed to install the WiX tool (https://dot.net).'
    }
    Write-Host "Installing WiX Toolset $WixVersion into $ToolPath"
    if (Test-Path $wix) {
        & dotnet tool update wix --version $WixVersion --tool-path $ToolPath | Out-Host
    } else {
        & dotnet tool install wix --version $WixVersion --tool-path $ToolPath | Out-Host
    }
    if ($LASTEXITCODE -ne 0) { throw "dotnet tool install wix $WixVersion failed ($LASTEXITCODE)" }
}
Write-Host "WiX $(& $wix --version)"

# --- build --------------------------------------------------------------------------------
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$msi = Join-Path $OutDir "pneumatic-monitor-$fileVersion-x64.msi"
$work = Join-Path ([IO.Path]::GetTempPath()) ("pneumatic-monitor-msi-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $work | Out-Null
try {
    & $wix build $wxs `
        -arch x64 `
        -d "Version=$msiVersion" `
        -d "ExePath=$exePath" `
        -d "ExampleChecks=$example" `
        -d "LicenseMit=$licenseMit" `
        -d "LicenseApache=$licenseApache" `
        -d "LicenseAxe=$licenseAxe" `
        -d "Notices=$notices" `
        -intermediatefolder $work `
        -pdb (Join-Path $work 'pneumatic-monitor.wixpdb') `
        -o $msi | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "wix build failed ($LASTEXITCODE)" }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

Write-Host "Built $msi (MSI version $msiVersion)"
Write-Output $msi
