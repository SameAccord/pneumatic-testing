# The Order desk baseline drill on Windows: record the suite on 1.0, run it unchanged on 1.1,
# then score how each written-down change (CHANGES.md) was caught. Needs Chrome or Edge.
#
#   .\demo-sites\baseline\drill.ps1
#   .\demo-sites\baseline\drill.ps1 -Out C:\temp\drill -Channel msedge
#
# Made-up data only.
param(
    [string]$Out = "target\order-desk-drill",
    [int]$P10 = 8110,
    [int]$P11 = 8111,
    [string]$Channel = ""
)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..\..")
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
$bin = Join-Path $target "release\examples"

# start clean: the drill's own folder only
if (Test-Path $Out) { Remove-Item -Recurse -Force -LiteralPath $Out }
New-Item -ItemType Directory -Force -Path $Out | Out-Null

cargo build --release --example demo_server --example order_desk_score
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo build --release -p pneumatic-runner --example order_desk
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$s10 = Start-Process -PassThru -NoNewWindow (Join-Path $bin "demo_server.exe") -ArgumentList "127.0.0.1:$P10", "--order-desk", "v1.0"
$s11 = Start-Process -PassThru -NoNewWindow (Join-Path $bin "demo_server.exe") -ArgumentList "127.0.0.1:$P11", "--order-desk", "v1.1"
try {
    Start-Sleep -Seconds 1
    $env:PNEUMATIC_ORDER_DESK_DIR = $Out
    $env:PNEUMATIC_SNAPSHOT_DIR = Join-Path $Out "screenshots"
    $common = @("--fingerprints", (Join-Path $Out "fingerprints.json"),
                "--heal-approvals", (Join-Path $Out "heal-approvals.json"),
                "--sources", "pneumatic_test\examples")
    if ($Channel) { $common += @("--channel", $Channel) }
    $suite = Join-Path $bin "order_desk.exe"

    Write-Host "== pass 1: record on Order desk 1.0"
    $env:PNEUMATIC_ORDER_DESK = "record"
    & $suite --base-url "http://127.0.0.1:$P10" --self-heal --features-record (Join-Path $Out "features.json") `
        --update-snapshots --output (Join-Path $Out "v1.0") --json (Join-Path $Out "v1.0\results.json") @common
    if ($LASTEXITCODE -ne 0) { throw "the 1.0 pass should pass; fix it before scoring" }

    Write-Host "== pass 2: the same tests on Order desk 1.1 (failures expected)"
    $env:PNEUMATIC_ORDER_DESK = "compare"
    & $suite --base-url "http://127.0.0.1:$P11" --self-heal --redesign --features (Join-Path $Out "features.json") `
        --heal-auto-accept 0.9 --output (Join-Path $Out "v1.1") --json (Join-Path $Out "v1.1\results.json") @common

    Write-Host "== score"
    & (Join-Path $bin "order_desk_score.exe") demo-sites\baseline\changes.json (Join-Path $Out "v1.1") --grid-dir (Join-Path $Out "grid")
    exit $LASTEXITCODE
}
finally {
    Stop-Process -Id $s10.Id, $s11.Id -ErrorAction SilentlyContinue
}
