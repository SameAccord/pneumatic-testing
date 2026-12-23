<#
.SYNOPSIS
    Signs files (pneumatic-monitor.exe, then the MSI) with signtool and a PFX certificate, or checks
    their signatures.

.DESCRIPTION
    Signing uses SHA-256 and an RFC 3161 timestamp, so the signature stays valid after the
    certificate expires. Every signed file is then checked with `signtool verify /pa`.

    The certificate comes from environment variables (GitHub secrets in the release workflow):
      SIGN_PFX_BASE64     the .pfx file, base64-encoded
      SIGN_PFX_PASSWORD   its password
      SIGN_TIMESTAMP_URL  optional; default http://timestamp.digicert.com
      SIGNTOOL            optional; full path to signtool.exe

    The .pfx is written to a temporary file only for the signing and deleted afterwards.

    When SIGN_PFX_BASE64 is not set, nothing is signed: the script prints a warning and exits
    0, so forks and test builds still work. A release workflow that signs with Azure Artifact
    Signing (Trusted Signing) instead leaves SIGN_PFX_BASE64 unset and uses -VerifyOnly after
    the signing action.

.EXAMPLE
    $env:SIGN_PFX_BASE64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes('codesign.pfx'))
    $env:SIGN_PFX_PASSWORD = '...'
    .\packaging\windows\sign.ps1 target\release\pneumatic-monitor.exe

.EXAMPLE
    .\packaging\windows\sign.ps1 -VerifyOnly target\msi\pneumatic-monitor-0.1.0-x64.msi
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)] [string[]] $Path,
    # Shown as the program name in the UAC prompt when the MSI asks for elevation.
    [string] $Description = 'pneumatic-monitor',
    [string] $DescriptionUrl = 'https://github.com/SameAccord/pneumatic-testing',
    # Only check the signatures (signtool verify /pa); fail if a file is not validly signed.
    [switch] $VerifyOnly
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Find-SignTool {
    if ($env:SIGNTOOL) {
        if (Test-Path $env:SIGNTOOL) { return $env:SIGNTOOL }
        throw "SIGNTOOL is set to '$env:SIGNTOOL', which does not exist."
    }
    $onPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path $kits) {
        $found = Get-ChildItem $kits -Directory -Filter '10.*' |
            Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\signtool.exe' } |
            Where-Object { Test-Path $_ } |
            Select-Object -First 1
        if ($found) { return $found }
    }
    $ack = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\App Certification Kit\signtool.exe'
    if (Test-Path $ack) { return $ack }
    throw 'signtool.exe not found. Install the Windows SDK, or set SIGNTOOL to its path.'
}

function Write-BuildWarning([string] $Message) {
    if ($env:GITHUB_ACTIONS -eq 'true') { Write-Host "::warning title=Not signed::$Message" }
    else { Write-Warning $Message }
}

function Test-Signature([string] $SignTool, [string] $File) {
    & $SignTool verify /pa /tw $File | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Signature check failed for $File" }
    $sig = Get-AuthenticodeSignature $File
    Write-Host ("{0}: {1}, signed by {2}" -f (Split-Path $File -Leaf), $sig.Status, $sig.SignerCertificate.Subject)
}

$files = foreach ($p in $Path) { (Resolve-Path $p).Path }

if ($VerifyOnly) {
    $signTool = Find-SignTool
    foreach ($f in $files) { Test-Signature $signTool $f }
    return
}

if (-not $env:SIGN_PFX_BASE64) {
    foreach ($f in $files) {
        Write-BuildWarning "No signing certificate configured (SIGN_PFX_BASE64 is not set): $(Split-Path $f -Leaf) is NOT signed."
    }
    return
}

$signTool = Find-SignTool
$timestamp = if ($env:SIGN_TIMESTAMP_URL) { $env:SIGN_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }
$tempDir = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$pfx = Join-Path $tempDir ("sign-" + [Guid]::NewGuid().ToString('N') + '.pfx')

try {
    [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String(($env:SIGN_PFX_BASE64 -replace '\s', '')))
    $certArgs = @('/f', $pfx)
    if ($env:SIGN_PFX_PASSWORD) { $certArgs += @('/p', $env:SIGN_PFX_PASSWORD) }

    foreach ($f in $files) {
        $signArgs = @('sign', '/fd', 'SHA256', '/tr', $timestamp, '/td', 'SHA256',
            '/d', $Description, '/du', $DescriptionUrl) + $certArgs + @($f)
        # timestamp servers fail now and then; try three times
        $ok = $false
        for ($attempt = 1; $attempt -le 3 -and -not $ok; $attempt++) {
            & $signTool @signArgs | Out-Host
            if ($LASTEXITCODE -eq 0) { $ok = $true }
            elseif ($attempt -lt 3) {
                Write-Host "signtool failed ($LASTEXITCODE), trying again in $(5 * $attempt) s"
                Start-Sleep -Seconds (5 * $attempt)
            }
        }
        if (-not $ok) { throw "Signing $f failed" }
        Test-Signature $signTool $f
    }
} finally {
    if (Test-Path $pfx) { Remove-Item -Force $pfx }
}
