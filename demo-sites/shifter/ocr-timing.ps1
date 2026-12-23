# Times OCR screen reading on the shape-shifter page, before and after the faster reading
# (engine kept loaded, only changed areas re-read, cheaper stillness check), on the same
# seeded screens. Windows only (Windows' own OCR engine). Needs Chrome or Edge.
#
#   .\demo-sites\shifter\ocr-timing.ps1
#   .\demo-sites\shifter\ocr-timing.ps1 -Rounds 30 -Channel msedge
#
# The comparison is printed at the end and saved as ocr-shifter-report.md and .json under
# -Out. Made-up data only.
param(
    [string]$Out = "target\ocr-timing",
    [int]$Port = 8120,
    [int]$Rounds = 15,
    [string]$Channel = ""
)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..\..")
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
$bin = Join-Path $target "release\examples"

# start clean: this script's own folder only
if (Test-Path $Out) { Remove-Item -Recurse -Force -LiteralPath $Out }
New-Item -ItemType Directory -Force -Path $Out | Out-Null

# cargo reports progress on stderr; with "Stop", Windows PowerShell 5.1 turns that into a
# terminating error whenever output is redirected. Judge native commands by exit code only.
$ErrorActionPreference = "Continue"
cargo build --release --example demo_server
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --release -p pneumatic-runner --example ocr_shifter
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$server = Start-Process -PassThru -NoNewWindow (Join-Path $bin "demo_server.exe") -ArgumentList "127.0.0.1:$Port"
try {
    Start-Sleep -Seconds 1
    $env:PNEUMATIC_SHIFTER_ROUNDS = "$Rounds"
    $runArgs = @("--base-url", "http://127.0.0.1:$Port", "--workers", "1", "--grep", "ocr_before_and_after",
              "--output", $Out)
    if ($Channel) { $runArgs += @("--browser", $Channel) }
    & (Join-Path $bin "ocr_shifter.exe") @runArgs
    $code = $LASTEXITCODE
    $report = Get-ChildItem -Recurse -Path $Out -Filter "ocr-shifter-report.md" | Select-Object -First 1
    if ($report) { Write-Host "`nReport: $($report.FullName)" }
    exit $code
}
finally {
    Stop-Process -Id $server.Id -ErrorAction SilentlyContinue
}
